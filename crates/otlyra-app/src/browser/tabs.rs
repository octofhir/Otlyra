//! One tab, and the strip of them the browser keeps.
//!
//! A tab is where a document, its history and a load in flight live together,
//! named by an identity that outlasts its place in the strip. Opening, closing,
//! reordering and choosing tabs touch only that list and which entry is active, so
//! they are kept apart from what happens inside any one of them.

use crate::ui::SystemPage;

use super::tab_organization::{self, Edit, OrganizedTab, Placement};
use super::tab_tree::{self, Branch};
use super::{Browser, SURFACE_CHROME, TabGroupId};

/// One place a tab has been.
#[derive(Clone, Debug, PartialEq)]
pub struct HistoryEntry {
    /// The address that was loaded, after redirects.
    pub url: String,
    /// How far down the reader had got when they left it. Restored on the way
    /// back, which is the difference between going back and starting over.
    pub scroll: f32,
    /// Whether the entry before this one is the same document: the page made
    /// this one with `pushState`, and back from here is the page's to take,
    /// not a load.
    pub in_page: bool,
}

/// One tab.
#[derive(Clone)]
pub struct Tab {
    /// What this tab is, for as long as it is open.
    ///
    /// A number nobody reuses, handed out on creation. Its position in the strip
    /// is not an identity: closing a tab shifts every tab after it, and anything
    /// holding an index would then be holding a different tab without being told
    /// — which is exactly what a driver does between one command and the next.
    pub id: TabId,
    /// Whether the tab appears in the sidebar's pinned section.
    pub pinned: bool,
    /// The pinned group, when the tab belongs to one.
    pub group: Option<TabGroupId>,
    /// The ordinary tab that opened this one, for sidebar presentation only.
    pub opener: Option<TabId>,
    /// Whether this tab's descendants are folded in the sidebar.
    pub branch_collapsed: bool,
    /// What the address bar shows for it.
    pub url: String,
    /// Its title, or the URL until it has one.
    pub title: String,
    /// What went wrong, if anything.
    pub error: Option<String>,
    /// The browser's own page this tab is showing, if it is showing one.
    ///
    /// On the tab rather than on the browser, because `about:settings` is a
    /// place a tab can be — one tab may sit on the preferences while another
    /// reads a document, and going back from it must reach what was there.
    pub system: Option<SystemPage>,
    /// What the most recent navigation in this tab is called.
    ///
    /// Kept after the load ends rather than dropped with `pending`, because the
    /// events that report a load *finishing* carry the name of the navigation
    /// that finished — and by then there is no pending load to read it from.
    pub navigation: Option<u64>,
    /// Where this tab has been, oldest first.
    ///
    /// A list and a position rather than two stacks: going back and then somewhere
    /// new drops the forward entries, and that rule is one truncation on a list
    /// instead of a second stack to keep in step.
    pub(super) history: Vec<HistoryEntry>,
    /// Which entry is showing. Meaningless while the history is empty.
    pub(super) position: usize,
}

/// What names a tab for as long as it is open.
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct TabId(pub u64);

/// Enough to reopen a tab without retaining its document or script runtime.
pub(super) struct ClosedTab {
    index: usize,
    tab: Tab,
}

/// Bound the number of histories kept after their tabs have been closed.
const CLOSED_TAB_LIMIT: usize = 25;

/// The next identity to hand out.
///
/// A process-wide counter rather than one per browser: two browsers in one test
/// binary handing out the same names would be two tabs a driver cannot tell
/// apart, and the numbers are cheap.
pub(super) fn next_tab_id() -> TabId {
    use std::sync::atomic::{AtomicU64, Ordering};
    static NEXT: AtomicU64 = AtomicU64::new(1);
    TabId(NEXT.fetch_add(1, Ordering::Relaxed))
}

/// The next navigation's name, from the same kind of counter and for the same
/// reason: a driver holds it across commands and two of them must never collide.
pub(super) fn next_navigation_id() -> u64 {
    use std::sync::atomic::{AtomicU64, Ordering};
    static NEXT: AtomicU64 = AtomicU64::new(1);
    NEXT.fetch_add(1, Ordering::Relaxed)
}

/// How far a tab's load has got.
///
/// The three states WebDriver lets a caller wait for, and the reason a driver
/// need not wait for the slowest picture on the page before it can act: a
/// document that has been parsed can be clicked, and everything this browser
/// fetches after that is decoration.
#[derive(Copy, Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Readiness {
    /// A load is in flight and its document has not arrived.
    Started,
    /// The document is parsed and laid out; subresources are still coming.
    Interactive,
    /// Nothing is outstanding.
    Complete,
}

impl Tab {
    /// A blank tab.
    pub fn blank() -> Self {
        Self {
            id: next_tab_id(),
            pinned: false,
            group: None,
            opener: None,
            branch_collapsed: false,
            url: String::new(),
            title: "New tab".to_owned(),
            error: None,
            system: None,
            navigation: None,
            history: Vec::new(),
            position: 0,
        }
    }

    /// Whether there is anywhere to go back to.
    pub fn can_go_back(&self) -> bool {
        self.position > 0
    }

    /// Whether there is anywhere to go forward to.
    pub fn can_go_forward(&self) -> bool {
        self.position + 1 < self.history.len()
    }
}

impl std::fmt::Debug for Tab {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Tab")
            .field("url", &self.url)
            .field("title", &self.title)
            .finish()
    }
}

impl OrganizedTab for Tab {
    fn tab_id(&self) -> TabId {
        self.id
    }

    fn placement(&self) -> Placement {
        Placement {
            pinned: self.pinned,
            group: self.group,
        }
    }

    fn set_placement(&mut self, placement: Placement) {
        self.pinned = placement.pinned;
        self.group = placement.group;
    }

    fn branch(&self) -> Branch {
        Branch {
            opener: self.opener,
            collapsed: self.branch_collapsed,
        }
    }

    fn set_branch(&mut self, branch: Branch) {
        self.opener = branch.opener;
        self.branch_collapsed = branch.collapsed;
    }
}

impl Browser {
    /// Pin or unpin an open tab without navigating or changing the active tab.
    pub fn set_tab_pinned(&mut self, id: TabId, pinned: bool) {
        self.organize_tabs(&Edit::Pin(id, pinned));
    }

    pub(super) fn organize_tabs(&mut self, edit: &Edit) {
        if edit.apply(&mut self.tabs, &mut self.tab_groups, &mut self.active) {
            self.ui
                .set_tab_groups(std::sync::Arc::clone(&self.tab_groups));
            self.accessibility_dirty = true;
        }
    }
    /// Open a tab and make it active.
    pub fn new_tab(&mut self) {
        self.new_tab_with_opener(None);
    }

    /// A link explicitly opened in a new tab belongs to its source's branch,
    /// unless that source is pinned. This relationship grants no web access.
    pub(super) fn open_link_in_new_tab(&mut self, opener: TabId, url: &str) {
        self.new_tab_with_opener(Some(opener));
        self.navigate(url);
    }

    fn new_tab_with_opener(&mut self, opener: Option<TabId>) {
        let parent = opener
            .and_then(|id| self.tab_index(id))
            .filter(|&index| !self.tabs[index].pinned);
        let index = parent.map_or(self.tabs.len(), |index| tab_tree::end(&self.tabs, index));
        let mut tab = Tab::blank();
        tab.opener = parent.map(|index| self.tabs[index].id);
        self.tabs.insert(index, tab);
        self.active = index;
        self.sync_world();
        self.ui.address.clear();
        self.ui.focus_address();
        self.activate_surface(SURFACE_CHROME);
    }

    /// Open a tab and say what it is called, without making it active.
    ///
    /// What a driver asks for: it creates a context and then sends commands to
    /// it by name, and whether the person watching is looking at it is a
    /// separate question with its own command.
    pub fn open_tab(&mut self) -> TabId {
        self.tabs.push(Tab::blank());
        self.tabs[self.tabs.len() - 1].id
    }

    /// Where a tab named `id` sits right now, if it is still open.
    pub fn tab_index(&self, id: TabId) -> Option<usize> {
        self.tabs.iter().position(|tab| tab.id == id)
    }

    /// What the active tab is called.
    pub fn active_id(&self) -> TabId {
        self.tabs[self.active].id
    }

    /// Close a tab. The last one is never closed; it is emptied instead, because a
    /// window with no tabs has nothing to show and nothing to type into.
    pub fn close_tab(&mut self, index: usize) {
        if index >= self.tabs.len() {
            return;
        }
        self.remember_tab_scroll(index);
        self.world.close(self.tabs[index].id);
        let was_active = index == self.active;
        tab_tree::detach(&mut self.tabs, index);
        let tab = self.tabs.remove(index);
        if self.closed_tabs.len() == CLOSED_TAB_LIMIT {
            self.closed_tabs.pop_front();
        }
        self.closed_tabs.push_back(ClosedTab { index, tab });
        if self.tabs.is_empty() {
            self.tabs.push(Tab::blank());
            self.active = 0;
            self.sync_world();
            self.ui.dismiss_popup();
            self.context_target = None;
            self.ui.close_find();
            self.ui.address.clear();
            self.ui.focus_address();
            self.activate_surface(SURFACE_CHROME);
            return;
        }
        if index < self.active {
            self.active -= 1;
        } else if was_active {
            self.active = index.min(self.tabs.len() - 1);
        }
        // Closing a background tab must not replace an address being edited or
        // take the keyboard from the surface the reader is still using.
        if was_active {
            self.select_tab(self.active);
        }
    }

    /// Reopen the most recently closed tab, including its back/forward history
    /// and reading position. The restored context gets a fresh identity, so a
    /// late response or automation handle cannot refer to the old document.
    ///
    /// Returns whether there was a tab to restore. Closed tabs last for this
    /// browser session only; their documents are loaded again.
    pub fn reopen_closed_tab(&mut self) -> bool {
        let Some(closed) = self.closed_tabs.pop_back() else {
            return false;
        };
        // Reuse the empty tab left after closing the last one, as well as an
        // untouched new tab. Removing it is not another user close to undo.
        let active = &self.tabs[self.active];
        if active.url.is_empty()
            && !active.pinned
            && active.history.is_empty()
            && active.system.is_none()
            && self.world.page(active.id).is_none()
            && !self.world.loading(active.id)
        {
            self.world.close(active.id);
            tab_tree::detach(&mut self.tabs, self.active);
            self.tabs.remove(self.active);
        }
        self.restore_tab(closed.tab, closed.index);
        true
    }

    /// Open a copy of the active tab beside it, with independent navigation and
    /// the same reading position. The page is fetched again in a new context.
    pub fn duplicate_tab(&mut self) {
        self.remember_scroll();
        let mut tab = self.tabs[self.active].clone();
        tab.set_placement(Placement::default());
        self.restore_tab(tab, self.active + 1);
    }

    /// Install tab metadata and reload its current entry without losing forward
    /// history or recording a second visit for an already completed navigation.
    fn restore_tab(&mut self, mut tab: Tab, index: usize) {
        let url = tab.url.clone();
        let entry = tab
            .history
            .get(tab.position)
            .filter(|entry| entry.url == url);
        let scroll = entry.map_or(0.0, |entry| entry.scroll);
        let record = entry.is_none();
        if record {
            // A tab closed before its navigation arrived still shows the
            // requested URL, while its history is on the previous page. The
            // load must depart from that entry so arrival records the new URL.
            tab.url = tab
                .history
                .get(tab.position)
                .map_or_else(String::new, |entry| entry.url.clone());
        }
        tab.id = next_tab_id();
        tab.set_branch(Branch::default());
        tab.navigation = None;
        tab.error = None;
        tab.system = None;
        if tab
            .group
            .is_some_and(|id| !self.tab_groups.iter().any(|group| group.id == id))
        {
            tab.group = None;
        }
        let index =
            tab_organization::insertion_index(&self.tabs, &self.tab_groups, tab.placement(), index);
        self.tabs.insert(index, tab);
        self.select_tab(index);
        if !url.is_empty() {
            self.start_load(&url, true, record, scroll);
        }
    }

    /// Move one tab along the strip, wrapping at either end.
    pub fn cycle_tab(&mut self, forward: bool) {
        if self.tabs.len() > 1 {
            let index = if forward {
                (self.active + 1) % self.tabs.len()
            } else {
                (self.active + self.tabs.len() - 1) % self.tabs.len()
            };
            self.select_tab(index);
        }
    }

    /// Put the tab named `id` at `to`, taking the tabs after it along.
    ///
    /// The strip's order is the browser's, so a drag reports the move rather
    /// than keeping an order of its own to apply on release: dropping is then
    /// letting go, and there is no second answer to what the order is if the
    /// drag is interrupted by anything at all. Which tab is being read moves
    /// with it — a tab dragged somewhere else is still the tab you were on.
    pub fn move_tab(&mut self, id: TabId, to: usize) {
        tab_organization::move_tab(&mut self.tabs, &mut self.active, id, to);
    }

    /// Make a tab active.
    pub fn select_tab(&mut self, index: usize) {
        if index < self.tabs.len() {
            self.ui.dismiss_popup();
            self.context_target = None;
            self.active = index;
            self.sync_world();
            self.sync_address();
            let surface = self.tab_surface();
            self.activate_surface(surface);
            if surface == SURFACE_CHROME {
                self.ui.focus_address();
            }
        }
    }

    /// Put the active tab's URL back in the address bar.
    pub(super) fn sync_address(&mut self) {
        let url = self.tabs[self.active].url.clone();
        // Whether this page is kept is a property of the address, so it is answered
        // wherever the address is: one place, and neither the star nor the menu can
        // end up offering to keep a page that is already kept.
        self.ui.bookmark = if url.trim().is_empty() {
            crate::ui::Bookmarked::Impossible
        } else if self.bookmarks.contains(&url) {
            crate::ui::Bookmarked::Yes
        } else {
            crate::ui::Bookmarked::No
        };
        self.ui.address.set_text(url);
        self.restore_zoom();
        self.sync_find();
    }
}
