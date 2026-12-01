//! The pointer: what is under it, and what a press, a move and a release do.
//!
//! Every answer is read from the last frame's hit-test targets, because a press
//! lands on what the reader was looking at rather than on what would be built now
//! — which is also why the reverse question, where a box was drawn, is answered
//! here. Its own module because the walk a press takes — from a point to a box,
//! from the box to its element, from the element to the control it acts on — is
//! one route, and everything that takes it is here.

use otlyra_dom::NodeId;
use otlyra_layout::BoxId;

use super::PageScene;
use super::field::word_around;

impl PageScene {
    /// The topmost box at `point`, in window logical coordinates.
    ///
    /// Reads the last frame's targets: a click lands on what the user was looking
    /// at, which is the frame that was on screen, not the one that would be built
    /// now.
    pub fn box_at(&self, x: f64, y: f64) -> Option<BoxId> {
        let point = otlyra_gfx::kurbo::Point::new(x, y);
        self.targets_on_screen()
            .rev()
            .find(|(rect, _)| rect.contains(point))
            .map(|(_, id)| id)
    }

    /// The element the pointer is over, walking out of the box tree to the nearest
    /// node that has one.
    ///
    /// Text inside a button belongs to an anonymous box, and the button is two
    /// boxes above it — so a press on the word "Send" has to find the button the
    /// same way a click on a link finds the link.
    fn node_at(&self, x: f64, y: f64) -> Option<NodeId> {
        let mut current = self.box_at(x, y);
        while let Some(id) = current {
            let node = self.boxes.get(id)?;
            if let Some(node) = node.node {
                return Some(node);
            }
            current = node.parent;
        }
        None
    }

    /// The element a pointer event at this point is aimed at: the node the
    /// topmost box was made for, or the element that contains that text.
    pub fn element_at(&self, x: f64, y: f64) -> Option<NodeId> {
        let mut current = self.node_at(x, y);
        while let Some(node) = current {
            let data = self.document.get(node)?;
            if data.element().is_some() {
                return Some(node);
            }
            current = data.parent;
        }
        None
    }

    /// Whether a checkable control is checked, for tests that press one.
    #[cfg(test)]
    pub(crate) fn is_checked(&self, node: NodeId) -> bool {
        self.document.form().checkedness(&self.document, node)
    }

    /// The document's `<body>`, or its root element without one: where keys
    /// go when nothing is focused.
    pub fn body_element(&self) -> Option<NodeId> {
        let root = self.document.first_element_child(self.document.root())?;
        let mut child = self.document.first_element_child(root);
        while let Some(node) = child {
            if self
                .document
                .get(node)
                .and_then(|data| data.element())
                .is_some_and(|element| &*element.name.local == "body")
            {
                return Some(node);
            }
            child = self.document.next_element_sibling(node);
        }
        Some(root)
    }

    /// `node` and the elements it is inside, nearest first.
    pub fn element_ancestors(&self, node: NodeId) -> Vec<NodeId> {
        let mut chain = Vec::new();
        let mut current = Some(node);
        while let Some(id) = current {
            let Some(data) = self.document.get(id) else {
                break;
            };
            if data.element().is_some() {
                chain.push(id);
            }
            current = data.parent;
        }
        chain
    }

    /// The element keyboard events go to: the focused one, if any.
    pub fn focused_element(&self) -> Option<NodeId> {
        self.interaction.focus
    }

    /// The nearest element containing both `a` and `b` (DOM order), which is
    /// where a click whose press and release landed on different elements goes.
    pub fn common_ancestor(&self, a: NodeId, b: NodeId) -> Option<NodeId> {
        let mut chain = Vec::new();
        let mut current = Some(a);
        while let Some(node) = current {
            chain.push(node);
            current = self.document.get(node).and_then(|data| data.parent);
        }
        let mut current = Some(b);
        while let Some(node) = current {
            if chain.contains(&node) {
                return self.document.get(node)?.element().map(|_| node);
            }
            current = self.document.get(node).and_then(|data| data.parent);
        }
        None
    }

    /// HTML's legacy-pre-activation behaviour for a press released on the
    /// checkbox or radio button it began on: the control changes before its
    /// click is dispatched, so the page's listener reads the new state.
    /// Answers the control and what to put back if the click is cancelled.
    pub fn pre_activate_pressed(
        &mut self,
        x: f64,
        y: f64,
    ) -> Option<(NodeId, Vec<(NodeId, bool)>)> {
        let node = self.interaction.active?;
        if self.control_at(x, y) != Some(node) {
            return None;
        }
        self.pre_activate(node)
    }

    /// Change a checkbox or radio button as its click is about to be heard,
    /// answering what to put back if the click is cancelled.
    pub fn pre_activate(&mut self, node: NodeId) -> Option<(NodeId, Vec<(NodeId, bool)>)> {
        use otlyra_dom::form::{Control, InputKind};
        if !otlyra_dom::form::is_mutable(&self.document, node) {
            return None;
        }
        let checkbox =
            Control::of(&self.document, node) == Some(Control::Input(InputKind::Checkbox));
        let members = match Control::of(&self.document, node) {
            Some(Control::Input(InputKind::Checkbox)) => vec![node],
            Some(Control::Input(InputKind::Radio)) => {
                otlyra_dom::form::radio_group(&self.document, node)
            }
            _ => return None,
        };
        let before: Vec<(NodeId, bool)> = members
            .iter()
            .map(|&member| {
                (
                    member,
                    self.document.form().checkedness(&self.document, member),
                )
            })
            .collect();
        for &(member, checked) in &before {
            // A checkbox toggles; a radio button is checked and its group is not.
            let next = member == node && (!checkbox || !checked);
            self.document.form_mut().set_checkedness(member, next);
        }
        self.document.form_mut().note_interaction(node);
        self.invalidate_styles();
        Some((node, before))
    }

    /// Put back what a cancelled click's pre-activation changed.
    pub fn restore_checkedness(&mut self, before: &[(NodeId, bool)]) {
        for &(member, checked) in before {
            self.document.form_mut().set_checkedness(member, checked);
        }
        self.invalidate_styles();
    }

    /// A press whose click the page cancelled: let it go without activating
    /// what it was on.
    pub fn pointer_cancelled(&mut self) -> bool {
        self.field_dragging = false;
        self.sliding = None;
        self.set_interaction(otlyra_css::state::Interaction {
            active: None,
            ..self.interaction
        })
    }

    /// The control a press at this point acts on, if any.
    ///
    /// A `<label>` acts on the control it names, which is what makes the words
    /// beside a checkbox tick it — and it is the label's own activation behaviour
    /// rather than a special case in the hit test.
    fn control_at(&self, x: f64, y: f64) -> Option<NodeId> {
        let mut current = self.node_at(x, y);
        while let Some(node) = current {
            if otlyra_dom::form::Control::of(&self.document, node).is_some() {
                return Some(node);
            }
            if let Some(labelled) = otlyra_dom::form::labeled_control(&self.document, node) {
                return Some(labelled);
            }
            current = self.document.get(node).and_then(|inner| inner.parent);
        }
        None
    }

    /// Whether a press here lands on a control rather than on the page.
    pub fn control_under(&self, x: f64, y: f64) -> bool {
        self.control_at(x, y).is_some()
    }

    /// Whether a press here can put a caret in a text entry control.
    pub(crate) fn text_entry_under(&self, x: f64, y: f64) -> bool {
        use otlyra_dom::form::Control;
        self.control_at(x, y)
            .and_then(|node| Control::of(&self.document, node))
            .is_some_and(Control::is_text_entry)
    }

    /// The pointer moved to this point. Returns whether the page has to be drawn
    /// again.
    pub fn pointer_moved(&mut self, x: f64, y: f64) -> bool {
        // A slider being dragged owns the pointer until it is let go, wherever the
        // pointer wanders.
        if let Some(node) = self.sliding {
            return self.slide_to(node, x);
        }
        // A drag inside a field takes the letters it passes, wherever the pointer
        // wanders — the same rule a drag across the page follows.
        if self.field_dragging
            && let Some(node) = self.focused_field()
            && let Some(box_id) = self.boxes.box_for(node)
            && let Some((_, fragments)) = self.layout.as_ref()
            && let Some(offset) =
                otlyra_layout::selection::offset_in(fragments, box_id, x as f32, y as f32)
        {
            let value_len = self.field_text(node).len();
            self.caret = offset.min(value_len);
            self.restart_caret();
            return true;
        }
        let hover = self.node_at(x, y);
        self.set_interaction(otlyra_css::state::Interaction {
            hover,
            ..self.interaction
        })
    }

    /// The pointer left the page.
    pub fn pointer_left(&mut self) -> bool {
        self.set_interaction(otlyra_css::state::Interaction {
            hover: None,
            active: None,
            ..self.interaction
        })
    }

    /// The pointer went down. Returns whether the page has to be drawn again.
    ///
    /// The focus moves on the press rather than on the release, which is what every
    /// platform does and what makes a click-and-drag inside a field select rather
    /// than move the focus somewhere else halfway through.
    pub fn pointer_pressed(&mut self, x: f64, y: f64) -> bool {
        self.pointer_pressed_times(x, y, 1)
    }

    /// The same, told how many presses in a row this is.
    ///
    /// A second press takes the word under it and a third the whole of what the
    /// field holds, which is what a second and a third press mean everywhere else.
    pub fn pointer_pressed_times(&mut self, x: f64, y: f64, clicks: u32) -> bool {
        self.keyboard = false;
        let target = self.control_at(x, y);

        // A press on an option belongs to the list it is in, and the list belongs
        // to the control it hangs off: pressing "Beta" is pressing the drop-down.
        let mut open = self.interaction.open;
        let mut took = false;
        // A suggestion belongs to the field it was offered to, which is whichever
        // field is showing the list: a `<datalist>` can be named by any number of
        // them.
        let suggested =
            target.and_then(|node| otlyra_dom::form::suggested_control(&self.document, node, open));
        let owning = target
            .and_then(|node| otlyra_dom::form::owning_select(&self.document, node))
            .or(suggested);
        if let Some(node) = target {
            match otlyra_dom::form::Control::of(&self.document, node) {
                Some(otlyra_dom::form::Control::Select)
                    if otlyra_dom::form::is_mutable(&self.document, node) =>
                {
                    // A press on the control itself opens the list, and a second
                    // one puts it away again.
                    open = (open != Some(node)).then_some(node);
                }
                Some(otlyra_dom::form::Control::Option) => {
                    if let Some(select) = otlyra_dom::form::owning_select(&self.document, node)
                        && open == Some(select)
                        && !otlyra_dom::form::is_disabled(&self.document, node)
                    {
                        self.choose_option(select, node);
                        open = None;
                    } else if let Some(field) = suggested {
                        self.take_suggestion(field, node);
                        took = true;
                        open = None;
                    }
                }
                // A press on a slider takes hold of it and puts it where the
                // pointer is, which is what a press anywhere on a track means.
                Some(_) if self.slider(node) => {
                    open = None;
                    self.sliding = Some(node);
                }
                // A press in a field that has suggestions shows them, the same way
                // a press on a drop-down shows its options.
                Some(_)
                    if otlyra_dom::form::takes_suggestions(&self.document, node)
                        && otlyra_dom::form::is_mutable(&self.document, node)
                        && !otlyra_dom::form::suggestions_of(&self.document, node).is_empty() =>
                {
                    open = (open != Some(node)).then_some(node);
                }
                // A press on anything else puts an open list away, which is what
                // pressing away from a menu means everywhere.
                _ => open = None,
            }
        } else {
            open = None;
        }

        let target = owning.or(target);
        let focus = target.filter(|&node| self.is_focusable(node));
        if let Some(node) = focus {
            // Between the two letters the pointer is between, and at the end of
            // what is there when the press landed past it — which is what a click
            // into a field means anywhere else. Only when the field is showing what
            // it holds: a placeholder is not the value, and an offset into one is
            // not an offset into the other.
            let value = self.field_text(node);
            let landed = (!value.is_empty() && !took)
                .then(|| {
                    let box_id = self.boxes.box_for(node)?;
                    let (_, fragments) = self.layout.as_ref()?;
                    otlyra_layout::selection::offset_in(fragments, box_id, x as f32, y as f32)
                })
                .flatten();
            self.caret = landed.unwrap_or(value.len()).min(value.len());
            self.field_anchor = Some(self.caret);
            // A press in a date field takes hold of the part it landed in rather
            // than putting a caret between two digits.
            if self.segments_of(node).is_some() {
                let index = self.segment_at(node, self.caret);
                self.hold_segment(node, index);
                return self.set_interaction(otlyra_css::state::Interaction {
                    active: target,
                    focus,
                    focus_visible: true,
                    open: None,
                    suggestion: None,
                    ..self.interaction
                });
            }
            // A press that took a suggestion landed on the list rather than in the
            // field, so what follows it is not a drag across the field's letters.
            self.field_dragging = !took;
            self.restart_caret();

            match clicks % 3 {
                2 => {
                    let (from, to) = word_around(&value, self.caret);
                    self.field_anchor = Some(from);
                    self.caret = to;
                    self.field_dragging = false;
                }
                0 if clicks > 0 => {
                    self.field_anchor = Some(0);
                    self.caret = value.len();
                    self.field_dragging = false;
                }
                _ => {}
            }
        }
        // A ring after a press only where the reader is going to type: that is the
        // one case the specification says to show it whatever the pointer did.
        let focus_visible = focus.is_some_and(|node| {
            otlyra_dom::form::Control::of(&self.document, node)
                .is_some_and(otlyra_dom::form::Control::is_text_entry)
        });
        let mut changed = self.set_interaction(otlyra_css::state::Interaction {
            active: target,
            focus,
            focus_visible,
            open,
            // Nothing is walked to until the arrows walk to it: a list that has
            // just been opened, or closed, marks no suggestion.
            suggestion: None,
            ..self.interaction
        });
        // After the interaction rather than before it: where the thumb goes is
        // measured against the box laid out for the control, and a press that also
        // moved the focus has not changed that box.
        if let Some(node) = self.sliding {
            changed |= self.slide_to(node, x);
        }
        changed
    }

    /// The pointer came up. Runs the activation behaviour if it came up over what
    /// it went down on.
    pub fn pointer_released(&mut self, x: f64, y: f64) -> bool {
        self.field_dragging = false;
        self.sliding = None;
        let pressed = self.interaction.active;
        let over = self.control_at(x, y);
        let mut changed = self.set_interaction(otlyra_css::state::Interaction {
            active: None,
            ..self.interaction
        });
        if let Some(node) = pressed
            && over == pressed
        {
            changed |= self.activate(node);
        }
        changed
    }

    /// The `href` of the link at `point`, if there is one.
    ///
    /// Walks up the box tree, because the text inside `<a><b>text</b></a>` belongs
    /// to the `<b>` and the link is two boxes above it.
    pub fn link_at(&self, x: f64, y: f64) -> Option<String> {
        let mut current = self.box_at(x, y);
        while let Some(id) = current {
            let node = self.boxes.get(id)?;
            if let Some(href) = node.node.and_then(|node| self.document.link_href(node)) {
                return Some(href.to_owned());
            }
            current = node.parent;
        }
        None
    }

    /// Where a box was drawn on the last frame, if it was.
    pub fn rect_of(&self, id: BoxId) -> Option<otlyra_layout::Rect> {
        self.targets_on_screen()
            .find(|(_, target)| *target == id)
            .map(|(rect, _)| {
                otlyra_layout::Rect::new(
                    rect.x0 as f32,
                    rect.y0 as f32,
                    rect.width() as f32,
                    rect.height() as f32,
                )
            })
    }

    /// The interior a frame paints into, in the coordinates used for hit testing.
    pub(crate) fn frame_content_rect(&self, node: NodeId) -> Option<otlyra_layout::Rect> {
        let id = self.boxes.box_for(node)?;
        let on_screen = self.rect_of(id)?;
        let fragment = self
            .layout
            .as_ref()?
            .1
            .iter()
            .find(|fragment| fragment.box_id == Some(id))?;
        let (left, top) = match fragment.used {
            Some(used) => (
                used.border.left + used.padding.left,
                used.border.top + used.padding.top,
            ),
            None => {
                let style = &fragment.style;
                (
                    style.border.left.width + style.padding.left.resolve(0.0),
                    style.border.top.width + style.padding.top.resolve(0.0),
                )
            }
        };
        let (width, height) = self.content_size_of(node)?;
        Some(otlyra_layout::Rect::new(
            on_screen.x + left,
            on_screen.y + top,
            width,
            height,
        ))
    }

    /// The `href` of a box, if it is a link with one.
    pub fn href_of(&self, id: BoxId) -> Option<String> {
        let node = self.boxes.get(id)?;
        self.document.link_href(node.node?).map(str::to_owned)
    }
}
