//! Native vertical tabs, painted into their own scene layer.

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::Arc;

use otlyra_gfx::DisplayList;

use super::{TabLabel, UiAction};
use crate::browser::{TabGroup, TabGroupId};
use crate::widget::controls::{self, Elide};
use crate::widget::{
    Align, Background, Button, CaptureId, Child, Cx, Described, Event, Fixed, Focus, FocusId,
    Insets, Label, Named, Overflow, Padding, Painted, Placements, Rect, Role, Scroll, Size, Stack,
    Track, Widget, fill_rounded,
};
use crate::widget::{icon, theme::Theme};

const EXPANDED_WIDTH: f64 = 248.0;
const COMPACT_WIDTH: f64 = 52.0;
const MIN_CONTENT_WIDTH: f64 = 360.0;
const ROW_HEIGHT: f64 = 34.0;
const SECTION_HEIGHT: f64 = 20.0;
const NESTED_INSET: f64 = 12.0;
const BRANCH_CONTROL_WIDTH: f64 = 20.0;
const MAX_TREE_INDENT: usize = 4;
const MAX_COMPACT_TREE_INDENT: usize = 2;
const ROW_GAP: f64 = 4.0;
const FOCUS_GUTTER: f64 = 4.0;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Mode {
    Expanded,
    Compact,
}

/// Identity in the sidebar's focus ring, independent of the visible row index.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum FocusKey {
    NewTab,
    Tab(u64),
    TabMenu(u64),
    CloseTab(u64),
    Branch(u64),
    Group(TabGroupId),
    GroupMenu(TabGroupId),
}

impl FocusKey {
    fn row(self) -> Self {
        match self {
            Self::TabMenu(id) | Self::CloseTab(id) | Self::Branch(id) => Self::Tab(id),
            Self::GroupMenu(id) => Self::Group(id),
            key => key,
        }
    }
}

#[derive(Clone, Copy)]
enum Entry {
    Section(&'static str),
    Tab { index: usize, nesting: Nesting },
    Group { index: usize, members: usize },
}

#[derive(Clone, Copy)]
enum Nesting {
    None,
    Group,
    Tree { depth: usize, branch: bool },
}

impl Nesting {
    fn inset(self, compact: bool) -> f64 {
        match (self, compact) {
            (Self::Group, false) => NESTED_INSET,
            (Self::Tree { depth, .. }, false) => depth.min(MAX_TREE_INDENT) as f64 * NESTED_INSET,
            (Self::Tree { depth, .. }, true) => depth.min(MAX_COMPACT_TREE_INDENT) as f64 * 4.0,
            _ => 0.0,
        }
    }

    fn is_tree(self) -> bool {
        matches!(self, Self::Tree { .. })
    }

    fn has_branch(self) -> bool {
        matches!(self, Self::Tree { branch: true, .. })
    }

    fn has_guide(self) -> bool {
        matches!(self, Self::Tree { depth: 1.., .. })
    }
}

/// Visible rows and, for each hidden tab, where its keyboard focus can go.
#[derive(Default)]
struct Projection {
    rows: Vec<Entry>,
    hidden_focus: HashMap<u64, FocusKey>,
}

#[derive(Clone, Copy, Default)]
struct Branch {
    parent: Option<usize>,
    depth: usize,
    children: bool,
    behind_collapsed: bool,
    on_active_path: bool,
}

impl Entry {
    fn height(self) -> f64 {
        match self {
            Self::Section(_) => SECTION_HEIGHT,
            _ => ROW_HEIGHT,
        }
    }

    fn key(self, tabs: &[TabLabel], groups: &[TabGroup]) -> Option<FocusKey> {
        match self {
            Self::Section(_) => None,
            Self::Tab { index, .. } => Some(FocusKey::Tab(tabs[index].id)),
            Self::Group { index, .. } => Some(FocusKey::Group(groups[index].id)),
        }
    }
}

impl Projection {
    fn new(tabs: &[TabLabel], groups: &[TabGroup], active: usize) -> Self {
        let organized = tabs.iter().any(|tab| tab.pinned) || !groups.is_empty();
        let mut projection = Self {
            rows: Vec::with_capacity(tabs.len() + groups.len() + usize::from(organized) * 2),
            hidden_focus: HashMap::new(),
        };
        if organized {
            projection.rows.push(Entry::Section("Pinned"));
        }
        let mut members = HashMap::<_, Vec<usize>>::new();
        let mut ordinary = Vec::new();
        for (index, tab) in tabs.iter().enumerate() {
            if let Some(group) = tab.group {
                members.entry(group).or_default().push(index);
            } else if tab.pinned {
                projection.rows.push(Entry::Tab {
                    index,
                    nesting: Nesting::None,
                });
            } else {
                ordinary.push(index);
            }
        }
        for (index, group) in groups.iter().enumerate() {
            let members = members.remove(&group.id).unwrap_or_default();
            projection.rows.push(Entry::Group {
                index,
                members: members.len(),
            });
            for index in members {
                if group.collapsed && index != active {
                    projection
                        .hidden_focus
                        .insert(tabs[index].id, FocusKey::Group(group.id));
                } else {
                    projection.rows.push(Entry::Tab {
                        index,
                        nesting: Nesting::Group,
                    });
                }
            }
        }
        if organized && !ordinary.is_empty() {
            projection.rows.push(Entry::Section("Tabs"));
        }
        projection.append_tree(tabs, ordinary, active);
        projection
    }

    fn append_tree(&mut self, tabs: &[TabLabel], ordinary: Vec<usize>, active: usize) {
        if ordinary.iter().all(|&index| tabs[index].opener.is_none()) {
            self.rows
                .extend(ordinary.into_iter().map(|index| Entry::Tab {
                    index,
                    nesting: Nesting::None,
                }));
            return;
        }
        let mut seen: HashMap<u64, usize> = HashMap::with_capacity(ordinary.len());
        let mut branches = vec![Branch::default(); tabs.len()];
        // The browser supplies preorder. An opener outside the ordinary
        // section (or not seen yet) cannot put a row into a hidden branch.
        for &index in &ordinary {
            let tab = &tabs[index];
            if let Some(&parent) = tab.opener.and_then(|id| seen.get(&id)) {
                let owner = &mut branches[parent];
                owner.children = true;
                let depth = owner.depth + 1;
                let behind_collapsed = owner.behind_collapsed || tabs[parent].branch_collapsed;
                branches[index] = Branch {
                    parent: Some(parent),
                    depth,
                    behind_collapsed,
                    ..Branch::default()
                };
            }
            seen.insert(tab.id, index);
        }
        let mut path = tabs.get(active).and_then(|tab| seen.get(&tab.id)).copied();
        while let Some(index) = path {
            branches[index].on_active_path = true;
            path = branches[index].parent;
        }
        let has_tree = branches.iter().any(|branch| branch.children);
        for index in ordinary {
            let branch = branches[index];
            if branch.behind_collapsed && !branch.on_active_path {
                // In preorder the parent has already decided whether it is
                // visible and, if not, which visible ancestor owns focus.
                if let Some(parent) = branch.parent {
                    let parent = tabs[parent].id;
                    let fallback = self
                        .hidden_focus
                        .get(&parent)
                        .copied()
                        .unwrap_or(FocusKey::Tab(parent));
                    self.hidden_focus.insert(tabs[index].id, fallback);
                }
            } else {
                self.rows.push(Entry::Tab {
                    index,
                    nesting: if has_tree {
                        Nesting::Tree {
                            depth: branch.depth,
                            branch: branch.children,
                        }
                    } else {
                        Nesting::None
                    },
                });
            }
        }
    }

    fn fallback(&self, key: FocusKey) -> Option<FocusKey> {
        match key.row() {
            FocusKey::Tab(id) => self.hidden_focus.get(&id).copied(),
            _ => None,
        }
    }
}

struct Frame {
    visible: Rect,
    list: Arc<DisplayList>,
    hover: Vec<Rect>,
}

pub(super) struct Sidebar {
    preferred: Mode,
    reduce_motion: bool,
    scroll: f64,
    overflow: Overflow,
    selected: Option<u64>,
    last_rect: Rect,
    frame: Rc<RefCell<Frame>>,
    projection: Projection,
    inputs: Option<(Arc<[TabLabel]>, Arc<Vec<TabGroup>>, usize)>,
    ring: RefCell<Vec<(FocusKey, FocusId)>>,
}

impl Sidebar {
    pub(super) fn new(reduce_motion: bool) -> Self {
        Self {
            preferred: Mode::Expanded,
            reduce_motion,
            scroll: 0.0,
            overflow: Overflow::default(),
            selected: None,
            last_rect: Rect::ZERO,
            projection: Projection::default(),
            inputs: None,
            ring: RefCell::new(Vec::new()),
            frame: Rc::new(RefCell::new(Frame {
                visible: Rect::ZERO,
                list: Arc::new(DisplayList::new()),
                hover: Vec::new(),
            })),
        }
    }

    fn mode(&self, width: f64) -> Mode {
        if width < EXPANDED_WIDTH + MIN_CONTENT_WIDTH {
            Mode::Compact
        } else {
            self.preferred
        }
    }

    pub(super) fn width(&self, window_width: f64) -> f64 {
        match self.mode(window_width) {
            Mode::Expanded => EXPANDED_WIDTH,
            Mode::Compact => COMPACT_WIDTH.min((window_width - 1.0).max(0.0)),
        }
    }

    pub(super) fn toggle_label(&self, width: f64) -> &'static str {
        match self.mode(width) {
            Mode::Expanded => "Collapse tabs",
            Mode::Compact if width < EXPANDED_WIDTH + MIN_CONTENT_WIDTH => "Tabs are compact",
            Mode::Compact => "Expand tabs",
        }
    }

    pub(super) fn can_toggle(&self, width: f64) -> bool {
        width >= EXPANDED_WIDTH + MIN_CONTENT_WIDTH
    }

    pub(super) fn toggle(&mut self, width: f64) -> bool {
        if !self.can_toggle(width) {
            return false;
        }
        self.preferred = match self.preferred {
            Mode::Expanded => Mode::Compact,
            Mode::Compact => Mode::Expanded,
        };
        true
    }

    pub(super) fn animated_spinner(&self) -> bool {
        !self.reduce_motion
    }

    pub(super) fn scroll_by(&mut self, amount: f64) -> bool {
        let next = (self.scroll + amount).clamp(0.0, self.overflow.get());
        let changed = next != self.scroll;
        self.scroll = next;
        changed
    }

    pub(super) fn contains(&self, x: f64, y: f64) -> bool {
        self.frame.borrow().visible.contains(x, y)
    }

    pub(super) fn frame(&self) -> (Rect, Arc<DisplayList>) {
        let frame = self.frame.borrow();
        (frame.visible, Arc::clone(&frame.list))
    }

    pub(super) fn same_paint_hover(&self, before: (f64, f64), after: (f64, f64)) -> bool {
        self.frame
            .borrow()
            .hover
            .iter()
            .all(|rect| rect.contains(before.0, before.1) == rect.contains(after.0, after.1))
    }

    pub(super) fn focus_key(&self, id: FocusId) -> Option<FocusKey> {
        let ring = self.ring.borrow();
        // Sidebar controls are claimed consecutively between the toolbar
        // and any popup. Identity is stable even when that range moves.
        let offset = id.checked_sub(ring.first()?.1)? as usize;
        ring.get(offset).map(|(key, _)| *key)
    }

    pub(super) fn first_popup_id(&self, prefix: usize) -> FocusId {
        (prefix + self.ring.borrow().len()) as FocusId
    }

    pub(super) fn focus_id(&self, key: FocusKey) -> Option<FocusId> {
        let ring = self.ring.borrow();
        let lookup = |key| {
            ring.iter()
                .find(|(value, _)| *value == key)
                .map(|(_, id)| *id)
        };
        lookup(key)
            .or_else(|| lookup(key.row()))
            .or_else(|| self.projection.fallback(key).and_then(lookup))
            .or_else(|| lookup(FocusKey::NewTab))
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn look(
        &mut self,
        window: Size,
        inset: f64,
        header_height: f64,
        tabs: &Arc<[TabLabel]>,
        groups: &Arc<Vec<TabGroup>>,
        active: usize,
        focus: Option<(FocusKey, bool)>,
    ) -> Look {
        let rebuilt = self
            .inputs
            .as_ref()
            .is_none_or(|(old_tabs, old_groups, old_active)| {
                !Arc::ptr_eq(old_tabs, tabs)
                    || !Arc::ptr_eq(old_groups, groups)
                    || *old_active != active
            });
        let mut layout_changed = false;
        if rebuilt {
            let projection = Projection::new(tabs, groups, active);
            layout_changed =
                self.inputs
                    .as_ref()
                    .is_none_or(|(old_tabs, old_groups, _)| {
                        self.projection.rows.len() != projection.rows.len()
                            || self.projection.rows.iter().zip(&projection.rows).any(
                                |(old, new)| {
                                    old.height() != new.height()
                                        || old.key(old_tabs, old_groups) != new.key(tabs, groups)
                                },
                            )
                    });
            self.projection = projection;
            self.inputs = Some((Arc::clone(tabs), Arc::clone(groups), active));
        }
        let width = self.width(window.width);
        let rect = Rect::new(0.0, 0.0, width, window.height);
        let list_height = (rect.height - 4.0 * inset - header_height - ROW_HEIGHT).max(0.0);
        let selected = tabs.get(active).map(|tab| tab.id);
        let previous = std::mem::replace(&mut self.selected, selected);
        let resized = rect != std::mem::replace(&mut self.last_rect, rect);
        let reveal_focus = focus.and_then(|(key, changed)| {
            (changed || resized || layout_changed)
                .then(|| self.projection.fallback(key).unwrap_or_else(|| key.row()))
        });
        let reveal_selected = (resized || previous != selected || layout_changed)
            .then_some(selected)
            .flatten()
            .map(FocusKey::Tab);
        let mut top = 0.0;
        let mut desired = None;
        let mut selected_bounds = None;
        for entry in &self.projection.rows {
            let bottom = top + entry.height();
            let key = entry.key(tabs, groups);
            if key.is_some() && key == reveal_focus {
                desired = Some((top, bottom));
            }
            if key.is_some() && key == reveal_selected {
                selected_bounds = Some((top, bottom));
            }
            top = bottom + ROW_GAP;
        }
        if let Some((top, bottom)) = desired.or(selected_bounds) {
            self.scroll = self.scroll.min(top).max(bottom - list_height);
        }
        let overflow = (top - ROW_GAP - list_height).max(0.0);
        self.scroll = self.scroll.clamp(0.0, overflow);
        Look {
            rect,
            compact: self.mode(window.width) == Mode::Compact,
            scroll: self.scroll,
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn panel(
        &self,
        look: Look,
        tabs: &[TabLabel],
        groups: &[TabGroup],
        drop_group: Option<TabGroupId>,
        active: usize,
        spinner: Option<f32>,
        focus: &Focus,
        cx: &mut Cx,
        places: &Placements,
        header: Child<UiAction>,
    ) -> Child<UiAction> {
        places.borrow_mut().clear();
        let theme = cx.theme.clone();
        let width = (look.rect.width - theme.inset * 2.0).max(0.0);
        let mut ring = self.ring.borrow_mut();
        ring.clear();
        let mut claim = |key| {
            let id = focus.claim(true);
            ring.push((key, id));
            id
        };
        let new_tab_id = claim(FocusKey::NewTab);
        let primary: Child<UiAction> = Box::new(Painted::new(16.0, 16.0, move |rect, cx, list| {
            icon::plus(list, rect, cx.theme.accent);
        }));
        let label: Child<UiAction> = if look.compact {
            Box::new(Align::centre(primary))
        } else {
            Box::new(Padding::new(
                Insets::symmetric(10.0, 0.0),
                Box::new(Stack::row(
                    theme.gap,
                    vec![
                        Box::new(Align::centre(primary)),
                        Box::new(Align::left(Box::new(Label::new(
                            "New tab",
                            theme.font_size,
                            theme.ink,
                        )))),
                    ],
                )),
            ))
        };
        let new: Child<UiAction> = Box::new(Fixed::new(
            width,
            ROW_HEIGHT,
            Box::new(
                Button::new(
                    UiAction::NewTab,
                    Box::new(Named::new(
                        "New tab",
                        Box::new(
                            Background::new(theme.raised, theme.radius, label)
                                .on_hover(theme.hover)
                                .on_press(theme.press),
                        ),
                    )),
                )
                .focus(new_tab_id),
            ),
        ));

        let row_width = width;
        let rows = self
            .projection
            .rows
            .iter()
            .map(|entry| match *entry {
                Entry::Section(name) => {
                    let label: Child<UiAction> = if look.compact {
                        Box::new(Align::centre(Box::new(Painted::new(
                            14.0,
                            1.0,
                            |rect, cx, list| {
                                fill_rounded(list, rect, cx.theme.border, 0.0);
                            },
                        ))))
                    } else {
                        Box::new(Padding::new(
                            Insets::symmetric(10.0, 0.0),
                            Box::new(Align::left(Box::new(Label::new(
                                name,
                                theme.font_size_small,
                                theme.ink_dim,
                            )))),
                        ))
                    };
                    Box::new(Fixed::height(entry.height(), label)) as Child<UiAction>
                }
                Entry::Group { index, members } => {
                    let group = &groups[index];
                    let id = claim(FocusKey::Group(group.id));
                    let menu = (!look.compact).then(|| claim(FocusKey::GroupMenu(group.id)));
                    let row = Row::group(cx, group, id, menu, members, look.compact, row_width)
                        .with_drop_target(drop_group == Some(group.id));
                    Box::new(Fixed::height(
                        ROW_HEIGHT,
                        Box::new(
                            Button::new(
                                UiAction::SetTabGroupCollapsed(group.id, !group.collapsed),
                                Box::new(row),
                            )
                            .value(if group.collapsed {
                                "collapsed"
                            } else {
                                "expanded"
                            })
                            .focus(id),
                        ),
                    )) as Child<UiAction>
                }
                Entry::Tab { index, nesting } => {
                    let tab = &tabs[index];
                    let id = claim(FocusKey::Tab(tab.id));
                    let branch = nesting
                        .has_branch()
                        .then(|| claim(FocusKey::Branch(tab.id)));
                    let menu = (!look.compact).then(|| claim(FocusKey::TabMenu(tab.id)));
                    let close = (!look.compact).then(|| claim(FocusKey::CloseTab(tab.id)));
                    let inset = nesting.inset(look.compact);
                    let row = Row::new(
                        cx,
                        tab,
                        id,
                        RowActions {
                            branch,
                            menu,
                            close,
                        },
                        index == active,
                        TabStyle {
                            nesting,
                            compact: look.compact,
                            width: (row_width - inset).max(0.0),
                        },
                        self.animated_spinner().then_some(spinner).flatten(),
                    );
                    let value = if index == active {
                        "selected"
                    } else {
                        "not selected"
                    };
                    let button = Box::new(Track::new(
                        Rc::clone(places),
                        tab.id,
                        Box::new(
                            Button::new(UiAction::SelectTabId(tab.id), Box::new(row))
                                .role(Role::Tab)
                                .value(value)
                                .focus(id)
                                .capture(CaptureId::new(tab.id)),
                        ),
                    ));
                    Box::new(Fixed::height(
                        ROW_HEIGHT,
                        Box::new(Padding::new(
                            Insets {
                                left: inset,
                                ..Insets::all(0.0)
                            },
                            button,
                        )),
                    )) as Child<UiAction>
                }
            })
            .collect();

        let list: Child<UiAction> = Box::new(TabList {
            inner: Scroll::new(
                look.scroll,
                Rc::clone(&self.overflow),
                Box::new(Padding::new(
                    Insets::all(FOCUS_GUTTER),
                    Box::new(Stack::column(ROW_GAP, rows)),
                )),
            )
            .bar(false),
            rect: Rect::ZERO,
            scroll: look.scroll,
            overflow: Rc::clone(&self.overflow),
        });
        let child = Box::new(Padding::new(
            Insets::all(theme.inset),
            Box::new(Stack::column(
                theme.inset,
                vec![
                    Box::new(Fixed::new(width, theme.control_size, header)),
                    new,
                    list,
                ],
            )),
        ));
        Box::new(Panel {
            rect: look.rect,
            child,
            frame: Rc::clone(&self.frame),
        })
    }
}

#[derive(Clone, Copy, PartialEq)]
pub(super) struct Look {
    rect: Rect,
    compact: bool,
    scroll: f64,
}

impl Look {
    pub(super) fn width(self) -> f64 {
        self.rect.width
    }

    pub(super) fn compact(self) -> bool {
        self.compact
    }
}

/// Scroll owns drawing and input clipping. Keep accessible names and stable
/// positions in the control list, but give scrolled-out rows no hit bounds.
struct TabList {
    inner: Scroll<UiAction>,
    rect: Rect,
    scroll: f64,
    overflow: Overflow,
}

impl Widget<UiAction> for TabList {
    fn measure(&mut self, available: Size, cx: &mut Cx) -> Size {
        self.inner.measure(
            Size::new(
                available.width + 2.0 * FOCUS_GUTTER,
                available.height + 2.0 * FOCUS_GUTTER,
            ),
            cx,
        );
        available
    }

    fn place(&mut self, rect: Rect, cx: &mut Cx) {
        self.rect = rect;
        // The extra room is outside the rows; neither the scroll clip nor the
        // scrollbar should cut through a focus ring or a close button.
        self.inner.place(rect.inflate(FOCUS_GUTTER), cx);
    }

    fn flex(&self) -> f64 {
        self.inner.flex()
    }

    fn draw(&mut self, cx: &mut Cx, list: &mut DisplayList) {
        let start = cx.paint_hover.as_ref().map_or(0, Vec::len);
        self.inner.draw(cx, list);
        if let Some(regions) = &mut cx.paint_hover {
            for region in &mut regions[start..] {
                *region = intersect(*region, self.rect);
            }
        }
        let overflow = self.overflow.get();
        let track = self.rect.height;
        if overflow > 0.0 && track > 0.0 {
            let thumb = (track * track / (track + overflow)).clamp(24.0_f64.min(track), track);
            let top = self.rect.y + (track - thumb) * self.scroll.clamp(0.0, overflow) / overflow;
            fill_rounded(
                list,
                Rect::new(self.rect.x + self.rect.width + 4.0, top, 2.0, thumb),
                cx.theme.ink_disabled,
                1.0,
            );
        }
    }

    fn event(&mut self, event: &Event, cx: &mut Cx) -> Option<UiAction> {
        self.inner.event(event, cx)
    }

    fn describe(&self, out: &mut Vec<Described>) {
        let start = out.len();
        self.inner.describe(out);
        for node in &mut out[start..] {
            node.rect = intersect(node.rect, self.rect);
        }
    }
}

fn intersect(left: Rect, right: Rect) -> Rect {
    let rect = left.to_kurbo().intersect(right.to_kurbo());
    Rect::new(rect.x0, rect.y0, rect.width(), rect.height())
}

#[derive(Clone, Copy)]
struct RowActions {
    branch: Option<FocusId>,
    menu: Option<FocusId>,
    close: Option<FocusId>,
}

struct TabStyle {
    nesting: Nesting,
    compact: bool,
    width: f64,
}

struct Row {
    rect: Rect,
    title: String,
    id: FocusId,
    actions: RowActions,
    selected: bool,
    compact: bool,
    group: bool,
    drop_target: bool,
    tree_guide: bool,
    disclosure_lane: bool,
    disclosure: Option<Child<UiAction>>,
    mark: Child<UiAction>,
    label: Option<Child<UiAction>>,
    menu: Option<Child<UiAction>>,
    close: Option<Child<UiAction>>,
}

impl Row {
    fn new(
        cx: &mut Cx,
        tab: &TabLabel,
        id: FocusId,
        actions: RowActions,
        selected: bool,
        style: TabStyle,
        spinner: Option<f32>,
    ) -> Self {
        let TabStyle {
            nesting,
            compact,
            width,
        } = style;
        let theme = cx.theme.clone();
        let title = if tab.title.trim().is_empty() {
            "New tab"
        } else {
            &tab.title
        };
        let mark_ink = if selected || tab.loading {
            theme.accent
        } else {
            theme.ink_dim
        };
        let monogram = (compact && !tab.loading)
            .then(|| title.chars().find(|c| c.is_alphanumeric()))
            .flatten();
        let mark: Child<UiAction> = match monogram {
            Some(letter) => Box::new(Align::centre(Box::new(Label::new(
                letter.to_uppercase().collect::<String>(),
                theme.font_size,
                theme.ink,
            )))),
            None => {
                let (loading, pinned) = (tab.loading, tab.pinned);
                Box::new(Align::centre(Box::new(Painted::new(
                    16.0,
                    16.0,
                    move |rect, _, list| {
                        if loading {
                            icon::reload(list, rect, spinner, mark_ink);
                        } else if pinned && !compact {
                            icon::pin(list, rect, mark_ink);
                        } else {
                            icon::dot(list, rect, mark_ink);
                        }
                    },
                ))))
            }
        };
        Self {
            rect: Rect::ZERO,
            title: if tab.pinned {
                format!("Pinned: {title}")
            } else {
                title.to_owned()
            },
            id,
            actions,
            selected,
            compact,
            group: false,
            drop_target: false,
            tree_guide: nesting.has_guide(),
            disclosure_lane: nesting.is_tree(),
            disclosure: actions
                .branch
                .map(|id| Self::disclosure(&theme, id, tab, title)),
            mark,
            label: (!compact).then(|| {
                let width = width
                    - if nesting.is_tree() {
                        BRANCH_CONTROL_WIDTH
                    } else {
                        0.0
                    };
                Self::label(cx, title, width, 2, theme.ink)
            }),
            menu: actions.menu.map(|id| {
                Self::control(
                    &theme,
                    id,
                    UiAction::ShowTabActions(tab.id),
                    "Tab actions",
                    icon::ellipsis,
                )
            }),
            close: actions.close.map(|id| {
                Self::control(
                    &theme,
                    id,
                    UiAction::CloseTabId(tab.id),
                    "Close tab",
                    icon::cross,
                )
            }),
        }
    }

    fn group(
        cx: &mut Cx,
        group: &TabGroup,
        id: FocusId,
        menu: Option<FocusId>,
        members: usize,
        compact: bool,
        width: f64,
    ) -> Self {
        let theme = cx.theme.clone();
        let direction = if group.collapsed {
            icon::Direction::Right
        } else {
            icon::Direction::Down
        };
        let short = group.name.chars().find(|c| c.is_alphanumeric());
        let mark: Child<UiAction> = if let (true, Some(letter)) = (compact, short) {
            Box::new(crate::widget::Overlay::new(vec![
                Box::new(Align::centre(Box::new(Label::new(
                    letter.to_uppercase().collect::<String>(),
                    theme.font_size,
                    theme.ink,
                )))),
                Box::new(Painted::new(16.0, 16.0, move |rect, cx, list| {
                    let mini = Rect::new(
                        rect.x + rect.width - 11.0,
                        rect.y + rect.height - 11.0,
                        8.0,
                        8.0,
                    );
                    icon::chevron(list, mini, direction, cx.theme.ink_dim);
                })),
            ]))
        } else {
            Box::new(Align::centre(Box::new(Painted::new(
                16.0,
                16.0,
                move |rect, cx, list| icon::chevron(list, rect, direction, cx.theme.ink_dim),
            ))))
        };
        let text = format!("{} · {members}", group.name);
        Self {
            rect: Rect::ZERO,
            title: group.name.clone(),
            id,
            actions: RowActions {
                branch: None,
                menu,
                close: None,
            },
            selected: false,
            compact,
            group: true,
            drop_target: false,
            tree_guide: false,
            disclosure_lane: false,
            disclosure: None,
            mark,
            label: (!compact).then(|| Self::label(cx, &text, width, 1, theme.ink)),
            menu: menu.map(|id| {
                Self::control(
                    &theme,
                    id,
                    UiAction::ShowTabGroupActions(group.id),
                    "Group actions",
                    icon::ellipsis,
                )
            }),
            close: None,
        }
    }

    fn disclosure(theme: &Theme, id: FocusId, tab: &TabLabel, title: &str) -> Child<UiAction> {
        let collapsed = tab.branch_collapsed;
        let (direction, verb, state) = if collapsed {
            (icon::Direction::Right, "Expand", "collapsed")
        } else {
            (icon::Direction::Down, "Collapse", "expanded")
        };
        Box::new(
            Self::button(
                theme,
                id,
                UiAction::SetTabBranchCollapsed(tab.id, !collapsed),
                &format!("{verb} branch: {title}"),
                move |list, rect, ink| icon::chevron(list, rect, direction, ink),
            )
            .value(state),
        )
    }

    fn with_drop_target(mut self, target: bool) -> Self {
        self.drop_target = target;
        self
    }

    fn label(
        cx: &mut Cx,
        title: &str,
        width: f64,
        controls: u8,
        ink: otlyra_gfx::peniko::Color,
    ) -> Child<UiAction> {
        let size = cx.theme.font_size;
        let width =
            (width - 30.0 - cx.theme.gap - f64::from(controls) * cx.theme.control_size - 7.0)
                .max(0.0);
        let name = controls::elide(cx, title, width, size, Elide::End);
        Box::new(Align::left(Box::new(Label::new(name, size, ink))))
    }

    fn control(
        theme: &Theme,
        id: FocusId,
        action: UiAction,
        name: &str,
        mark: fn(&mut DisplayList, Rect, otlyra_gfx::peniko::Color),
    ) -> Child<UiAction> {
        Box::new(Self::button(theme, id, action, name, mark))
    }

    fn button(
        theme: &Theme,
        id: FocusId,
        action: UiAction,
        name: &str,
        mark: impl Fn(&mut DisplayList, Rect, otlyra_gfx::peniko::Color) + 'static,
    ) -> Button<UiAction> {
        let mark = Box::new(Painted::new(14.0, 14.0, move |rect, cx, list| {
            mark(list, rect, cx.theme.ink_dim);
        }));
        Button::new(
            action,
            Box::new(Named::new(
                name,
                Box::new(
                    Background::new(
                        Theme::CLEAR,
                        theme.radius_small,
                        Box::new(Align::centre(mark)),
                    )
                    .on_hover(theme.hover)
                    .on_press(theme.press),
                ),
            )),
        )
        .focus(id)
    }

    fn disclosure_width(&self, width: f64) -> f64 {
        if !self.disclosure_lane {
            0.0
        } else if self.compact {
            // Keep the tab's centre clickable as a selection target in a
            // narrow row; the independently focusable arrow sits at its end.
            (width * 0.44).min(16.0)
        } else {
            BRANCH_CONTROL_WIDTH
        }
    }

    fn show_actions(&self, cx: &Cx) -> bool {
        cx.hovered(self.rect)
            || cx.focus.is_some_and(|id| {
                id == self.id
                    || [self.actions.branch, self.actions.close, self.actions.menu]
                        .contains(&Some(id))
            })
    }
}

impl Widget<UiAction> for Row {
    fn measure(&mut self, available: Size, cx: &mut Cx) -> Size {
        let disclosure = self.disclosure_width(available.width);
        if let Some(button) = &mut self.disclosure {
            button.measure(Size::new(disclosure, cx.theme.control_size), cx);
        }
        let mark = Size::new(
            if self.compact {
                (available.width - disclosure).max(0.0)
            } else {
                20.0
            },
            available.height,
        );
        self.mark.measure(mark, cx);
        if let Some(label) = &mut self.label {
            label.measure(available, cx);
        }
        let size = Size::new(cx.theme.control_size, cx.theme.control_size);
        for button in self.menu.iter_mut().chain(self.close.iter_mut()) {
            button.measure(size, cx);
        }
        available
    }

    fn place(&mut self, rect: Rect, cx: &mut Cx) {
        self.rect = rect;
        let control = cx.theme.control_size;
        let disclosure = self.disclosure_width(rect.width);
        if let Some(button) = &mut self.disclosure {
            let x = if self.compact {
                rect.x + rect.width - disclosure
            } else {
                rect.x + 4.0
            };
            button.place(
                Rect::new(
                    x,
                    rect.y + (rect.height - control) / 2.0,
                    disclosure,
                    control,
                ),
                cx,
            );
        }
        if self.compact {
            self.mark.place(
                Rect::new(
                    rect.x,
                    rect.y,
                    (rect.width - disclosure).max(0.0),
                    rect.height,
                ),
                cx,
            );
            return;
        }
        self.mark.place(
            Rect::new(rect.x + 10.0 + disclosure, rect.y, 20.0, rect.height),
            cx,
        );
        let mut trailing = rect.x + rect.width - 4.0;
        for button in self.close.iter_mut().chain(self.menu.iter_mut()) {
            trailing -= control;
            button.place(
                Rect::new(
                    trailing,
                    rect.y + (rect.height - control) / 2.0,
                    control,
                    control,
                ),
                cx,
            );
        }
        let label_start = rect.x + 30.0 + disclosure + cx.theme.gap;
        if let Some(label) = &mut self.label {
            label.place(
                Rect::new(
                    label_start,
                    rect.y,
                    (trailing - 3.0 - label_start).max(0.0),
                    rect.height,
                ),
                cx,
            );
        }
    }

    fn draw(&mut self, cx: &mut Cx, list: &mut DisplayList) {
        if let Some(regions) = &mut cx.paint_hover {
            regions.push(self.rect);
        }
        let theme = &cx.theme;
        if self.tree_guide {
            let dx = if self.compact { 2.0 } else { 5.0 };
            fill_rounded(
                list,
                Rect::new(
                    self.rect.x - dx,
                    self.rect.y - ROW_GAP / 2.0,
                    1.0,
                    self.rect.height + ROW_GAP,
                ),
                theme.border,
                0.0,
            );
            if !self.compact {
                fill_rounded(
                    list,
                    Rect::new(
                        self.rect.x - dx,
                        self.rect.y + self.rect.height / 2.0,
                        dx - 1.0,
                        1.0,
                    ),
                    theme.border,
                    0.0,
                );
            }
        }
        if self.selected || self.group || cx.hovered(self.rect) {
            let color = if self.selected {
                theme.selection
            } else if cx.pressed(self.rect) {
                theme.press
            } else if cx.hovered(self.rect) {
                theme.hover
            } else {
                theme.raised
            };
            fill_rounded(list, self.rect, color, theme.radius);
        }
        if self.selected {
            fill_rounded(
                list,
                Rect::new(
                    self.rect.x + 2.0,
                    self.rect.y + (self.rect.height - 12.0) / 2.0,
                    2.0,
                    12.0,
                ),
                theme.accent,
                1.0,
            );
        }
        if self.drop_target {
            crate::widget::ring(list, self.rect, theme.accent, theme.radius, 1.0);
        }
        self.mark.draw(cx, list);
        if let Some(button) = &mut self.disclosure {
            button.draw(cx, list);
        }
        if let Some(label) = &mut self.label {
            label.draw(cx, list);
        }
        if self.show_actions(cx) {
            for button in self.menu.iter_mut().chain(self.close.iter_mut()) {
                button.draw(cx, list);
            }
        }
    }

    fn event(&mut self, event: &Event, cx: &mut Cx) -> Option<UiAction> {
        self.disclosure
            .iter_mut()
            .chain(self.menu.iter_mut())
            .chain(self.close.iter_mut())
            .find_map(|button| button.event(event, cx))
    }

    fn describe(&self, out: &mut Vec<Described>) {
        for button in self
            .disclosure
            .iter()
            .chain(self.menu.iter())
            .chain(self.close.iter())
        {
            button.describe(out);
        }
    }

    fn label_text(&self) -> Option<String> {
        Some(self.title.clone())
    }
}

struct Panel {
    rect: Rect,
    child: Child<UiAction>,
    frame: Rc<RefCell<Frame>>,
}

impl Widget<UiAction> for Panel {
    fn measure(&mut self, _: Size, cx: &mut Cx) -> Size {
        self.child
            .measure(Size::new(self.rect.width, self.rect.height), cx)
    }

    fn place(&mut self, _: Rect, cx: &mut Cx) {
        self.child.place(self.rect, cx);
    }

    fn draw(&mut self, cx: &mut Cx, _: &mut DisplayList) {
        let mut list = DisplayList::new();
        fill_rounded(&mut list, self.rect, cx.theme.surface_sunken, 0.0);
        let line = cx.theme.hairline_width.min(self.rect.width);
        fill_rounded(
            &mut list,
            Rect::new(
                self.rect.x + self.rect.width - line,
                self.rect.y,
                line,
                self.rect.height,
            ),
            cx.theme.hairline,
            0.0,
        );
        let mut hover = std::mem::take(&mut self.frame.borrow_mut().hover);
        hover.clear();
        let outer_hover = cx.paint_hover.replace(hover);
        self.child.draw(cx, &mut list);
        let hover = std::mem::replace(&mut cx.paint_hover, outer_hover).unwrap_or_default();
        self.frame.replace(Frame {
            visible: self.rect,
            list: Arc::new(list),
            hover,
        });
    }

    fn event(&mut self, event: &Event, cx: &mut Cx) -> Option<UiAction> {
        if event.from_pointer() && !cx.hovered(self.rect) {
            return None;
        }
        self.child.event(event, cx)
    }

    fn describe(&self, out: &mut Vec<Described>) {
        self.child.describe(out);
    }
}
