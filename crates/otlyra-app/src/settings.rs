//! The browser's settings, as a surface the browser draws itself.
//!
//! Not a page. A settings page written in HTML would be laid out by the same
//! engine that lays out untrusted documents, would look like whatever its
//! stylesheet said rather than like the browser around it, and would need a
//! privileged path from a document back into the browser's own state to change
//! anything. Drawn with [`crate::widget`] instead, it is a second surface beside
//! the toolbar: the same controls, the same theme, and preferences that are
//! plain fields on a struct.
//!
//! The shape is the same one the toolbar uses. [`Settings`] is the state;
//! [`Action`] is what the surface reports; [`Settings::apply`] is the only thing
//! that changes state, so every possible change is one match arm long. The tree
//! is built from the settings and retained so the next press lands on what was
//! drawn.

use std::rc::Rc;
use std::sync::Arc;

use otlyra_gfx::DisplayList;
use otlyra_platform::{Key, Modifiers};
use otlyra_text::TextEngine;

use crate::clipboard::Clipboard;
use crate::widget::controls::{self, Emphasis};
use crate::widget::theme::Theme;
use crate::widget::{
    Align, Child, Cx, Described, Event, Flex, Focus, FocusId, FocusKind, Gap, Insets, Label,
    Overflow, Padding, Rect, Scroll, Size, Stack, fill_rounded,
};

/// What happens when the browser starts.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum OnStart {
    /// A blank tab.
    Blank,
    /// The home address.
    Home,
    /// Whatever was open when it last closed.
    Restore,
}

impl OnStart {
    /// The three of them, in the order they are offered.
    pub const ALL: [Self; 3] = [Self::Blank, Self::Home, Self::Restore];

    /// What this is called on the surface.
    pub fn label(self) -> &'static str {
        match self {
            Self::Blank => "New tab",
            Self::Home => "Home page",
            Self::Restore => "Last session",
        }
    }
}

/// Which palette the interface is drawn from.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum Appearance {
    /// The light palette, whatever the system says.
    Light,
    /// The dark one, likewise.
    Dark,
    /// Whichever the system currently says, and follow it when it changes.
    System,
}

impl Appearance {
    /// The three of them, in the order they are offered.
    pub const ALL: [Self; 3] = [Self::Light, Self::Dark, Self::System];

    /// What this is called on the surface.
    pub fn label(self) -> &'static str {
        match self {
            Self::Light => "Light",
            Self::Dark => "Dark",
            Self::System => "System",
        }
    }
}

/// Everything the browser lets someone change about it.
///
/// Plain fields, no indirection: a preference that needed a setter would need a
/// reason, and none of these has one yet. Persisting them is a later milestone —
/// what matters now is that the surface has real state to be a view of rather
/// than a mock-up that cannot be wrong.
#[derive(Clone, Debug, PartialEq)]
pub struct Settings {
    /// Where a new window starts.
    pub on_start: OnStart,
    /// The address the home button goes to.
    pub home: crate::ui::TextField,
    /// Load the pictures a page asks for.
    pub load_images: bool,
    /// Run the scripts a page carries.
    pub run_scripts: bool,
    /// Ask sites not to follow the reader between them.
    pub do_not_track: bool,
    /// Refuse the cookies a page asks for on another site's behalf.
    ///
    /// Off by default, which is what every browser still ships: turning it on
    /// breaks the sign-ins that are genuinely done through a third site, and a
    /// browser that had never been configured breaking those would look broken
    /// rather than careful. Arriving at another site by following a link is not
    /// a third party — that is the reader going there.
    pub block_third_party_cookies: bool,
    /// Restore the tabs that were open, when `on_start` says to.
    pub restore_tabs: bool,
    /// Which palette the interface is drawn from.
    pub appearance: Appearance,
    /// The size text is drawn at, as a percentage of the default.
    pub text_scale: f64,
    /// Ask where to put each download instead of saving it straight away.
    ///
    /// On by default, which is the conservative half of the choice: a browser
    /// that has never been configured should not be writing files into a folder
    /// nobody named.
    pub download_ask: bool,
    /// Where downloads go when they are not asked about.
    ///
    /// Empty means the platform's own Downloads folder, resolved at the moment a
    /// file is saved rather than written in here — a path baked into the
    /// preferences file would be wrong the moment the account is renamed, and
    /// would say "you chose this" about something nobody chose.
    pub download_directory: String,
    /// Which control has the keyboard.
    ///
    /// The whole of what focus is on this surface: whether the home field shows
    /// a caret is *this* value landing on the field's id, not a second flag
    /// beside it that something has to remember to keep in step.
    pub focus: Option<FocusId>,
    /// How far the surface is scrolled.
    pub scroll: f64,
    /// How much larger than its own pixels each site's pages are drawn, by
    /// origin, for the sites a reader has said something about.
    ///
    /// By origin because that is what a zoom belongs to: a reader who needs
    /// 125% on one site needs it every time they go back to it and needs the
    /// next site left alone. Absent means the page's own size, which is why
    /// this is a map rather than a number per site — a browser should not carry
    /// an entry for every place anyone has ever been.
    pub zoom: std::collections::BTreeMap<String, f32>,
    overflow: Overflow,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            on_start: OnStart::Blank,
            home: crate::ui::TextField::new("https://example.com/"),
            load_images: true,
            run_scripts: true,
            do_not_track: false,
            block_third_party_cookies: false,
            restore_tabs: true,
            appearance: Appearance::System,
            text_scale: 100.0,
            download_ask: true,
            download_directory: String::new(),
            focus: None,
            scroll: 0.0,
            zoom: std::collections::BTreeMap::new(),
            overflow: Overflow::default(),
        }
    }
}

/// What the settings surface reports.
#[derive(Clone, Debug, PartialEq)]
pub enum Action {
    /// Nothing.
    None,
    /// Start with this.
    SetOnStart(OnStart),
    /// Give this control the keyboard.
    ///
    /// The id is claimed while the frame is built, so it names the control that
    /// was actually drawn there rather than a number chosen in advance.
    Focus(FocusId),
    /// The pointer landed in the home field, at this offset in its text.
    HomeHit(controls::FieldHit),
    /// Load pictures, or stop.
    ToggleImages,
    /// Run scripts, or stop.
    ToggleScripts,
    /// Ask not to be followed, or stop asking.
    ToggleDoNotTrack,
    /// Refuse another site's cookies, or stop refusing them.
    ToggleThirdPartyCookies,
    /// Restore tabs, or stop.
    ToggleRestoreTabs,
    /// Draw the interface from this palette.
    SetAppearance(Appearance),
    /// Draw text at this percentage of the default.
    SetTextScale(f64),
    /// Ask where each download goes, or stop asking.
    ToggleDownloadAsk,
    /// Show the platform's folder chooser for the download directory.
    ///
    /// A request rather than a change: only the browser can put a dialogue on the
    /// screen, so the surface says what was pressed and the answer comes back as
    /// [`Action::SetDownloadDirectory`].
    ChooseDownloadDirectory,
    /// Put downloads here from now on. Empty means the platform's own folder.
    SetDownloadDirectory(String),
    /// Put everything back the way it came.
    Reset,
    /// Leave the surface.
    Close,
}

/// The height of the surface's own header, above the scrolling content.
const HEADER_HEIGHT: f64 = 52.0;
/// The widest the content is allowed to be, however wide the window is.
///
/// A settings row stretched across a 2000px window is a title at one end and a
/// switch at the other with nothing joining them.
const CONTENT_WIDTH: f64 = 680.0;

impl Settings {
    /// Apply what the surface reported. The only thing that changes state.
    pub fn apply(&mut self, action: Action) {
        match action {
            Action::None | Action::Close => {}
            Action::SetOnStart(choice) => self.on_start = choice,
            Action::Focus(id) => self.focus = Some(id),
            // The hit needs the field's focus id too, and only the surface has
            // it; `SettingsSurface::deliver` handles the whole of it there.
            Action::HomeHit(_) => {}
            Action::ToggleImages => self.load_images = !self.load_images,
            Action::ToggleScripts => self.run_scripts = !self.run_scripts,
            Action::ToggleDoNotTrack => self.do_not_track = !self.do_not_track,
            Action::ToggleThirdPartyCookies => {
                self.block_third_party_cookies = !self.block_third_party_cookies;
            }
            Action::ToggleRestoreTabs => self.restore_tabs = !self.restore_tabs,
            Action::SetAppearance(choice) => self.appearance = choice,
            // Rounded to fives: a text size of 103% is a number nobody asked for
            // and cannot aim at a second time.
            Action::SetTextScale(scale) => {
                self.text_scale = (scale / 5.0).round() * 5.0;
            }
            Action::ToggleDownloadAsk => self.download_ask = !self.download_ask,
            // The dialogue is the browser's to open; nothing here changes until it
            // comes back with `SetDownloadDirectory`.
            Action::ChooseDownloadDirectory => {}
            Action::SetDownloadDirectory(directory) => self.download_directory = directory,
            Action::Reset => {
                let scroll = self.scroll;
                let focus = self.focus;
                *self = Self::default();
                self.scroll = scroll;
                // Resetting the preferences is not a reason to take the keyboard
                // away from whoever pressed the button that did it.
                self.focus = focus;
            }
        }
    }

    /// Whether two sets of preferences agree about everything that is saved.
    ///
    /// Which is everything except where the caret is, how far the page is
    /// scrolled and what holds the keyboard: those are how the surface is being
    /// looked at rather than what the reader has chosen, and writing them to
    /// disk would make a file that changed every time somebody scrolled.
    pub fn persisted_eq(&self, other: &Self) -> bool {
        self.on_start == other.on_start
            && self.home.text() == other.home.text()
            && self.load_images == other.load_images
            && self.run_scripts == other.run_scripts
            && self.do_not_track == other.do_not_track
            && self.restore_tabs == other.restore_tabs
            && self.appearance == other.appearance
            && (self.text_scale - other.text_scale).abs() < f64::EPSILON
            && self.download_ask == other.download_ask
            && self.download_directory == other.download_directory
    }

    /// Where a download goes when it is not asked about.
    ///
    /// The preference if it names one, the platform's folder otherwise. `None`
    /// means neither answered, which is a browser that cannot save automatically
    /// and has to ask — see [`Settings::asks_where_to_save`].
    pub fn download_directory(&self) -> Option<std::path::PathBuf> {
        let named = self.download_directory.trim();
        if !named.is_empty() {
            return Some(std::path::PathBuf::from(named));
        }
        crate::downloads::default_directory()
    }

    /// Whether a completed download must be asked about rather than saved.
    ///
    /// The preference, *or* the absence of anywhere to put one: a platform that
    /// will not say where a home directory is leaves asking as the only honest
    /// behaviour, and silently doing nothing as the dishonest one.
    pub fn asks_where_to_save(&self) -> bool {
        self.download_ask || self.download_directory().is_none()
    }

    /// Scroll by `delta` logical pixels, stopping at the ends.
    ///
    /// Clamped against what the last frame reported it could travel, which is
    /// the only place that number exists: how far a surface can scroll depends
    /// on how tall its content turned out.
    pub fn scroll_by(&mut self, delta: f64) {
        self.scroll = (self.scroll + delta).clamp(0.0, self.overflow.get());
    }

    /// Build this frame's tree, claiming a focus id per control as it goes.
    ///
    /// Built in the order it is drawn, top down, so the order Tab travels in is
    /// the order the eye travels in without either being written down twice.
    /// The header first, then the cards, then the way out.
    pub fn build(&self, theme: &Theme, width: f64, focus: &Focus) -> Child<Action> {
        let header = self.header(theme, focus);
        let rows = vec![
            self.startup_card(theme, focus),
            self.content_card(theme, focus),
            self.downloads_card(theme, focus),
            self.appearance_card(theme, focus),
            self.privacy_card(theme, focus),
            self.reset_row(theme, focus),
            Box::new(Gap::new(0.0, theme.inset * 2.0)) as Child<Action>,
        ];

        let column: Child<Action> = Box::new(Padding::new(
            Insets::symmetric(theme.inset * 2.0, theme.inset * 2.0),
            Box::new(Stack::column(theme.inset * 1.5, rows)),
        ));

        // Centred, and no wider than a row can be read across.
        let centred: Child<Action> = Box::new(Stack::row(
            0.0,
            vec![
                Box::new(Flex::new(1.0, Box::new(Gap::new(0.0, 0.0)))),
                Box::new(crate::widget::Fixed::width(
                    CONTENT_WIDTH.min(width),
                    column,
                )),
                Box::new(Flex::new(1.0, Box::new(Gap::new(0.0, 0.0)))),
            ],
        ));

        Box::new(Stack::column(
            0.0,
            vec![
                header,
                Box::new(Scroll::new(self.scroll, Rc::clone(&self.overflow), centred)),
            ],
        ))
    }

    /// The bar across the top: what this surface is, and the way out of it.
    fn header(&self, theme: &Theme, focus: &Focus) -> Child<Action> {
        let title: Child<Action> = Box::new(Align::left(Box::new(Label::new(
            "Settings",
            theme.font_size + 3.0,
            theme.ink,
        ))));
        Box::new(crate::widget::Fixed::height(
            HEADER_HEIGHT,
            Box::new(crate::widget::Background::new(
                theme.surface,
                0.0,
                Box::new(Padding::new(
                    Insets::symmetric(theme.inset * 2.0, theme.gap),
                    Box::new(Stack::row(
                        theme.gap,
                        vec![
                            Box::new(Flex::new(1.0, title)),
                            Box::new(Align::centre(controls::button(
                                theme,
                                focus,
                                Action::Close,
                                "Done",
                                Emphasis::Primary,
                                true,
                            ))),
                        ],
                    )),
                )),
            )),
        ))
    }

    fn startup_card(&self, theme: &Theme, focus: &Focus) -> Child<Action> {
        let choices_group = focus.group();
        let choices: Vec<Child<Action>> = OnStart::ALL
            .iter()
            .map(|choice| {
                controls::radio(
                    theme,
                    focus,
                    choices_group,
                    Action::SetOnStart(*choice),
                    self.on_start == *choice,
                    choice.label(),
                )
            })
            .collect();

        // The field's id is claimed here, where it is built, and answered here
        // too: whether it shows a caret is whether the surface's focus is on it.
        // Nothing has to be told about it afterwards.
        let home_id = focus.claim_text(true);
        let focused = self.focus == Some(home_id);
        let home_field = controls::TextInput::new(
            controls::FieldView {
                text: self.home.text().to_owned(),
                caret: focused.then(|| self.home.caret()),
                selection: focused.then(|| self.home.selection()).flatten(),
                placeholder: "https://".to_owned(),
            },
            Action::HomeHit,
        )
        .focus(home_id)
        .into_widget(theme);

        controls::card(
            theme,
            "On start",
            vec![
                Box::new(Stack::column(theme.gap, choices)),
                controls::divider(theme),
                controls::setting_row(
                    theme,
                    "Home page",
                    Some("Where the home button and a new window go."),
                    Box::new(crate::widget::Fixed::width(280.0, home_field)),
                ),
                controls::setting_row(
                    theme,
                    "Reopen tabs",
                    Some("Bring back what was open when the browser last closed."),
                    controls::toggle(theme, focus, Action::ToggleRestoreTabs, self.restore_tabs),
                ),
            ],
        )
    }

    fn content_card(&self, theme: &Theme, focus: &Focus) -> Child<Action> {
        let images = controls::toggle(theme, focus, Action::ToggleImages, self.load_images);
        let scripts =
            controls::toggle_enabled(theme, focus, Action::ToggleScripts, self.run_scripts, false);
        // Five at a time, so the keyboard lands on the same values the pointer
        // does — `apply` rounds to fives, and a step that did not would leave
        // the arrow keys moving the slider without moving the number.
        let scale = Box::new(
            controls::Slider::new(self.text_scale, (50.0, 200.0), Action::SetTextScale)
                .step(5.0)
                .focus(focus.claim(true)),
        );

        controls::card(
            theme,
            "Content",
            vec![
                controls::setting_row(
                    theme,
                    "Load images",
                    Some("Fetch the pictures a page asks for."),
                    images,
                ),
                controls::setting_row(
                    theme,
                    "Run scripts",
                    // A switch that changed nothing would be a switch that lied.
                    // What a browser cannot do *yet* is worth saying, and saying
                    // it here is cheaper than a reader working it out from a
                    // page that never runs.
                    Some("There is no script engine yet, so this changes nothing."),
                    scripts,
                ),
                controls::divider(theme),
                controls::setting_row(
                    theme,
                    format!("Text size — {}%", self.text_scale as i64),
                    // What it actually does, including the part that surprises
                    // people: it is a *default*, so a page that names its own
                    // size still wins, exactly as it would over any other.
                    Some("The default size on pages that do not name one."),
                    scale,
                ),
            ],
        )
    }

    fn downloads_card(&self, theme: &Theme, focus: &Focus) -> Child<Action> {
        // What a file would actually be saved as, not what the field holds: an
        // empty preference means the platform's folder, and a reader deciding
        // whether to turn asking off needs to see where the files would land.
        let (where_to, note) = match self.download_directory() {
            Some(directory) => (
                directory.display().to_string(),
                if self.download_directory.trim().is_empty() {
                    "The platform's own Downloads folder."
                } else {
                    "Chosen for this browser."
                },
            ),
            None => (
                "Nowhere yet".to_owned(),
                "This platform did not say where a home directory is, so downloads are asked about.",
            ),
        };

        controls::card(
            theme,
            "Downloads",
            vec![
                controls::setting_row(
                    theme,
                    "Ask where to save",
                    Some("Off saves each file straight into the folder below."),
                    controls::toggle(theme, focus, Action::ToggleDownloadAsk, self.download_ask),
                ),
                controls::divider(theme),
                controls::setting_row(
                    theme,
                    format!("Save files to — {where_to}"),
                    Some(note),
                    controls::button(
                        theme,
                        focus,
                        Action::ChooseDownloadDirectory,
                        "Change…",
                        Emphasis::Normal,
                        true,
                    ),
                ),
            ],
        )
    }

    fn privacy_card(&self, theme: &Theme, focus: &Focus) -> Child<Action> {
        controls::card(
            theme,
            "Privacy",
            vec![
                controls::setting_row(
                    theme,
                    "Do Not Track",
                    Some("Sends a request sites are free to ignore, and most do."),
                    controls::toggle(theme, focus, Action::ToggleDoNotTrack, self.do_not_track),
                ),
                controls::setting_row(
                    theme,
                    "Block cookies from other sites",
                    Some(
                        "A page can no longer set or read a cookie for somewhere else. Following a link somewhere is still going there.",
                    ),
                    controls::toggle(
                        theme,
                        focus,
                        Action::ToggleThirdPartyCookies,
                        self.block_third_party_cookies,
                    ),
                ),
            ],
        )
    }

    fn appearance_card(&self, theme: &Theme, focus: &Focus) -> Child<Action> {
        controls::card(
            theme,
            "Appearance",
            vec![controls::setting_row(
                theme,
                "Theme",
                Some("System follows the platform, and follows it live."),
                controls::segmented(
                    theme,
                    focus,
                    Appearance::ALL
                        .iter()
                        .map(|choice| (choice.label().to_owned(), Action::SetAppearance(*choice)))
                        .collect(),
                    Appearance::ALL
                        .iter()
                        .position(|choice| *choice == self.appearance)
                        .unwrap_or(0),
                ),
            )],
        )
    }

    fn reset_row(&self, theme: &Theme, focus: &Focus) -> Child<Action> {
        let reset = controls::button(
            theme,
            focus,
            Action::Reset,
            "Reset all",
            Emphasis::Danger,
            true,
        );
        Box::new(Stack::row(
            theme.gap,
            vec![
                Box::new(Flex::new(1.0, Box::new(Gap::new(0.0, 0.0)))),
                reset,
            ],
        ))
    }
}

/// Everything the settings' appearance is a function of.
struct Drawn {
    rect: Rect,
    settings: Settings,
    pointer: (f64, f64),
    pointer_down: bool,
    hover: Vec<Rect>,
    list: Arc<DisplayList>,
}

impl Drawn {
    fn hover_changed(&self, pointer: (f64, f64)) -> bool {
        self.hover.iter().any(|rect| {
            rect.contains(self.pointer.0, self.pointer.1) != rect.contains(pointer.0, pointer.1)
        })
    }
}

/// A settings surface that has been drawn, and can therefore be pressed.
///
/// Holds the tree the last frame built, for the same reason the toolbar does:
/// a press must be tested against the rectangles that were drawn, not against
/// rectangles worked out a second time.
pub struct SettingsSurface {
    /// The preferences themselves.
    pub settings: Settings,
    /// Every colour and measurement it is drawn from.
    pub theme: Theme,
    pointer: (f64, f64),
    pointer_down: bool,
    press_origin: Option<(f64, f64)>,
    /// How many clicks the current press is the latest of.
    clicks: u32,
    /// Forked from the painting engine on first draw, so the first input never
    /// re-enumerates system fonts and keeps the same font collection as layout.
    engine: Option<TextEngine>,
    /// The focusable controls the last frame built, in the order it built them.
    ///
    /// Kept beside the tree rather than inside the preferences: it is a fact
    /// about the frame, not about what the reader has chosen, and putting it in
    /// a value the cache compares would make every frame differ from the last.
    focus: Focus,
    /// What the last built list was built from, and the list itself.
    ///
    /// The same rule the toolbar follows: a frame that agrees with the last one
    /// on everything it draws from would draw the same list, so it does not
    /// build one. This page is a scrolling column of cards, and rebuilding it
    /// every frame shapes every label on it again.
    cache: Option<Drawn>,
    builds: u64,
    root: Option<Child<Action>>,
}

impl Default for SettingsSurface {
    fn default() -> Self {
        Self::new()
    }
}

impl SettingsSurface {
    /// A surface over `settings`, which is what a browser hands its saved ones.
    pub fn with(settings: Settings) -> Self {
        Self {
            settings,
            ..Self::new()
        }
    }

    /// A surface over default settings.
    pub fn new() -> Self {
        Self {
            settings: Settings::default(),
            theme: Theme::light(),
            pointer: (-1.0, -1.0),
            pointer_down: false,
            press_origin: None,
            clicks: 1,
            engine: None,
            focus: Focus::default(),
            cache: None,
            builds: 0,
            root: None,
        }
    }

    /// What the last frame drew, for something that cannot see it.
    ///
    /// Empty before the first frame: nothing has been drawn to describe.
    pub fn describe(&self) -> Vec<Described> {
        let mut out = Vec::new();
        if let Some(root) = self.root.as_ref() {
            root.describe(&mut out);
        }
        out
    }

    /// Which control holds the keyboard.
    pub fn focused(&self) -> Option<FocusId> {
        self.settings.focus
    }

    /// Relinquish the keyboard when another surface becomes active.
    pub fn blur(&mut self) {
        self.settings.focus = None;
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
    pub fn activate_described(&mut self, index: usize) -> Action {
        self.accessibility_action(index, otlyra_platform::AccessibilityAction::Activate)
            .unwrap_or(Action::None)
    }

    /// Focus without changing preferences; adjust ranges through keyboard steps.
    pub(crate) fn accessibility_action(
        &mut self,
        index: usize,
        action: otlyra_platform::AccessibilityAction,
    ) -> Option<Action> {
        let (focus, event) = crate::widget::accessibility_input(&self.describe(), index, action)?;
        self.settings.focus = Some(focus);
        Some(event.map_or(Action::None, |event| self.deliver(&event)))
    }

    /// Note where the pointer is.
    pub fn pointer_moved(&mut self, x: f64, y: f64) -> Action {
        self.pointer = (x, y);
        // A move matters while the button is down: that is what dragging a
        // slider is made of.
        if !self.pointer_down {
            return Action::None;
        }
        self.deliver(&Event::PointerMoved)
    }

    /// Whether motion changed a highlight or a drag changed a setting.
    pub(crate) fn pointer_needs_frame(&self) -> bool {
        self.cache.as_ref().is_some_and(|built| {
            built.hover_changed(self.pointer)
                || self.pointer_down && built.settings != self.settings
        })
    }

    /// Press at the last reported position, `clicks` deep into a run of them.
    pub fn pointer_pressed(&mut self, clicks: u32) -> Action {
        self.pointer_down = true;
        self.press_origin = Some(self.pointer);
        self.clicks = clicks;
        let action = self.deliver(&Event::PointerPressed);
        // A press on anything that does not ask for the keyboard takes it away
        // from whatever had it — which is what takes the caret out of the field.
        if !matches!(action, Action::Focus(_) | Action::HomeHit(_)) {
            self.settings.focus = None;
        }
        action
    }

    /// Handle a key: traversal, activation, and the arrows.
    ///
    /// `None` means *not mine* — the same word the widgets use — so a key this
    /// surface has no use for still reaches the toolbar behind it. Traversal is
    /// the surface's own business rather than the layer's, because the surface
    /// is what built the order. What the layer does is compare ids, so a control
    /// activated from here reports through exactly the path a press reports
    /// through and the two cannot drift.
    pub fn key_pressed(
        &mut self,
        key: Key,
        modifiers: Modifiers,
        clipboard: &mut dyn Clipboard,
    ) -> Option<Action> {
        let holder = self.settings.focus;
        let editing = self.focus.kind(holder) == Some(FocusKind::Text);

        // An accelerator is the browser's, wherever it is pressed: reload and
        // new-tab do not stop working because a preference is on screen. The
        // one exception is a focused field, which owns the editing four —
        // ⌘C over the home page address is a copy, not a browser command.
        if modifiers.is_accelerator() {
            if editing && self.settings.home.edit(key, modifiers, clipboard) {
                return Some(Action::None);
            }
            return None;
        }

        if key == Key::Tab {
            self.settings.focus = if modifiers.shift {
                self.focus.previous(holder)
            } else {
                self.focus.next(holder)
            };
            return Some(Action::None);
        }

        // A focused field takes the editing keys before anything else can read
        // them as navigation: Left in a field is a caret, not a control.
        if editing {
            match key {
                Key::Enter | Key::Escape => {
                    self.settings.focus = None;
                    return Some(Action::None);
                }
                _ if self.settings.home.edit(key, modifiers, clipboard) => {
                    return Some(Action::None);
                }
                _ => {}
            }
        }

        Some(match key {
            // Escape leaves the surface only when there is no focus to drop
            // first, so one press never does both.
            Key::Escape => match holder {
                Some(_) => {
                    self.settings.focus = None;
                    Action::None
                }
                None => Action::Close,
            },
            Key::Enter | Key::Character(' ') if holder.is_some() => self.deliver(&Event::Activate),
            Key::Left | Key::Up | Key::Right | Key::Down => {
                let forward = matches!(key, Key::Right | Key::Down);
                let Some(holder) = holder else {
                    // Nothing focused: the arrows are the page's, and a browser
                    // page that scrolls is scrolled by them.
                    return None;
                };
                // Inside a set of choices the arrows move between them and pick
                // what they land on, which is what a radio group does
                // everywhere. Outside one they are offered to the control
                // itself, which is what a slider wants them for.
                match self.focus.step_in_group(holder, forward) {
                    Some(next) => {
                        self.settings.focus = Some(next);
                        self.deliver(&Event::Activate)
                    }
                    None => self.deliver(&Event::Adjust(if forward { 1 } else { -1 })),
                }
            }
            // Anything else — a bare character, a function key — was never this
            // surface's, and saying so is what lets it through.
            _ => return None,
        })
    }

    /// Handle typed text. Returns whether the surface consumed it.
    pub fn text_input(&mut self, character: char) -> bool {
        if self.focus.kind(self.settings.focus) != Some(FocusKind::Text) {
            return false;
        }
        self.settings.home.insert(character);
        true
    }

    /// What the pointer should look like at `x`, `y`.
    ///
    /// Asked of the tree that drew the frame rather than worked out again: the
    /// answer is *what would a press here report*, so a control cannot light up
    /// under the pointer in one place and respond in another.
    pub fn cursor_at(&mut self, x: f64, y: f64) -> otlyra_platform::Cursor {
        match self.action_at(x, y) {
            Action::None => otlyra_platform::Cursor::Default,
            Action::Focus(_) | Action::HomeHit(_) => otlyra_platform::Cursor::Text,
            _ => otlyra_platform::Cursor::Pointer,
        }
    }

    /// Let go.
    pub fn pointer_released(&mut self) {
        self.pointer_down = false;
        self.press_origin = None;
    }

    /// Scroll the surface.
    pub fn scroll_by(&mut self, delta: f64) {
        self.settings.scroll_by(delta);
    }

    /// What a press at `x`, `y` would report, without reporting it.
    ///
    /// The surface knows where it drew things; this is how anything else asks,
    /// rather than working the geometry out a second time and drifting from it.
    pub fn action_at(&mut self, x: f64, y: f64) -> Action {
        let pointer = self.pointer;
        self.pointer = (x, y);
        let action = self.offer(&Event::PointerHit);
        self.pointer = pointer;
        action
    }

    /// Offer an event to the last frame's tree and apply what comes back.
    fn deliver(&mut self, event: &Event) -> Action {
        let action = self.offer(event);
        // A hit in the home field is applied here rather than in
        // `Settings::apply`: it moves the keyboard to the field, and the
        // field's id belongs to the frame — only the surface has it.
        if let Action::HomeHit(hit) = action {
            self.settings.focus = self.focus.first_text();
            self.settings.home.hit(hit);
            return action;
        }
        self.settings.apply(action.clone());
        action
    }

    /// Offer an event to the last frame's tree, changing nothing.
    fn offer(&mut self, event: &Event) -> Action {
        let Some(root) = self.root.as_mut() else {
            return Action::None;
        };
        let mut cx = Cx::new(self.engine.get_or_insert_with(TextEngine::deferred));
        cx.pointer = self.pointer;
        cx.pointer_down = self.pointer_down;
        cx.press_origin = self.press_origin;
        cx.clicks = self.clicks;
        cx.focus = self.settings.focus;
        cx.theme = self.theme.clone();

        root.event(event, &mut cx).unwrap_or(Action::None)
    }

    /// Paint the surface into `rect`, in window coordinates.
    ///
    /// A rectangle rather than a size, because the surface does not own the
    /// window: it sits under the browser's toolbar, and the pointer positions it
    /// is asked about are the window's. Placing it anywhere else would mean
    /// translating every press on the way in.
    pub fn build_display_list(&mut self, rect: Rect, text: &mut TextEngine, out: &mut DisplayList) {
        out.append(&self.display_list(rect, text));
    }

    pub(crate) fn display_list(&mut self, rect: Rect, text: &mut TextEngine) -> Arc<DisplayList> {
        self.engine.get_or_insert_with(|| text.fork());
        if let Some(built) = &self.cache
            && built.rect == rect
            && built.settings == self.settings
            && built.pointer_down == self.pointer_down
            && !built.hover_changed(self.pointer)
        {
            return Arc::clone(&built.list);
        }

        self.builds += 1;
        let mut built = DisplayList::new();
        let list = &mut built;
        let theme = self.theme.clone();
        let (width, height) = (rect.width, rect.height);
        fill_rounded(list, rect, theme.surface_sunken, 0.0);

        let mut cx = Cx::new(text);
        cx.pointer = self.pointer;
        cx.pointer_down = self.pointer_down;
        cx.press_origin = self.press_origin;
        cx.focus = self.settings.focus;
        cx.theme = theme.clone();
        cx.paint_hover = Some(Vec::new());

        // The order is rebuilt exactly when the tree is, so a frame served from
        // the cache keeps the order that belongs to the tree still standing.
        self.focus.begin();
        let mut root = self.settings.build(&theme, width, &self.focus);
        root.measure(Size::new(width, height), &mut cx);
        root.place(rect, &mut cx);
        root.draw(&mut cx, list);

        controls::hairline(
            &theme,
            list,
            Rect::new(rect.x, rect.y + HEADER_HEIGHT - 1.0, width, 1.0),
        );

        self.root = Some(root);
        let list = Arc::new(built);
        self.cache = Some(Drawn {
            rect,
            settings: self.settings.clone(),
            pointer: self.pointer,
            pointer_down: self.pointer_down,
            hover: cx
                .paint_hover
                .take()
                .expect("settings tracked hover regions"),
            list: Arc::clone(&list),
        });
        list
    }

    /// How many display lists this surface has built rather than reused.
    pub fn builds(&self) -> u64 {
        self.builds
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Draw one frame, which is what gives the surface geometry to be pressed
    /// against.
    fn frame(surface: &mut SettingsSurface) {
        let mut text = TextEngine::new();
        let mut list = DisplayList::new();
        surface.build_display_list(Rect::new(0.0, 0.0, 900.0, 1000.0), &mut text, &mut list);
    }

    #[test]
    fn accessibility_range_steps_accumulate_before_the_next_frame() {
        use otlyra_platform::AccessibilityAction;
        let mut surface = SettingsSurface::new();
        frame(&mut surface);
        let index = surface
            .describe()
            .iter()
            .position(|node| {
                node.role == crate::widget::Role::Slider && node.label.starts_with("Text size")
            })
            .unwrap();
        let before = surface.settings.text_scale;
        assert!(matches!(
            surface.accessibility_action(index, AccessibilityAction::Focus),
            Some(Action::None)
        ));
        assert_eq!(surface.settings.text_scale, before);
        for _ in 0..5 {
            surface
                .accessibility_action(index, AccessibilityAction::Increment)
                .unwrap();
        }
        assert!(surface.settings.text_scale > before);
        for _ in 0..5 {
            surface
                .accessibility_action(index, AccessibilityAction::Decrement)
                .unwrap();
        }
        assert_eq!(surface.settings.text_scale, before);
        for _ in 0..500 {
            surface
                .accessibility_action(index, AccessibilityAction::Increment)
                .unwrap();
        }
        let maximum = surface.settings.text_scale;
        surface
            .accessibility_action(index, AccessibilityAction::Increment)
            .unwrap();
        assert_eq!(surface.settings.text_scale, maximum);
    }

    #[test]
    fn accessibility_focus_does_not_toggle_or_adjust_unrelated_controls() {
        use otlyra_platform::AccessibilityAction;
        let mut surface = SettingsSurface::new();
        frame(&mut surface);
        let index = surface
            .describe()
            .iter()
            .position(|node| node.label == "Load images")
            .unwrap();
        let before = surface.settings.load_images;
        surface
            .accessibility_action(index, AccessibilityAction::Focus)
            .unwrap();
        assert_eq!(surface.settings.load_images, before);
        let focus = surface.focused();
        assert!(
            surface
                .accessibility_action(index, AccessibilityAction::Increment)
                .is_none()
        );
        assert_eq!(surface.focused(), focus);
        assert_eq!(surface.settings.load_images, before);
        surface
            .accessibility_action(index, AccessibilityAction::Activate)
            .unwrap();
        assert_ne!(surface.settings.load_images, before);
    }

    /// Where on a freshly drawn surface a press reports `wanted`.
    ///
    /// The surface knows where it drew things; the test asks it rather than
    /// repeating the arithmetic, which is the whole point of geometry being
    /// computed in one place. A fresh surface per probe, because a press that
    /// lands changes the state the next frame is built from.
    fn find(wanted: &Action) -> (f64, f64) {
        let mut probe = SettingsSurface::new();
        frame(&mut probe);
        for x in (0..900).step_by(8) {
            for y in (0..1000).step_by(2) {
                if probe.action_at(f64::from(x), f64::from(y)) == *wanted {
                    return (f64::from(x), f64::from(y));
                }
            }
        }
        panic!("nothing on the surface reports {wanted:?}");
    }

    #[test]
    fn an_unchanged_frame_is_not_built_a_second_time() {
        let mut surface = SettingsSurface::new();
        frame(&mut surface);
        assert_eq!(surface.builds(), 1);

        frame(&mut surface);
        assert_eq!(surface.builds(), 1, "nothing about it moved");

        // A preference is part of what it is drawn from, so changing one does
        // rebuild it — otherwise the switch would not appear to flip.
        surface.settings.apply(Action::ToggleImages);
        frame(&mut surface);
        assert_eq!(surface.builds(), 2);
    }

    #[test]
    fn pointer_motion_only_rebuilds_when_a_highlight_changes() {
        let mut surface = SettingsSurface::new();
        let mut text = TextEngine::new();
        let rect = Rect::new(0.0, 0.0, 900.0, 1000.0);
        let first = surface.display_list(rect, &mut text);
        surface.pointer_moved(1.0, 1.0);
        assert!(!surface.pointer_needs_frame());
        assert!(Arc::ptr_eq(&first, &surface.display_list(rect, &mut text)));

        let done = surface
            .describe()
            .into_iter()
            .find(|node| node.label == "Done")
            .unwrap()
            .rect;
        let x = done.x + done.width / 2.0;
        let y = done.y + done.height / 2.0;
        surface.pointer_moved(x, y);
        assert!(surface.pointer_needs_frame());
        let hovered = surface.display_list(rect, &mut text);
        assert!(!Arc::ptr_eq(&first, &hovered));

        surface.pointer_moved(x + 1.0, y);
        assert!(!surface.pointer_needs_frame());
        assert!(Arc::ptr_eq(
            &hovered,
            &surface.display_list(rect, &mut text)
        ));
        assert_eq!(surface.pointer_pressed(1), Action::Close);
    }

    #[test]
    fn a_switch_flips_the_preference_it_is_a_view_of() {
        let (x, y) = find(&Action::ToggleImages);

        let mut surface = SettingsSurface::new();
        frame(&mut surface);
        assert!(surface.settings.load_images);

        surface.pointer_moved(x, y);
        assert_eq!(surface.pointer_pressed(1), Action::ToggleImages);
        assert!(!surface.settings.load_images, "the press took effect");
    }

    #[test]
    fn a_radio_picks_one_and_only_one() {
        let (x, y) = find(&Action::SetOnStart(OnStart::Restore));

        let mut surface = SettingsSurface::new();
        frame(&mut surface);
        assert_eq!(surface.settings.on_start, OnStart::Blank);

        surface.pointer_moved(x, y);
        surface.pointer_pressed(1);
        assert_eq!(surface.settings.on_start, OnStart::Restore);
    }

    #[test]
    fn resetting_puts_every_preference_back() {
        let mut surface = SettingsSurface::new();
        surface.settings.apply(Action::ToggleImages);
        surface.settings.apply(Action::ToggleDoNotTrack);
        surface.settings.apply(Action::SetTextScale(150.0));

        surface.settings.apply(Action::Reset);
        assert!(surface.settings.load_images);
        assert!(!surface.settings.do_not_track);
        assert_eq!(surface.settings.text_scale, 100.0);
    }

    #[test]
    fn the_text_size_lands_on_fives_rather_than_wherever_the_pointer_was() {
        let mut settings = Settings::default();
        settings.apply(Action::SetTextScale(103.2));
        assert_eq!(settings.text_scale, 105.0);
        settings.apply(Action::SetTextScale(101.0));
        assert_eq!(settings.text_scale, 100.0);
    }

    #[test]
    fn scrolling_stops_at_both_ends() {
        let mut surface = SettingsSurface::new();
        frame(&mut surface);

        surface.scroll_by(-500.0);
        assert_eq!(surface.settings.scroll, 0.0, "cannot scroll above the top");

        surface.scroll_by(100_000.0);
        let bottom = surface.settings.scroll;
        surface.scroll_by(100.0);
        assert_eq!(
            surface.settings.scroll, bottom,
            "cannot scroll past the end of the content"
        );
    }

    #[test]
    fn typing_reaches_the_home_field_only_when_it_has_the_caret() {
        let mut surface = SettingsSurface::new();
        frame(&mut surface);
        assert!(!surface.text_input('x'), "nothing is focused yet");

        // Tab until the caret is somewhere, which is the field and nothing else:
        // it is the one control on the surface text goes into.
        while !surface.text_input('h') {
            surface.key_pressed(
                Key::Tab,
                Modifiers::default(),
                &mut crate::clipboard::InMemory::default(),
            );
        }
        assert!(surface.settings.home.text().ends_with('h'));
    }

    /// Press Tab `steps` times on a surface that has been drawn, then activate
    /// whatever holds the keyboard.
    ///
    /// A fresh surface each time, because activating changes the state the next
    /// frame would be built from.
    fn activate_after(steps: usize) -> Option<Action> {
        let mut surface = SettingsSurface::new();
        frame(&mut surface);
        for _ in 0..steps {
            surface.key_pressed(
                Key::Tab,
                Modifiers::default(),
                &mut crate::clipboard::InMemory::default(),
            );
        }
        surface.key_pressed(
            Key::Enter,
            Modifiers::default(),
            &mut crate::clipboard::InMemory::default(),
        )
    }

    /// How many places the keyboard stops on the whole surface.
    ///
    /// Named once: three tests walk the surface, and three hard-coded counts
    /// disagreeing with each other is how a control ends up unreachable with the
    /// tests still passing.
    const STOPS: usize = 16;

    /// What every control on the surface reports, in the order Tab reaches them.
    fn traversal() -> Vec<Action> {
        (1..=STOPS).filter_map(activate_after).collect()
    }

    #[test]
    fn tab_reaches_every_control_in_the_order_it_is_drawn() {
        use OnStart::{Blank, Home, Restore};
        assert_eq!(
            traversal(),
            vec![
                // The header, then the cards top to bottom, then the way out —
                // which is exactly the order they are read in.
                Action::Close,
                Action::SetOnStart(Blank),
                Action::SetOnStart(Home),
                Action::SetOnStart(Restore),
                // The home field: Return there closes the caret rather than
                // reporting anything, which is why it says nothing here.
                Action::None,
                Action::ToggleRestoreTabs,
                Action::ToggleImages,
                // Not `ToggleScripts`: there is no script engine, so that switch
                // is drawn dimmed and traversal skips it — a control that cannot
                // be pressed is not a place the keyboard stops.
                // The slider answers the arrows, not Return.
                Action::None,
                Action::ToggleDownloadAsk,
                // The folder chooser is a request rather than a change: only the
                // browser can put a dialogue on the screen.
                Action::ChooseDownloadDirectory,
                Action::SetAppearance(Appearance::Light),
                Action::SetAppearance(Appearance::Dark),
                Action::SetAppearance(Appearance::System),
                Action::ToggleDoNotTrack,
                Action::ToggleThirdPartyCookies,
                Action::Reset,
            ]
        );
    }

    #[test]
    fn tab_from_the_last_control_wraps_to_the_first() {
        let first = activate_after(1);
        let wrapped = activate_after(traversal().len() + 1);
        assert_eq!(wrapped, first, "past the end is the beginning again");

        // And backwards from nothing is the last of them, not the first.
        let mut surface = SettingsSurface::new();
        frame(&mut surface);
        surface.key_pressed(
            Key::Tab,
            Modifiers {
                shift: true,
                ..Modifiers::default()
            },
            &mut crate::clipboard::InMemory::default(),
        );
        assert_eq!(
            surface.key_pressed(
                Key::Enter,
                Modifiers::default(),
                &mut crate::clipboard::InMemory::default()
            ),
            Some(Action::Reset)
        );
    }

    #[test]
    fn activating_by_key_reports_what_a_press_on_the_same_control_reports() {
        // The property that keeps the two paths from drifting: whatever the
        // keyboard reaches, a pointer reaches the same thing and says the same
        // word about it.
        for wanted in [
            Action::ToggleImages,
            Action::ToggleDownloadAsk,
            Action::ChooseDownloadDirectory,
            Action::ToggleDoNotTrack,
            Action::ToggleThirdPartyCookies,
            Action::Reset,
            Action::Close,
        ] {
            let (x, y) = find(&wanted);
            let mut pressed = SettingsSurface::new();
            frame(&mut pressed);
            pressed.pointer_moved(x, y);
            assert_eq!(pressed.pointer_pressed(1), wanted);

            let by_key = (1..=STOPS)
                .filter_map(activate_after)
                .find(|action| *action == wanted);
            assert_eq!(by_key, Some(wanted), "the keyboard cannot reach it");
        }
    }

    #[test]
    fn the_arrows_move_within_a_set_of_choices_and_pick_what_they_land_on() {
        let mut surface = SettingsSurface::new();
        frame(&mut surface);
        // Onto the first of the three start-up choices.
        for _ in 0..2 {
            surface.key_pressed(
                Key::Tab,
                Modifiers::default(),
                &mut crate::clipboard::InMemory::default(),
            );
        }
        assert_eq!(surface.settings.on_start, OnStart::Blank);

        surface.key_pressed(
            Key::Down,
            Modifiers::default(),
            &mut crate::clipboard::InMemory::default(),
        );
        assert_eq!(surface.settings.on_start, OnStart::Home);
        surface.key_pressed(
            Key::Down,
            Modifiers::default(),
            &mut crate::clipboard::InMemory::default(),
        );
        assert_eq!(surface.settings.on_start, OnStart::Restore);
        // Round the end of the group rather than out of it.
        surface.key_pressed(
            Key::Down,
            Modifiers::default(),
            &mut crate::clipboard::InMemory::default(),
        );
        assert_eq!(surface.settings.on_start, OnStart::Blank);
    }

    #[test]
    fn the_arrows_move_a_slider_that_holds_the_keyboard() {
        let mut surface = SettingsSurface::new();
        frame(&mut surface);
        // The text-size slider is the eighth control the keyboard stops at —
        // the ninth thing drawn, with the dimmed scripts switch passed over.
        for _ in 0..8 {
            surface.key_pressed(
                Key::Tab,
                Modifiers::default(),
                &mut crate::clipboard::InMemory::default(),
            );
        }
        assert_eq!(surface.settings.text_scale, 100.0);

        surface.key_pressed(
            Key::Right,
            Modifiers::default(),
            &mut crate::clipboard::InMemory::default(),
        );
        assert_eq!(surface.settings.text_scale, 105.0);
        surface.key_pressed(
            Key::Left,
            Modifiers::default(),
            &mut crate::clipboard::InMemory::default(),
        );
        surface.key_pressed(
            Key::Left,
            Modifiers::default(),
            &mut crate::clipboard::InMemory::default(),
        );
        assert_eq!(surface.settings.text_scale, 95.0);
    }

    #[test]
    fn escape_drops_the_focus_before_it_leaves_the_surface() {
        let mut surface = SettingsSurface::new();
        frame(&mut surface);
        surface.key_pressed(
            Key::Tab,
            Modifiers::default(),
            &mut crate::clipboard::InMemory::default(),
        );

        assert_eq!(
            surface.key_pressed(
                Key::Escape,
                Modifiers::default(),
                &mut crate::clipboard::InMemory::default()
            ),
            Some(Action::None),
            "the first press only lets go of the control"
        );
        assert_eq!(
            surface.key_pressed(
                Key::Escape,
                Modifiers::default(),
                &mut crate::clipboard::InMemory::default()
            ),
            Some(Action::Close),
            "with nothing focused, it leaves"
        );
    }

    #[test]
    fn moving_the_focus_rebuilds_the_frame_so_the_ring_is_drawn() {
        let mut surface = SettingsSurface::new();
        frame(&mut surface);
        assert_eq!(surface.builds(), 1);

        surface.key_pressed(
            Key::Tab,
            Modifiers::default(),
            &mut crate::clipboard::InMemory::default(),
        );
        frame(&mut surface);
        assert_eq!(surface.builds(), 2, "the ring is part of the frame");
    }

    #[test]
    fn an_accelerator_is_the_browsers_even_while_the_settings_are_open() {
        let mut surface = SettingsSurface::new();
        frame(&mut surface);
        let accelerator = Modifiers {
            command: cfg!(target_os = "macos"),
            control: !cfg!(target_os = "macos"),
            ..Modifiers::default()
        };
        assert_eq!(
            surface.key_pressed(
                Key::Character('t'),
                accelerator,
                &mut crate::clipboard::InMemory::default()
            ),
            None,
            "a new tab is not the settings' to swallow"
        );
    }

    #[test]
    fn the_focused_home_field_owns_the_editing_accelerators() {
        let mut surface = SettingsSurface::new();
        frame(&mut surface);
        surface.settings.focus = surface.focus.first_text();
        surface.settings.home.select_all();

        let accelerator = Modifiers {
            command: cfg!(target_os = "macos"),
            control: !cfg!(target_os = "macos"),
            ..Modifiers::default()
        };
        let mut clipboard = crate::clipboard::InMemory::default();
        assert_eq!(
            surface.key_pressed(Key::Character('c'), accelerator, &mut clipboard),
            Some(Action::None),
            "⌘C over the field is the field's"
        );
        assert_eq!(clipboard.read().as_deref(), Some("https://example.com/"));
        assert_eq!(
            surface.key_pressed(Key::Character('t'), accelerator, &mut clipboard),
            None,
            "and ⌘T still is not"
        );
    }

    #[test]
    fn a_press_in_the_home_field_lands_the_caret_and_a_drag_selects() {
        let mut surface = SettingsSurface::new();
        frame(&mut surface);

        // The field, found the way the cursor finds it: by what a press there
        // would report.
        let (x, y) = (56..700)
            .step_by(2)
            .find_map(|y| {
                matches!(surface.action_at(485.0, f64::from(y)), Action::HomeHit(_))
                    .then_some((485.0, f64::from(y)))
            })
            .expect("the surface has a field to press in");

        surface.pointer_moved(x, y);
        surface.pointer_pressed(1);
        assert_eq!(
            surface.focused(),
            surface.focus.first_text(),
            "a press in the field moves the keyboard there"
        );

        // Drag towards the field's end: the selection grows behind the
        // pointer, anchored where the press landed.
        let pressed_at = surface.settings.home.caret();
        surface.pointer_moved(x + 120.0, y);
        let selection = surface.settings.home.selection().expect("a drag selects");
        assert_eq!(selection.start, pressed_at, "anchored at the press");
        surface.pointer_released();
    }

    #[test]
    fn the_pointer_says_what_it_is_over() {
        use otlyra_platform::Cursor;
        let mut surface = SettingsSurface::new();
        frame(&mut surface);

        let (x, y) = find(&Action::ToggleImages);
        assert_eq!(surface.cursor_at(x, y), Cursor::Pointer);

        // Over the field, where a caret can go, it becomes a text bar.
        let field = (56..700)
            .step_by(2)
            .find(|y| matches!(surface.action_at(485.0, f64::from(*y)), Action::HomeHit(_)))
            .expect("the surface has a field to type into");
        assert_eq!(surface.cursor_at(485.0, f64::from(field)), Cursor::Text);

        // And over the surface itself it stays an arrow.
        assert_eq!(surface.cursor_at(5.0, 5.0), Cursor::Default);
    }
}
