//! Ordering and membership shared by the content owner and the native UI's
//! projection of edits that are still in flight.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use crate::ui::UiAction;

use super::TabId;
use super::tab_tree::{self, Branch};

/// A session-local group identity. Closing a group never reuses its name as an ID.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct TabGroupId(pub u64);

/// A named, single-level group of pinned tabs.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TabGroup {
    /// Stable identity while the group exists.
    pub id: TabGroupId,
    /// The title shown in the sidebar.
    pub name: String,
    /// Whether inactive members are hidden in the sidebar.
    pub collapsed: bool,
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub(super) struct Placement {
    pub pinned: bool,
    pub group: Option<TabGroupId>,
}

pub(super) trait OrganizedTab {
    fn tab_id(&self) -> TabId;
    fn placement(&self) -> Placement;
    fn set_placement(&mut self, placement: Placement);
    fn branch(&self) -> Branch;
    fn set_branch(&mut self, branch: Branch);
}

#[derive(Clone)]
pub(super) enum Edit {
    Pin(TabId, bool),
    Create(TabId, TabGroup),
    Rename(TabGroupId, String),
    Move(TabId, Option<TabGroupId>),
    Collapse(TabGroupId, bool),
    Remove(TabGroupId),
    CollapseBranch(TabId, bool),
}

impl Edit {
    pub(super) fn from_ui(action: &UiAction, groups: &[TabGroup]) -> Option<Self> {
        Some(match action {
            UiAction::SetTabPinned(tab, pinned) => Self::Pin(TabId(*tab), *pinned),
            UiAction::CreateTabGroup(tab) => {
                static NEXT: AtomicU64 = AtomicU64::new(1);
                let id = TabGroupId(NEXT.fetch_add(1, Ordering::Relaxed));
                let name = (1..)
                    .map(|number| format!("Group {number}"))
                    .find(|name| !groups.iter().any(|group| &group.name == name))
                    .expect("a finite list of names");
                Self::Create(
                    TabId(*tab),
                    TabGroup {
                        id,
                        name,
                        collapsed: false,
                    },
                )
            }
            UiAction::RenameTabGroup(group, name) => Self::Rename(*group, name.clone()),
            UiAction::MoveTabToGroup(tab, group) => Self::Move(TabId(*tab), *group),
            UiAction::SetTabGroupCollapsed(group, collapsed) => Self::Collapse(*group, *collapsed),
            UiAction::RemoveTabGroup(group) => Self::Remove(*group),
            UiAction::SetTabBranchCollapsed(tab, collapsed) => {
                Self::CollapseBranch(TabId(*tab), *collapsed)
            }
            _ => return None,
        })
    }

    pub(super) fn apply<T: OrganizedTab>(
        &self,
        tabs: &mut [T],
        groups: &mut Arc<Vec<TabGroup>>,
        active: &mut usize,
    ) -> bool {
        let group_index = |id| groups.iter().position(|group| group.id == id);
        match self {
            Self::CollapseBranch(id, collapsed) => {
                return tab_tree::collapse(tabs, *id, *collapsed);
            }
            Self::Rename(id, name) => {
                let name = name.trim();
                if let Some(index) = group_index(*id)
                    && !name.is_empty()
                    && groups[index].name != name
                {
                    Arc::make_mut(groups)[index].name = name.to_owned();
                    return true;
                }
                return false;
            }
            Self::Collapse(id, collapsed) => {
                if let Some(index) = group_index(*id)
                    && groups[index].collapsed != *collapsed
                {
                    Arc::make_mut(groups)[index].collapsed = *collapsed;
                    return true;
                }
                return false;
            }
            _ => {}
        }

        let selected = tabs.get(*active).map(OrganizedTab::tab_id);
        let tab_index = |id| tabs.iter().position(|tab| tab.tab_id() == id);
        let change = match self {
            Self::Pin(id, pinned) => {
                let Some(index) = tab_index(*id) else {
                    return false;
                };
                let old = tabs[index].placement();
                if old.pinned == *pinned {
                    return false;
                }
                Some((
                    index,
                    Placement {
                        pinned: *pinned,
                        group: None,
                    },
                ))
            }
            Self::Create(tab, group) => {
                let Some(index) = tab_index(*tab) else {
                    return false;
                };
                if group_index(group.id).is_some() {
                    return false;
                }
                Arc::make_mut(groups).push(group.clone());
                Some((
                    index,
                    Placement {
                        pinned: true,
                        group: Some(group.id),
                    },
                ))
            }
            Self::Move(tab, group) => {
                let Some(index) = tab_index(*tab) else {
                    return false;
                };
                if group.is_some_and(|id| group_index(id).is_none()) {
                    return false;
                }
                let old = tabs[index].placement();
                let new = Placement {
                    pinned: old.pinned || group.is_some(),
                    group: *group,
                };
                if old == new {
                    return false;
                }
                Some((index, new))
            }
            Self::Remove(id) => {
                let Some(index) = group_index(*id) else {
                    return false;
                };
                Arc::make_mut(groups).remove(index);
                for tab in tabs
                    .iter_mut()
                    .filter(|tab| tab.placement().group == Some(*id))
                {
                    tab.set_placement(Placement {
                        pinned: true,
                        group: None,
                    });
                }
                None
            }
            Self::Rename(..) | Self::Collapse(..) | Self::CollapseBranch(..) => {
                unreachable!("handled before reordering")
            }
        };
        if let Some((index, placement)) = change {
            if placement.pinned && !tabs[index].placement().pinned {
                tab_tree::detach(tabs, index);
            }
            tabs[index].set_placement(placement);
            // A moved tab arrives at the end of its new section. The stable
            // sort leaves all other sections and their internal order alone.
            tabs[index..].rotate_left(1);
        }
        tabs.sort_by_key(|tab| section(tab.placement(), groups));
        if let Some(index) = tabs.iter().position(|tab| Some(tab.tab_id()) == selected) {
            *active = index;
        }
        true
    }
}

fn section(placement: Placement, groups: &[TabGroup]) -> usize {
    if placement.pinned {
        placement
            .group
            .and_then(|id| groups.iter().position(|group| group.id == id))
            .map_or(0, |index| index + 1)
    } else {
        groups.len() + 1
    }
}

/// Clamp a restored or duplicated tab to its section without changing the order
/// of the other sections.
pub(super) fn insertion_index<T: OrganizedTab>(
    tabs: &[T],
    groups: &[TabGroup],
    placement: Placement,
    wanted: usize,
) -> usize {
    let order = section(placement, groups);
    let start = tabs.partition_point(|tab| section(tab.placement(), groups) < order);
    let end = tabs.partition_point(|tab| section(tab.placement(), groups) <= order);
    let at = wanted.clamp(start, end);
    if placement.pinned {
        at
    } else {
        // A restored tab or duplicate is a root, not an opener. Don't insert
        // it in the middle of a different tab's branch.
        (at..end)
            .find(|&index| tabs[index].branch().opener.is_none())
            .unwrap_or(end)
    }
}

pub(super) fn move_tab<T: OrganizedTab>(tabs: &mut [T], active: &mut usize, id: TabId, to: usize) {
    let Some(from) = tabs.iter().position(|tab| tab.tab_id() == id) else {
        return;
    };
    let placement = tabs[from].placement();
    let selected = tabs[*active].tab_id();
    if !placement.pinned {
        tab_tree::reorder(tabs, from, to.min(tabs.len() - 1));
        if tabs[*active].tab_id() != selected {
            *active = tabs
                .iter()
                .position(|tab| tab.tab_id() == selected)
                .expect("tab moved, not closed");
        }
        return;
    }
    let start = tabs[..from]
        .iter()
        .rposition(|tab| tab.placement() != placement)
        .map_or(0, |i| i + 1);
    let end = tabs[from + 1..]
        .iter()
        .position(|tab| tab.placement() != placement)
        .map_or(tabs.len() - 1, |i| from + i);
    let to = to.clamp(start, end);
    if from < to {
        tabs[from..=to].rotate_left(1);
    } else if to < from {
        tabs[to..=from].rotate_right(1);
    } else {
        return;
    }
    *active = tabs
        .iter()
        .position(|tab| tab.tab_id() == selected)
        .expect("tab moved, not closed");
}
