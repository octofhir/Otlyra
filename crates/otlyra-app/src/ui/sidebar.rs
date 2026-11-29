//! The native tab drawer, painted into its own scene layer.

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use otlyra_gfx::DisplayList;

use super::{TabLabel, UI_HEIGHT, UiAction, tab};
use crate::widget::controls::{self, Emphasis};
use crate::widget::{
    Align, Child, Cx, Described, Event, Fixed, Focus, Insets, Label, Overflow, Padding, Placed,
    Placements, Rect, Report, Scroll, Size, Stack, Track, Widget, fill_rounded, ring,
};

const WIDTH: f64 = 248.0;
const INSET: f64 = 8.0;
const EDGE: f64 = 12.0;
const SLIDE: Duration = Duration::from_millis(210);
const HIGHLIGHT: Duration = Duration::from_millis(150);

struct Frame {
    visible: Rect,
    list: Arc<DisplayList>,
    hover: Vec<Rect>,
}

pub(super) struct Sidebar {
    latched: bool,
    peek: bool,
    reduce_motion: bool,
    from: f64,
    changed: Option<Instant>,
    scroll: f64,
    overflow: Overflow,
    scroll_window: Placed,
    peek_area: Rect,
    reveal_selection: bool,
    selected: Option<u64>,
    selection_at: Option<Instant>,
    previous_selection: Option<(u64, f32)>,
    hover: Option<(u64, Option<Instant>)>,
    leaving_hover: Option<(u64, f32, Instant)>,
    frame: Rc<RefCell<Frame>>,
    empty: Arc<DisplayList>,
}

impl Sidebar {
    pub(super) fn new(reduce_motion: bool) -> Self {
        let empty = Arc::new(DisplayList::new());
        Self {
            latched: true,
            peek: false,
            reduce_motion,
            from: 1.0,
            changed: None,
            scroll: 0.0,
            overflow: Overflow::default(),
            scroll_window: Rc::new(std::cell::Cell::new(Rect::ZERO)),
            peek_area: Rect::ZERO,
            reveal_selection: true,
            selected: None,
            selection_at: None,
            previous_selection: None,
            hover: None,
            leaving_hover: None,
            frame: Rc::new(RefCell::new(Frame {
                visible: Rect::ZERO,
                list: Arc::clone(&empty),
                hover: Vec::new(),
            })),
            empty,
        }
    }

    pub(super) fn open(&self) -> bool {
        self.latched || self.peek
    }

    fn progress(&self, now: Instant) -> f64 {
        let target = f64::from(u8::from(self.open()));
        self.changed.map_or(target, |start| {
            self.from + (target - self.from) * ease(start, now, SLIDE)
        })
    }

    fn set_open(&mut self, latched: bool, peek: bool, now: Instant) -> bool {
        let from = self.progress(now);
        let was_open = self.open();
        self.latched = latched;
        self.peek = peek;
        if was_open == self.open() {
            return false;
        }
        self.from = from;
        self.changed = (!self.reduce_motion).then_some(now);
        self.reveal_selection = self.open();
        true
    }

    pub(super) fn toggle(&mut self, now: Instant) {
        self.set_open(!self.open(), false, now);
    }

    pub(super) fn close(&mut self, now: Instant) -> bool {
        self.set_open(false, false, now)
    }

    pub(super) fn pointer_moved(
        &mut self,
        point: (f64, f64),
        held: bool,
        places: &Placements,
        now: Instant,
    ) {
        let (x, y) = point;
        if !held && !self.latched {
            let edge = x <= EDGE && self.peek_area.contains(x, y);
            self.set_open(
                false,
                edge || self.peek && self.peek_area.contains(x, y),
                now,
            );
        }
        let hovered = if self.scroll_window.get().contains(x, y) && self.contains(x, y) {
            places
                .borrow()
                .iter()
                .find(|(_, rect)| rect.contains(x, y))
                .map(|(id, _)| *id)
        } else {
            None
        };
        if self.hover.map(|(id, _)| id) != hovered {
            self.leaving_hover = self
                .hover
                .and_then(|(id, at)| (!self.reduce_motion).then(|| (id, opacity(at, now), now)));
            self.hover = hovered.map(|id| (id, (!self.reduce_motion).then_some(now)));
        }
    }

    pub(super) fn scroll_by(&mut self, amount: f64) {
        self.scroll = (self.scroll + amount).clamp(0.0, self.overflow.get());
        self.reveal_selection = false;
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

    pub(super) fn animating(&self) -> bool {
        self.changed.is_some()
            || self.selection_at.is_some()
            || self.open()
                && (self.reveal_selection
                    || self.leaving_hover.is_some()
                    || self.hover.is_some_and(|(_, at)| at.is_some()))
    }

    pub(super) fn look(
        &mut self,
        width: f64,
        height: f64,
        active: Option<u64>,
        places: &Placements,
        now: Instant,
    ) -> Look {
        if self.selected != active {
            let animate = !self.reduce_motion;
            self.previous_selection = self
                .selected
                .filter(|_| animate)
                .map(|id| (id, 0.28 + opacity(self.selection_at, now) * 0.72));
            self.selection_at = self.previous_selection.map(|_| now);
            self.selected = active;
            self.reveal_selection = self.open();
        }
        // Settle on the frame that actually paints the endpoint, even when a
        // delayed compositor skips over the animation deadline.
        if self.changed.is_some_and(|start| !due(start, now, SLIDE)) {
            self.changed = None;
        }
        if self
            .selection_at
            .is_some_and(|start| !due(start, now, HIGHLIGHT))
        {
            self.selection_at = None;
            self.previous_selection = None;
        }
        if let Some((_, at)) = self.hover.as_mut()
            && at.is_some_and(|start| !due(start, now, HIGHLIGHT))
        {
            *at = None;
        }
        if self
            .leaving_hover
            .is_some_and(|(_, _, start)| !due(start, now, HIGHLIGHT))
        {
            self.leaving_hover = None;
        }
        let progress = self.progress(now);
        let panel_width = WIDTH.min((width - INSET * 2.0).max(0.0));
        let panel_height = (height - UI_HEIGHT - INSET * 2.0).max(0.0);
        self.peek_area = if panel_width > 0.0 && panel_height > 0.0 {
            Rect::new(0.0, UI_HEIGHT, panel_width + INSET, panel_height + INSET)
        } else {
            Rect::ZERO
        };
        let rect = if progress > 0.0 && panel_width > 0.0 && panel_height > 0.0 {
            Rect::new(
                INSET - (1.0 - progress) * (panel_width + INSET),
                UI_HEIGHT + INSET,
                panel_width,
                panel_height,
            )
        } else {
            Rect::ZERO
        };
        if panel_height == 0.0 || panel_width == 0.0 || active.is_none() {
            self.reveal_selection = false;
        }
        if self.reveal_selection
            && rect != Rect::ZERO
            && let Some((_, row)) = places.borrow().iter().find(|(id, _)| Some(*id) == active)
        {
            let window = self.scroll_window.get();
            let delta = if row.y < window.y {
                row.y - window.y
            } else {
                (row.y + row.height - window.y - window.height).max(0.0)
            };
            self.scroll_by(delta);
        }
        self.scroll = self.scroll.min(self.overflow.get());
        Look {
            rect,
            scroll: self.scroll,
            selection: opacity(self.selection_at, now),
            previous_selection: self.previous_selection,
            hover: self.hover.map(|(id, start)| (id, opacity(start, now))),
            leaving_hover: self
                .leaving_hover
                .map(|(id, alpha, start)| (id, alpha * (1.0 - opacity(Some(start), now)))),
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn panel(
        &self,
        look: Look,
        tabs: &[TabLabel],
        active: usize,
        spinner: Option<f32>,
        focus: &Focus,
        cx: &mut Cx,
        places: &Placements,
    ) -> Option<Child<UiAction>> {
        places.borrow_mut().clear();
        if look.rect == Rect::ZERO {
            let mut frame = self.frame.borrow_mut();
            frame.visible = Rect::ZERO;
            frame.list = Arc::clone(&self.empty);
            frame.hover.clear();
            return None;
        }
        let theme = cx.theme.clone();
        let width = (look.rect.width - INSET * 2.0).max(0.0);
        let rows = tabs
            .iter()
            .enumerate()
            .map(|(index, label)| {
                let hover = [look.hover, look.leaving_hover]
                    .into_iter()
                    .flatten()
                    .filter(|(id, _)| *id == label.id)
                    .fold(0.0_f32, |alpha, (_, next)| alpha.max(next));
                let selection = if index == active {
                    0.28 + look.selection * 0.72
                } else {
                    look.previous_selection
                        .filter(|(id, _)| *id == label.id)
                        .map_or(0.0, |(_, alpha)| alpha * (1.0 - look.selection))
                };
                Box::new(Track::new(
                    Rc::clone(places),
                    label.id,
                    Box::new(Fixed::height(
                        38.0,
                        tab(
                            &theme,
                            focus,
                            cx,
                            label,
                            index == active,
                            width,
                            spinner,
                            Some((selection, hover)),
                        ),
                    )),
                )) as Child<UiAction>
            })
            .collect();
        let title = Box::new(Fixed::height(
            34.0,
            Box::new(Padding::new(
                Insets::symmetric(INSET, 0.0),
                Box::new(Align::left(Box::new(Label::new(
                    "Tabs",
                    theme.font_size_small,
                    theme.ink_dim,
                )))),
            )),
        ));
        let scroll = Box::new(Report::new(
            Rc::clone(&self.scroll_window),
            Box::new(Scroll::new(
                look.scroll,
                Rc::clone(&self.overflow),
                Box::new(Stack::column(4.0, rows)),
            )),
        ));
        let new = controls::button(
            &theme,
            focus,
            UiAction::NewTab,
            "New tab",
            Emphasis::Quiet,
            true,
        );
        let child: Child<UiAction> = Box::new(Padding::new(
            Insets::all(INSET),
            Box::new(Stack::column(4.0, vec![title, scroll, new])),
        ));
        Some(Box::new(Panel {
            rect: look.rect,
            child,
            frame: Rc::clone(&self.frame),
        }))
    }
}

#[derive(Clone, Copy, PartialEq)]
pub(super) struct Look {
    rect: Rect,
    scroll: f64,
    selection: f32,
    previous_selection: Option<(u64, f32)>,
    hover: Option<(u64, f32)>,
    leaving_hover: Option<(u64, f32)>,
}

impl Look {
    pub(super) fn title_opacity(self) -> f32 {
        if self.rect == Rect::ZERO {
            0.55 + self.selection * 0.45
        } else {
            1.0
        }
    }
}

fn due(start: Instant, now: Instant, duration: Duration) -> bool {
    now.saturating_duration_since(start) < duration
}

fn opacity(start: Option<Instant>, now: Instant) -> f32 {
    start.map_or(1.0, |start| ease(start, now, HIGHLIGHT) as f32)
}

fn ease(start: Instant, now: Instant, duration: Duration) -> f64 {
    let t = (now.saturating_duration_since(start).as_secs_f64() / duration.as_secs_f64()).min(1.0);
    1.0 - (1.0 - t).powi(3)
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
        fill_rounded(&mut list, self.rect, cx.theme.surface_sunken, 14.0);
        ring(&mut list, self.rect, cx.theme.border, 14.0, 1.0);
        let mut hover = std::mem::take(&mut self.frame.borrow_mut().hover);
        hover.clear();
        let outer_hover = cx.paint_hover.replace(hover);
        self.child.draw(cx, &mut list);
        let hover = std::mem::replace(&mut cx.paint_hover, outer_hover).unwrap_or_default();
        let x = self.rect.x.max(0.0);
        let width = (self.rect.x + self.rect.width - x).max(0.0);
        let visible = Rect::new(x, self.rect.y, width, self.rect.height);
        self.frame.replace(Frame {
            visible,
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
        let start = out.len();
        self.child.describe(out);
        let visible = self.frame.borrow().visible.to_kurbo();
        for node in &mut out[start..] {
            let rect = node.rect.to_kurbo().intersect(visible);
            node.rect = Rect::new(rect.x0, rect.y0, rect.width(), rect.height());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reversing_the_drawer_keeps_its_position_and_paints_the_endpoint() {
        let mut sidebar = Sidebar::new(false);
        let places = Placements::default();
        let start = Instant::now();
        let open = sidebar.look(900.0, 600.0, None, &places, start).rect;
        sidebar.close(start);
        let midway = start + SLIDE / 2;
        let before = sidebar.look(900.0, 600.0, None, &places, midway).rect;
        assert!(before.x < open.x);
        sidebar.toggle(midway);
        assert_eq!(
            sidebar.look(900.0, 600.0, None, &places, midway).rect,
            before
        );
        assert!(sidebar.animating());
        assert_eq!(
            sidebar
                .look(900.0, 600.0, None, &places, midway + SLIDE * 2)
                .rect,
            open
        );
        assert!(!sidebar.animating());
    }
}
