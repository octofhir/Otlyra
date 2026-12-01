//! `about:otlyra` — what this program is, drawn rather than fetched.
//!
//! The one page a browser must be able to show when everything else is broken:
//! no network, no parser, no cascade. Built from [`crate::widget`] for that
//! reason as much as for the look — a page that needed the engine to work could
//! not be shown to report that the engine does not.

use otlyra_gfx::DisplayList;
use otlyra_platform::{Key, Modifiers};
use otlyra_text::TextEngine;

use crate::widget::controls;
use crate::widget::theme::Theme;
use crate::widget::{
    Align, Background, Child, Cx, Described, Event, Flex, Focus, FocusId, Gap, Insets, Label,
    Overflow, Padding, Paragraph, Rect, Scroll, Size, Stack, fill_rounded,
};

/// What this build is called.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");

/// What the about page reports.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Action {
    /// Nothing.
    None,
    /// Go to the settings.
    OpenSettings,
    /// Copy the example command, without running it.
    CopyCommand(&'static str),
}

/// Everything this page's appearance is a function of: where it was put, where
/// the pointer is — the one button on it lights up under it — and what holds the
/// keyboard, which is what draws the ring.
type Appearance = (Rect, (f64, f64), Option<FocusId>, f64);

/// The about page.
pub struct AboutSurface {
    /// Every colour and measurement it is drawn from.
    pub theme: Theme,
    pointer: (f64, f64),
    focused: Option<FocusId>,
    focus: Focus,
    automation: bool,
    scroll: f64,
    overflow: Overflow,
    /// What the last built list was built from, and the list itself.
    ///
    /// This page is a fixed set of facts about the build, so it is built once
    /// and reused until the window changes shape or the pointer moves over the
    /// one button on it.
    cache: Option<(Appearance, DisplayList)>,
    builds: u64,
    root: Option<Child<Action>>,
}

impl Default for AboutSurface {
    fn default() -> Self {
        Self::new()
    }
}

impl AboutSurface {
    /// A page in the default theme.
    pub fn new() -> Self {
        Self {
            theme: Theme::light(),
            pointer: (-1.0, -1.0),
            focused: None,
            focus: Focus::default(),
            automation: false,
            scroll: 0.0,
            overflow: Overflow::default(),
            cache: None,
            builds: 0,
            root: None,
        }
    }

    /// What the last frame drew, for something that cannot see it.
    pub fn describe(&self) -> Vec<Described> {
        let mut out = Vec::new();
        if let Some(root) = self.root.as_ref() {
            root.describe(&mut out);
        }
        out
    }

    /// Which control holds the keyboard.
    pub fn focused(&self) -> Option<FocusId> {
        self.focused
    }

    /// Relinquish the keyboard when another surface becomes active.
    pub fn blur(&mut self) {
        self.focused = None;
    }

    /// These two local pages share the event loop, not their last widget tree.
    pub(crate) fn show_automation(&mut self, automation: bool) {
        if self.automation != automation {
            self.automation = automation;
            self.scroll = 0.0;
            self.focused = None;
            self.cache = None;
            self.root = None;
        }
    }

    pub(crate) fn scroll_by(&mut self, delta: f64) {
        self.scroll = (self.scroll + delta).clamp(0.0, self.overflow.get());
    }

    /// Draw from `theme` from the next frame on. The cache does not key on the
    /// theme, so the stored list goes with the old palette.
    pub fn set_theme(&mut self, theme: Theme) {
        if self.theme != theme {
            self.theme = theme;
            self.cache = None;
        }
    }

    /// Activate the control a reader named, through the path a press takes.
    pub fn activate_described(&mut self, index: usize, text: &mut TextEngine) -> Action {
        self.accessibility_action(index, otlyra_platform::AccessibilityAction::Activate, text)
            .unwrap_or(Action::None)
    }

    /// Focus without following a button; activate only on Click.
    pub(crate) fn accessibility_action(
        &mut self,
        index: usize,
        action: otlyra_platform::AccessibilityAction,
        text: &mut TextEngine,
    ) -> Option<Action> {
        let (focus, event) = crate::widget::accessibility_input(&self.describe(), index, action)?;
        self.focused = Some(focus);
        Some(event.map_or(Action::None, |event| self.offer(&event, text)))
    }

    /// Note where the pointer is.
    pub fn pointer_moved(&mut self, x: f64, y: f64) {
        self.pointer = (x, y);
    }

    /// Press at the last reported position.
    pub fn pointer_pressed(&mut self, text: &mut TextEngine) -> Action {
        self.offer(&Event::PointerPressed, text)
    }

    /// Handle a key: traversal, and activating what it lands on.
    ///
    /// `None` means the key was never this page's, and it goes on to the
    /// toolbar behind it.
    pub fn key_pressed(
        &mut self,
        key: Key,
        modifiers: Modifiers,
        text: &mut TextEngine,
    ) -> Option<Action> {
        if modifiers.is_accelerator() {
            return None;
        }
        match key {
            Key::Tab => {
                self.focused = if modifiers.shift {
                    self.focus.previous(self.focused)
                } else {
                    self.focus.next(self.focused)
                };
                Some(Action::None)
            }
            Key::Escape if self.focused.is_some() => {
                self.focused = None;
                Some(Action::None)
            }
            Key::Enter | Key::Character(' ') if self.focused.is_some() => {
                Some(self.offer(&Event::Activate, text))
            }
            Key::PageDown | Key::PageUp if self.automation => {
                self.scroll_by(if key == Key::PageDown { 176.0 } else { -176.0 });
                Some(Action::None)
            }
            _ => None,
        }
    }

    /// What a press at `x`, `y` would report, without reporting it.
    ///
    /// The same probe every surface answers: the page knows where it drew its
    /// one button, and this is how anything else asks.
    pub fn action_at(&mut self, x: f64, y: f64, text: &mut TextEngine) -> Action {
        let pointer = self.pointer;
        self.pointer = (x, y);
        let action = self.offer(&Event::PointerPressed, text);
        self.pointer = pointer;
        action
    }

    /// What the pointer should look like at `x`, `y`.
    pub fn cursor_at(&mut self, x: f64, y: f64, text: &mut TextEngine) -> otlyra_platform::Cursor {
        match self.action_at(x, y, text) {
            Action::None => otlyra_platform::Cursor::Default,
            _ => otlyra_platform::Cursor::Pointer,
        }
    }

    /// Offer an event to the last frame's tree. The page holds no state of its
    /// own, so this reports without changing anything.
    fn offer(&mut self, event: &Event, text: &mut TextEngine) -> Action {
        let Some(root) = self.root.as_mut() else {
            return Action::None;
        };
        let mut cx = Cx::new(text);
        cx.pointer = self.pointer;
        cx.focus = self.focused;
        cx.theme = self.theme.clone();
        root.event(event, &mut cx).unwrap_or(Action::None)
    }

    /// Paint the page into `rect`, in window coordinates.
    pub fn build_display_list(&mut self, rect: Rect, text: &mut TextEngine, out: &mut DisplayList) {
        let appearance = (rect, self.pointer, self.focused, self.scroll);
        if let Some((built, list)) = &self.cache
            && *built == appearance
            && self.root.is_some()
        {
            out.append(list);
            return;
        }

        self.builds += 1;
        let mut built = DisplayList::new();
        let list = &mut built;
        let theme = self.theme.clone();
        fill_rounded(list, rect, theme.surface_sunken, 0.0);

        let mut cx = Cx::new(text);
        cx.pointer = self.pointer;
        cx.focus = self.focused;
        cx.theme = theme.clone();

        self.focus.begin();
        let mut root = if self.automation {
            self.build_automation(&theme, &self.focus)
        } else {
            self.build(&theme, &self.focus)
        };
        root.measure(Size::new(rect.width, rect.height), &mut cx);
        root.place(rect, &mut cx);
        root.draw(&mut cx, list);
        self.root = Some(root);
        self.cache = Some((appearance, built));
        let (_, built) = self.cache.as_ref().expect("just stored");
        out.append(built);
    }

    /// How many display lists this surface has built rather than reused.
    pub fn builds(&self) -> u64 {
        self.builds
    }

    fn build_automation(&self, theme: &Theme, focus: &Focus) -> Child<Action> {
        let prose = |content: &'static str| -> Child<Action> {
            Box::new(Paragraph::new(content, theme.font_size, theme.ink_dim).described())
        };
        let heading = |content: &'static str| -> Child<Action> {
            Box::new(Paragraph::new(content, theme.font_size + 3.0, theme.ink).described())
        };
        let protocol = |name, description, command, copy| {
            controls::card_plain(
                theme,
                vec![
                    heading(name),
                    prose(description),
                    Box::new(Background::new(
                        theme.surface_sunken,
                        theme.radius,
                        Box::new(Padding::new(
                            Insets::all(theme.inset),
                            Box::new(
                                Paragraph::new(command, theme.font_size, theme.ink).described(),
                            ),
                        )),
                    )),
                    Box::new(Align::left(controls::button(
                        theme,
                        focus,
                        Action::CopyCommand(command),
                        copy,
                        controls::Emphasis::Normal,
                        true,
                    ))),
                ],
            )
        };
        let column = Box::new(Stack::column(
            theme.inset * 2.0,
            vec![
                Box::new(
                    Paragraph::new("LOCAL AUTOMATION", theme.font_size_small, theme.accent)
                        .described(),
                ),
                Box::new(
                    Paragraph::new(
                        "A browser your agent can read",
                        theme.font_size + 17.0,
                        theme.ink,
                    )
                    .described(),
                ),
                prose(
                    "Read a page as Markdown, find controls by name, work across tabs, and verify the result with a screenshot.",
                ),
                protocol(
                    "MCP for agents",
                    "Run Otlyra as a local MCP server. Add --window to inspect the toolbar and browser interface offscreen.",
                    "otlyra --mcp",
                    "Copy MCP command",
                ),
                protocol(
                    "WebDriver BiDi",
                    "Use the printed loopback address in your driver. Port 0 picks a free port; browser.close stops the process.",
                    "otlyra --bidi 0",
                    "Copy BiDi command",
                ),
                controls::card_plain(
                    theme,
                    vec![
                        heading("Separate from your regular profile"),
                        prose(
                            "Automation starts in memory. It does not open your usual cookies, bookmarks, preferences, or caches. Otlyra does not send telemetry; pages can still make network requests.",
                        ),
                    ],
                ),
            ],
        ));
        let centered = Box::new(Stack::row(
            0.0,
            vec![
                Box::new(Flex::new(1.0, Box::new(Gap::new(0.0, 0.0)))),
                Box::new(crate::widget::Fixed::width(620.0, column)),
                Box::new(Flex::new(1.0, Box::new(Gap::new(0.0, 0.0)))),
            ],
        ));
        Box::new(Scroll::new(
            self.scroll,
            self.overflow.clone(),
            Box::new(Padding::new(Insets::all(theme.inset * 3.0), centered)),
        ))
    }

    fn build(&self, theme: &Theme, focus: &Focus) -> Child<Action> {
        let facts: Vec<(&str, String)> = vec![
            ("Version", VERSION.to_owned()),
            ("Engine", "Otlyra, in-house".to_owned()),
            ("Layout", "block and inline, floats, flex".to_owned()),
            ("Style", "Stylo cascade".to_owned()),
            ("Text", "parley shaping, Skia rasterization".to_owned()),
            ("Rasterizer", "Skia, behind a seven-method seam".to_owned()),
        ];

        let rows: Vec<Child<Action>> = facts
            .into_iter()
            .map(|(name, value)| {
                Box::new(Stack::row(
                    theme.gap * 2.0,
                    vec![
                        Box::new(crate::widget::Fixed::width(
                            120.0,
                            Box::new(Align::left(Box::new(Label::new(
                                name,
                                theme.font_size,
                                theme.ink_dim,
                            )))),
                        )),
                        Box::new(Flex::new(
                            1.0,
                            Box::new(Align::left(Box::new(Label::new(
                                value,
                                theme.font_size,
                                theme.ink,
                            )))),
                        )),
                    ],
                )) as Child<Action>
            })
            .collect();

        let heading: Child<Action> =
            Box::new(Label::new("Otlyra", theme.font_size + 9.0, theme.ink));
        let blurb: Child<Action> = Box::new(Paragraph::new(
            "A browser engine written from the parser up: its own DOM, its own \
             box tree, its own display list. This page is drawn by the same \
             widget layer as the toolbar, so it can still be shown when the \
             engine underneath it cannot lay out a document.",
            theme.font_size,
            theme.ink_dim,
        ));

        let column: Child<Action> = Box::new(Stack::column(
            theme.inset * 1.5,
            vec![
                heading,
                blurb,
                controls::card(theme, "This build", rows),
                Box::new(Stack::row(
                    theme.gap,
                    vec![
                        controls::button(
                            theme,
                            focus,
                            Action::OpenSettings,
                            "Settings",
                            controls::Emphasis::Normal,
                            true,
                        ),
                        Box::new(Flex::new(1.0, Box::new(Gap::new(0.0, 0.0)))),
                    ],
                )),
            ],
        ));

        // Centred and no wider than a paragraph can be read across, the same
        // rule the settings follow — one measure of a comfortable line, not two.
        Box::new(Stack::column(
            0.0,
            vec![
                Box::new(Padding::new(
                    Insets::all(theme.inset * 3.0),
                    Box::new(Stack::row(
                        0.0,
                        vec![
                            Box::new(Flex::new(1.0, Box::new(Gap::new(0.0, 0.0)))),
                            Box::new(crate::widget::Fixed::width(560.0, column)),
                            Box::new(Flex::new(1.0, Box::new(Gap::new(0.0, 0.0)))),
                        ],
                    )),
                )),
                Box::new(Flex::new(1.0, Box::new(Gap::new(0.0, 0.0)))),
            ],
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_page_of_fixed_facts_is_built_once() {
        let mut about = AboutSurface::new();
        let mut text = TextEngine::new();
        let mut list = DisplayList::new();
        let rect = Rect::new(0.0, 0.0, 900.0, 700.0);

        about.build_display_list(rect, &mut text, &mut list);
        about.build_display_list(rect, &mut text, &mut list);
        assert_eq!(about.builds(), 1);

        // A different window is a different layout; the pointer moving is the
        // hover on the one button.
        about.build_display_list(Rect::new(0.0, 0.0, 600.0, 700.0), &mut text, &mut list);
        assert_eq!(about.builds(), 2);
    }

    #[test]
    fn the_settings_button_is_reachable_where_it_is_drawn() {
        let mut about = AboutSurface::new();
        let mut text = TextEngine::new();
        let mut list = DisplayList::new();
        about.build_display_list(Rect::new(0.0, 0.0, 900.0, 700.0), &mut text, &mut list);

        let mut found = None;
        for y in (0..700).step_by(4) {
            for x in (0..900).step_by(20) {
                about.pointer_moved(f64::from(x), f64::from(y));
                if about.pointer_pressed(&mut text) == Action::OpenSettings {
                    found = Some((x, y));
                    break;
                }
            }
        }
        assert!(found.is_some(), "the settings button was not on the page");
    }

    #[test]
    fn the_page_says_which_build_it_is() {
        assert!(!VERSION.is_empty());
    }
}
