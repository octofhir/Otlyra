//! The opener tree is a display order for ordinary tabs, not a browsing-context
//! relationship. The content owner and the window project the same edits.

use super::TabId;
use super::tab_organization::OrganizedTab;

#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub(super) struct Branch {
    pub opener: Option<TabId>,
    pub collapsed: bool,
}

/// Return the slot after this branch in the preorder list.
pub(super) fn end<T: OrganizedTab>(tabs: &[T], root: usize) -> usize {
    let id = tabs[root].tab_id();
    if tabs.get(root + 1).and_then(|tab| tab.branch().opener) != Some(id) {
        return root + 1;
    }
    let mut path = vec![id];
    for (index, tab) in tabs.iter().enumerate().skip(root + 1) {
        let Some(parent) = tab
            .branch()
            .opener
            .and_then(|opener| path.iter().rposition(|id| *id == opener))
        else {
            return index;
        };
        path.truncate(parent + 1);
        path.push(tab.tab_id());
    }
    tabs.len()
}

/// Remove a node from the tree without removing any of its descendants. Its
/// children take its place under the same opener, or become roots.
pub(super) fn detach<T: OrganizedTab>(tabs: &mut [T], index: usize) {
    let id = tabs[index].tab_id();
    let parent = tabs[index].branch().opener;
    let end = end(tabs, index);
    for tab in &mut tabs[index + 1..end] {
        let mut branch = tab.branch();
        if branch.opener == Some(id) {
            branch.opener = parent;
            tab.set_branch(branch);
        }
    }
    tabs[index].set_branch(Branch::default());
}

pub(super) fn collapse<T: OrganizedTab>(tabs: &mut [T], id: TabId, collapsed: bool) -> bool {
    let Some(index) = tabs.iter().position(|tab| tab.tab_id() == id) else {
        return false;
    };
    if tabs[index].placement().pinned
        || tabs.get(index + 1).and_then(|tab| tab.branch().opener) != Some(id)
    {
        return false;
    }
    let mut branch = tabs[index].branch();
    if branch.collapsed == collapsed {
        return false;
    }
    branch.collapsed = collapsed;
    tabs[index].set_branch(branch);
    true
}

/// Move the entire branch. A slot inside a sibling's subtree also counts as
/// that sibling (for example, when a cancelled drag restores its old slot).
pub(super) fn reorder<T: OrganizedTab>(tabs: &mut [T], from: usize, mut to: usize) {
    let parent = tabs[from].branch().opener;
    while tabs[to].branch().opener != parent {
        let Some(index) = tabs[to]
            .branch()
            .opener
            .and_then(|id| tabs[..to].iter().rposition(|tab| tab.tab_id() == id))
        else {
            return;
        };
        to = index;
    }
    if tabs[to].placement().pinned {
        return;
    }
    if from < to {
        let after = end(tabs, to);
        let count = end(tabs, from) - from;
        tabs[from..after].rotate_left(count);
    } else if to < from {
        let after = end(tabs, from);
        tabs[to..after].rotate_right(after - from);
    }
}
