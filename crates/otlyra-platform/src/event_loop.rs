//! The winit event loop, and the wall that keeps winit inside this file.
//!
//! Every `winit::` reference in this crate is in this module, so a winit release
//! is a diff bounded by it.

use std::sync::{Arc, mpsc};

use raw_window_handle::HasWindowHandle;
use winit::application::ApplicationHandler;
use winit::cursor::CursorIcon;
use winit::event::{ElementState, MouseButton, WindowEvent};
use winit::event_loop::run_on_demand::EventLoopExtRunOnDemand;
use winit::event_loop::{ActiveEventLoop, ControlFlow, EventLoop, EventLoopProxy};
use winit::window::{Window, WindowAttributes, WindowId};

use crate::a11y::Accessibility;
use crate::compositor::SceneCompositor;
use crate::menu::{NativeMenu, command_from_muda};
use crate::present::{Presented, Presenter};
use crate::render_thread::{FrameContent, FrameJob, FrameReport, RenderReport, RenderThread};
use crate::{FrameRequest, MenuId, Painter, PlatformEvent, Viewport, WindowConfig};

/// Logical pixels one wheel notch scrolls.
const LINE_SCROLL: f64 = 40.0;

/// How many frames in a row the swapchain may refuse before we stop asking.
const MAX_DROPPED_FRAMES: u32 = 8;

/// Translate winit's theme into our own vocabulary.
fn translate_theme(theme: winit::window::Theme) -> crate::ColorScheme {
    match theme {
        winit::window::Theme::Light => crate::ColorScheme::Light,
        winit::window::Theme::Dark => crate::ColorScheme::Dark,
    }
}

/// Translate a winit key into our own vocabulary. `None` for keys nothing acts on.
fn translate_key(key: &winit::keyboard::Key) -> Option<crate::Key> {
    use winit::keyboard::{Key as WinitKey, NamedKey};

    Some(match key {
        WinitKey::Named(named) => match named {
            NamedKey::Enter => crate::Key::Enter,
            NamedKey::Backspace => crate::Key::Backspace,
            NamedKey::Delete => crate::Key::Delete,
            NamedKey::Escape => crate::Key::Escape,
            NamedKey::Tab => crate::Key::Tab,
            NamedKey::ArrowLeft => crate::Key::Left,
            NamedKey::ArrowRight => crate::Key::Right,
            NamedKey::ArrowUp => crate::Key::Up,
            NamedKey::ArrowDown => crate::Key::Down,
            NamedKey::Home => crate::Key::Home,
            NamedKey::End => crate::Key::End,
            NamedKey::PageUp => crate::Key::PageUp,
            NamedKey::PageDown => crate::Key::PageDown,
            NamedKey::F5 => crate::Key::F5,
            _ => return None,
        },
        WinitKey::Character(text) => crate::Key::Character(text.chars().next()?),
        _ => return None,
    })
}

/// What other threads tell the loop: a menu chosen on muda's own callback, a
/// wake from the browser, the GPU coming up. Without these the loop would sit
/// in `Wait` and the menu would appear to do nothing until the next mouse move.
enum UserEvent {
    /// A menu item was chosen.
    Menu(MenuId),
    /// Something off the loop's thread asked for a frame.
    Woken,
    /// Backend discovery completed; the main thread may attach the window.
    #[cfg(not(target_os = "macos"))]
    PresenterInstanceReady(Box<crate::present::PresenterInstance>),
}

/// Where other threads post [`UserEvent`]s: a channel, and the loop woken to
/// read it. winit wakes a loop and carries nothing with the wake.
#[derive(Clone)]
struct Mailbox {
    sender: mpsc::Sender<UserEvent>,
    proxy: EventLoopProxy,
}

impl Mailbox {
    /// Post `event`, and say whether the loop is still there to read it.
    fn send(&self, event: UserEvent) -> bool {
        let posted = self.sender.send(event).is_ok();
        if posted {
            self.proxy.wake_up();
        }
        posted
    }
}

/// Anything that can go wrong opening or driving a window.
///
/// Opaque about its causes on purpose: naming `wgpu::RequestDeviceError` or
/// `winit::error::EventLoopError` here would put a twelve-week-cadence type in the
/// public API. The source chain survives; the concrete types are not named.
#[derive(Debug, thiserror::Error)]
pub enum PlatformError {
    /// The OS event loop could not be created or ran into a fatal error.
    #[error("event loop failed: {0}")]
    EventLoop(String),
    /// The window itself could not be created.
    #[error("window creation failed: {0}")]
    WindowCreation(String),
    /// The menu bar could not be built.
    #[error("menu bar failed: {0}")]
    Menu(#[source] Box<dyn std::error::Error + Send + Sync>),
    /// The GPU presentation path failed.
    #[error("gpu presentation failed: {0}")]
    Gpu(#[source] Box<dyn std::error::Error + Send + Sync>),
    /// The rasterizer failed to allocate or read back a surface.
    #[error("rasterizer failed: {0}")]
    Rasterizer(#[source] Box<dyn std::error::Error + Send + Sync>),
    /// The requested machine-readable startup report could not be written.
    #[error("startup report failed: {0}")]
    StartupReport(#[source] std::io::Error),
    /// The render thread could not be started, or stopped taking frames.
    #[error("render thread failed: {0}")]
    RenderThread(String),
}

impl From<Box<otlyra_gfx::SkiaError>> for PlatformError {
    fn from(error: Box<otlyra_gfx::SkiaError>) -> Self {
        Self::Rasterizer(error)
    }
}

impl From<crate::menu::MenuError> for PlatformError {
    fn from(error: crate::menu::MenuError) -> Self {
        Self::Menu(Box::new(error))
    }
}

impl From<crate::present::PresentError> for PlatformError {
    fn from(error: crate::present::PresentError) -> Self {
        Self::Gpu(Box::new(error))
    }
}

/// Work performed by the platform frame path since the window opened.
///
/// Cumulative counters make a no-op visible: tests and profiles can compare two
/// snapshots and require every field to stay put.
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
struct WorkCounters {
    events_delivered: u64,
    redraw_requests: u64,
    frames_started: u64,
    frames_presented: u64,
    accessibility_updates: u64,
    rasterized_pixels: u64,
    uploaded_bytes: u64,
}

/// Coalesces frame requests, keeps one frame in flight, and owns the one future
/// wake-up.
///
/// A frame is *in flight* from the moment it is handed to the render thread
/// until the render thread reports it. Nothing is built while one is: whatever
/// asks for a frame meanwhile is remembered as owed, and the owed frame is built
/// once the report arrives — one frame, from everything that changed, rather
/// than a queue of frames each already stale.
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
struct FrameScheduler {
    /// A frame is owed and has not been started.
    redraw_pending: bool,
    /// A frame is with the render thread.
    in_flight: bool,
    deadline: Option<std::time::Instant>,
}

/// Focus does not affect visibility. Unsupported native queries leave the
/// last known state alone rather than guessing that an unfocused window hides.
#[derive(Copy, Clone, Debug, Default)]
struct WindowVisibility {
    occluded: bool,
    minimized: bool,
}

/// A frame the presenter refused as occluded while the window was visible.
///
/// Metal reads `NSWindow.occlusionState` on the render thread. Right after a
/// window is shown that state can still say *not visible* while AppKit has not
/// yet delivered the occlusion notification to this loop; when it does arrive
/// it changes nothing here, because this loop already believed the window
/// visible. Without a retry the owed first frame is then never drawn.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct OccludedPresentation {
    /// When to ask for the owed frame again; cleared once that is due.
    retry_at: Option<std::time::Instant>,
    /// Consecutive refusals while visible.
    refusals: u32,
}

/// The first retry after an occluded presentation of a visible window. Each
/// further refusal doubles it up to once a second, so a disagreement that
/// persists costs one refused frame a second rather than a spin, and a window
/// AppKit says is visible is never left without its owed frame.
const OCCLUDED_RETRY_FIRST: std::time::Duration = std::time::Duration::from_millis(50);
const OCCLUDED_RETRY_MAX: std::time::Duration = std::time::Duration::from_secs(1);

fn occluded_retry_delay(refusals: u32) -> std::time::Duration {
    OCCLUDED_RETRY_FIRST
        .saturating_mul(1 << refusals.min(16))
        .min(OCCLUDED_RETRY_MAX)
}

impl WindowVisibility {
    fn visible(self) -> bool {
        !self.occluded && !self.minimized
    }

    fn update(&mut self, occluded: Option<bool>, minimized: Option<bool>) -> Option<bool> {
        let previous = self.visible();
        if let Some(occluded) = occluded {
            self.occluded = occluded;
        }
        if let Some(minimized) = minimized {
            self.minimized = minimized;
        }
        let visible = self.visible();
        (previous != visible).then_some(visible)
    }
}

impl FrameScheduler {
    /// Record one request. `true` means winit needs a new redraw request now.
    ///
    /// `Vsync` is an owed frame like `Now`: what paces it is the frame in
    /// flight, which reports no sooner than the display takes it. An animation
    /// that asks again every time a frame lands therefore runs at the display's
    /// rate — sixty, a hundred and twenty, whatever it is — with no timer
    /// guessing at it.
    fn request(&mut self, request: FrameRequest, now: std::time::Instant) -> bool {
        match request {
            FrameRequest::None => false,
            FrameRequest::Now => {
                // This frame observes everything that a previously scheduled
                // animation frame would have observed. The painter will publish
                // its next deadline after presentation if the animation continues.
                self.deadline = None;
                self.request_now()
            }
            FrameRequest::Vsync => self.request_now(),
            FrameRequest::At(deadline) if deadline <= now => self.request_now(),
            FrameRequest::At(deadline) => {
                self.set_deadline(deadline);
                false
            }
        }
    }

    /// Owe a frame. `true` when winit has to be asked for it now; while a frame
    /// is in flight the answer is no, and the report asks instead.
    fn request_now(&mut self) -> bool {
        if self.redraw_pending {
            return false;
        }
        self.redraw_pending = true;
        !self.in_flight
    }

    fn set_deadline(&mut self, deadline: std::time::Instant) {
        if self.deadline.is_none_or(|current| deadline < current) {
            self.deadline = Some(deadline);
        }
    }

    /// Turn a reached deadline into one coalesced redraw request.
    fn wake_due(&mut self, now: std::time::Instant) -> bool {
        if self.deadline.is_none_or(|deadline| deadline > now) {
            return false;
        }
        self.deadline = None;
        self.request_now()
    }

    /// A frame was built and handed to the render thread.
    fn redraw_started(&mut self) {
        self.redraw_pending = false;
        self.deadline = None;
        self.in_flight = true;
    }

    /// The render thread reported the frame in flight. `true` when another was
    /// owed meanwhile and winit has to be asked for it now.
    fn frame_done(&mut self) -> bool {
        self.in_flight = false;
        self.redraw_pending
    }
}

/// Open one window, paint it with `painter`, and return when it closes.
///
/// The loop blocks in `ControlFlow::Wait`, so nothing here may request a redraw
/// unconditionally.
pub fn run(config: WindowConfig, painter: &mut dyn Painter) -> Result<(), PlatformError> {
    let startup_origin = config.startup_origin;
    let mut builder = EventLoop::builder();
    #[cfg(target_os = "macos")]
    {
        use winit::platform::macos::EventLoopBuilderExtMacOS;
        // The embedder installs its complete native menu before visibility.
        // Avoid building winit's default menu only to replace it immediately.
        // Keep the default for simple painters that supply no menu of their own.
        builder.with_default_menu(config.menu_bar.menus.is_empty());
    }
    if let Some(trace) = config.startup_trace.as_ref() {
        trace.mark("event_loop_build_started");
    }
    let mut event_loop = builder
        .build()
        .map_err(|error| PlatformError::EventLoop(error.to_string()))?;
    if let Some(trace) = config.startup_trace.as_ref() {
        trace.mark("event_loop_created");
    }
    event_loop.set_control_flow(ControlFlow::Wait);
    let (sender, inbox) = mpsc::channel();
    let mailbox = Mailbox {
        sender,
        proxy: event_loop.create_proxy(),
    };

    // muda dispatches on its own callback; hand activations to the loop so it
    // wakes and the app sees one ordered stream of events.
    let menu_mailbox = mailbox.clone();
    muda::MenuEvent::set_event_handler(Some(move |event: muda::MenuEvent| {
        if let Some(id) = command_from_muda(&event) {
            menu_mailbox.send(UserEvent::Menu(id));
        }
    }));

    // A wake is a message on a channel of its own rather than the mailbox
    // handed out directly: the mailbox holds winit's proxy, and no crate above
    // this one may name it.
    let (wake_sender, wake_receiver) = mpsc::channel();
    let wake_mailbox = mailbox.clone();
    std::thread::spawn(move || {
        // Ends when the last waker is dropped, which is when the browser goes.
        while wake_receiver.recv().is_ok() {
            if !wake_mailbox.send(UserEvent::Woken) {
                break;
            }
        }
    });
    painter.set_waker(crate::Waker::new(wake_sender));

    let mut app = WindowedApp {
        config,
        painter,
        a11y: None,
        render: None,
        render_ready: false,
        bootstrap_redraw_retry: None,
        occluded_presentation: None,
        window: None,
        mailbox,
        inbox,
        whole_surface: SceneCompositor::new(),
        menu: None,
        frames: 0,
        startup_origin,
        window_visible: None,
        first_frame: None,
        startup_report_written: false,
        scheduler: FrameScheduler::default(),
        visibility: WindowVisibility::default(),
        work: WorkCounters::default(),
        modifiers: crate::Modifiers::default(),
        pointer: (-1.0, -1.0),
        last_press: None,
        cursor: crate::Cursor::default(),
        pinned_scheme: None,
        dropped_frames: 0,
        failure: None,
    };

    // On demand rather than for good: the loop runs until the window closes and
    // then hands back, which is what lets the app borrow the painter rather
    // than own it, and `run` return the failure it recorded.
    event_loop
        .run_app_on_demand(&mut app)
        .map_err(|error| PlatformError::EventLoop(error.to_string()))?;

    match app.failure {
        Some(error) => Err(error),
        None => Ok(()),
    }
}

struct WindowedApp<'p> {
    config: WindowConfig,
    painter: &'p mut dyn Painter,
    /// The accessibility adapter. Absent if it could not be created, which is a
    /// degraded browser and not a broken one. Declared before the window so it
    /// is dropped first: it has subclassed the window's view, and gives it back.
    a11y: Option<Accessibility>,
    /// Where frames are rasterized and presented. Absent until the window's GPU
    /// surface has been attached. Declared before the window so it is dropped
    /// first: dropping it stops the thread, and the thread holds the swapchain,
    /// which holds a handle on the window.
    render: Option<RenderThread>,
    /// Whether the render thread has its device and can take frames.
    render_ready: bool,
    /// Reissue an initial redraw once if no native frame has started.
    bootstrap_redraw_retry: Option<std::time::Instant>,
    /// The presenter refused the last frame as occluded although native
    /// visibility says the window is visible, so that frame is still owed.
    occluded_presentation: Option<OccludedPresentation>,
    window: Option<Arc<dyn Window>>,
    /// Where background GPU initialization posts that it is done.
    mailbox: Mailbox,
    /// What other threads have posted, read when the loop is woken.
    inbox: mpsc::Receiver<UserEvent>,
    /// The surface a painter with no layers paints its whole frame into, here on
    /// the loop's thread because `paint` is the painter's and the painter is
    /// this thread's. Layered frames go to the render thread's own compositor.
    whole_surface: SceneCompositor,
    /// Held for the application's lifetime: dropping it removes the menu bar.
    menu: Option<NativeMenu>,
    frames: u64,
    /// The executable's startup origin and the milestones reached from it.
    startup_origin: std::time::Instant,
    window_visible: Option<std::time::Instant>,
    first_frame: Option<std::time::Instant>,
    /// Whether benchmark mode has captured its one required presented frame.
    startup_report_written: bool,
    /// The only owner of redraw requests and animation deadlines.
    scheduler: FrameScheduler,
    visibility: WindowVisibility,
    /// Cumulative work, logged with every presented frame.
    work: WorkCounters,
    /// Modifier state, tracked here because winit reports it as its own event and
    /// every key press needs it.
    modifiers: crate::Modifiers,
    /// Where the pointer was last seen, in logical pixels. Kept for the
    /// multi-click radius: winit reports a press with no position on it.
    pointer: (f64, f64),
    /// The last press: when, where, and how many clicks it was the latest of.
    /// What turns three presses into a triple-click.
    last_press: Option<(std::time::Instant, (f64, f64), u32)>,
    /// The cursor currently set, so it is only changed when it actually changes.
    cursor: crate::Cursor,
    /// The scheme the window is currently pinned to, `None` while it follows
    /// the system. Kept so the window is only told when the answer changes —
    /// and so a `ThemeChanged` that merely echoes the pin is not reported as
    /// the system changing its mind.
    pinned_scheme: Option<crate::ColorScheme>,
    /// Consecutive frames the swapchain refused, so retrying stays bounded.
    dropped_frames: u32,
    /// First fatal error, so `run` can return it once the loop unwinds. An
    /// `ApplicationHandler` callback cannot return one, and panicking across the OS
    /// callback boundary is worse.
    failure: Option<PlatformError>,
}

impl WindowedApp<'_> {
    /// How many clicks the press that just happened is the latest of.
    ///
    /// A press within half a second and four logical pixels of the last one
    /// continues its run; anything further in time or place starts a new one.
    /// winit does not count clicks for us, so the counting lives here.
    fn count_click(&mut self) -> u32 {
        const INTERVAL: std::time::Duration = std::time::Duration::from_millis(500);
        const RADIUS: f64 = 4.0;

        let now = std::time::Instant::now();
        let clicks = match self.last_press {
            Some((when, (x, y), count))
                if now.duration_since(when) <= INTERVAL
                    && (self.pointer.0 - x).abs() <= RADIUS
                    && (self.pointer.1 - y).abs() <= RADIUS =>
            {
                count + 1
            }
            _ => 1,
        };
        self.last_press = Some((now, self.pointer, clicks));
        clicks
    }

    /// Record one startup milestone if the config asked for a trace.
    ///
    /// Takes `&self`: the marks land between ordinary mutations of the loop's
    /// state, and a milestone is never a reason to hold the loop mutably.
    fn mark(&self, name: &'static str) {
        if let Some(trace) = self.config.startup_trace.as_ref() {
            trace.mark(name);
        }
    }

    fn viewport(&self) -> Viewport {
        let Some(window) = self.window.as_ref() else {
            return Viewport::new(1, 1, 1.0);
        };
        let size = window.surface_size();
        Viewport::new(size.width, size.height, window.scale_factor())
    }

    fn fail(&mut self, event_loop: &dyn ActiveEventLoop, error: PlatformError) {
        tracing::error!(%error, "fatal platform error; closing the window");
        if self.failure.is_none() {
            self.failure = Some(error);
        }
        event_loop.exit();
    }

    fn take_bootstrap_redraw_retry(&mut self, now: std::time::Instant) -> bool {
        if self.bootstrap_redraw_retry.is_none_or(|at| now < at) {
            return false;
        }
        self.bootstrap_redraw_retry = None;
        self.work.frames_started == 0
            && self.visibility.visible()
            && self.scheduler.redraw_pending
            && !self.scheduler.in_flight
    }

    /// Record what the presenter did with a frame. An occluded result for a
    /// window this loop believes visible keeps the frame owed and schedules a
    /// backed-off retry; any presented frame ends the disagreement.
    fn note_presentation(&mut self, outcome: Presented, now: std::time::Instant) {
        match outcome {
            Presented::Occluded if self.visibility.visible() => {
                let refusals = self.occluded_presentation.map_or(0, |state| state.refusals);
                if refusals == 0 {
                    self.mark("presentation_occluded_while_visible");
                }
                let delay = occluded_retry_delay(refusals);
                tracing::debug!(
                    refusals = refusals + 1,
                    retry_ms = delay.as_secs_f64() * 1000.0,
                    "presenter reported a visible window occluded; frame still owed"
                );
                self.occluded_presentation = Some(OccludedPresentation {
                    retry_at: Some(now + delay),
                    refusals: refusals + 1,
                });
            }
            Presented::Frame => self.occluded_presentation = None,
            Presented::Occluded | Presented::Dropped => {}
        }
    }

    fn take_occluded_retry(&mut self, now: std::time::Instant) -> bool {
        let Some(state) = self.occluded_presentation.as_mut() else {
            return false;
        };
        if state.retry_at.is_none_or(|at| now < at) || !self.visibility.visible() {
            return false;
        }
        state.retry_at = None;
        true
    }

    /// A native occlusion event. One that reports the window visible without
    /// changing this loop's visibility still answers an occluded presentation.
    fn occlusion_changed(&mut self, occluded: bool) {
        self.sync_visibility(Some(occluded));
        if !occluded && self.visibility.visible() && self.occluded_presentation.is_some() {
            self.mark("presentation_unoccluded_redraw");
            self.request_frame(FrameRequest::Now);
        }
    }

    fn next_deadline(&self) -> Option<std::time::Instant> {
        self.scheduler
            .deadline
            .into_iter()
            .chain(self.bootstrap_redraw_retry)
            .chain(self.occluded_presentation.and_then(|state| state.retry_at))
            .min()
    }

    /// Hand an event up and schedule only the frame it asks for.
    fn deliver(&mut self, event: PlatformEvent) {
        self.work.events_delivered += 1;
        tracing::trace!(?event, "platform event delivered");
        let request = self.painter.handle_event(event);

        let cursor = self.painter.cursor();
        if cursor != self.cursor
            && let Some(window) = self.window.as_ref()
        {
            window.set_cursor(
                match cursor {
                    crate::Cursor::Default => CursorIcon::Default,
                    crate::Cursor::Pointer => CursorIcon::Pointer,
                    crate::Cursor::Text => CursorIcon::Text,
                }
                .into(),
            );
            self.cursor = cursor;
        }

        self.sync_window_appearance();
        self.request_frame(request);
        if !self.visibility.visible() {
            self.request_frame(self.painter.next_frame());
        }
    }

    /// The one place that calls winit's `request_redraw`.
    fn request_frame(&mut self, request: FrameRequest) {
        tracing::trace!(?request, "frame requested");
        if !self.visibility.visible() {
            match request {
                FrameRequest::Now | FrameRequest::Vsync => {}
                FrameRequest::At(deadline) => self.scheduler.set_deadline(deadline),
                FrameRequest::None => {}
            }
            return;
        }
        if !self.scheduler.request(request, std::time::Instant::now()) {
            return;
        }
        self.issue_redraw();
    }

    fn issue_redraw(&mut self) {
        if !self.visibility.visible() {
            return;
        }
        // State may change while the GPU device is being requested. The first
        // frame after the render thread is ready observes all of it; rasterizing
        // before there is somewhere to present would only burn startup time.
        if !self.render_ready {
            self.scheduler.redraw_pending = false;
            return;
        }
        let Some(window) = self.window.as_ref() else {
            self.scheduler.redraw_pending = false;
            return;
        };
        window.request_redraw();
        self.work.redraw_requests += 1;
    }

    fn sync_control_flow(&self, event_loop: &dyn ActiveEventLoop) {
        match self.next_deadline() {
            Some(deadline) => event_loop.set_control_flow(ControlFlow::WaitUntil(deadline)),
            None => event_loop.set_control_flow(ControlFlow::Wait),
        }
    }

    fn wake_due(&mut self, now: std::time::Instant) {
        if self.take_bootstrap_redraw_retry(now) {
            self.mark("bootstrap_redraw_reissued");
            self.issue_redraw();
        }
        if self.take_occluded_retry(now) {
            self.mark("presentation_occluded_retry");
            self.request_frame(FrameRequest::Now);
        }
        if self.visibility.visible() {
            if self.scheduler.wake_due(now) {
                self.issue_redraw();
            }
        } else if self
            .scheduler
            .deadline
            .is_some_and(|deadline| deadline <= now)
        {
            self.scheduler.deadline = None;
            // A synchronous painter can have timers even with no native frames.
            // WindowBrowser's content owner schedules its own timers instead.
            self.deliver(PlatformEvent::Woken);
            if self
                .scheduler
                .deadline
                .is_some_and(|deadline| deadline <= now)
            {
                // Visual painters may advance their clock only when painting.
                // Repeating the same overdue deadline would spin while hidden.
                // Timers newly armed by this turn have a later deadline.
                self.scheduler.deadline = None;
            }
        }
    }

    fn sync_visibility(&mut self, occluded: Option<bool>) {
        let minimized = self
            .window
            .as_ref()
            .and_then(|window| window.is_minimized());
        self.update_visibility(occluded, minimized);
    }

    fn update_visibility(&mut self, occluded: Option<bool>, minimized: Option<bool>) {
        let Some(visible) = self.visibility.update(occluded, minimized) else {
            return;
        };
        // Visible animation deadlines no longer apply after a transition.
        // A submitted frame still has to report before a successor can start.
        self.scheduler.deadline = None;
        self.scheduler.redraw_pending = false;
        if !visible {
            self.bootstrap_redraw_retry = None;
        }
        // A transition either way asks for a fresh frame or none at all.
        self.occluded_presentation = None;
        self.deliver(PlatformEvent::VisibilityChanged(visible));
        if visible {
            self.dropped_frames = 0;
            self.request_frame(FrameRequest::Now);
        }
    }

    /// Pin the window — its titlebar — to what the painter wants, or hand it
    /// back to the system.
    ///
    /// On the way back, the system's current answer is delivered explicitly:
    /// while the window was pinned the system may have changed its mind, and
    /// the painter has to hear about it *now* rather than at the next change.
    fn sync_window_appearance(&mut self) {
        let wanted = self.painter.window_appearance();
        if wanted == self.pinned_scheme {
            return;
        }
        let Some(window) = self.window.as_ref() else {
            return;
        };
        window.set_theme(wanted.map(|scheme| match scheme {
            crate::ColorScheme::Light => winit::window::Theme::Light,
            crate::ColorScheme::Dark => winit::window::Theme::Dark,
        }));
        self.pinned_scheme = wanted;
        if wanted.is_none()
            && let Some(scheme) = self
                .window
                .as_ref()
                .and_then(|w| w.theme())
                .map(translate_theme)
        {
            let request = self
                .painter
                .handle_event(PlatformEvent::AppearanceChanged(scheme));
            self.request_frame(request);
        }
    }

    /// Build a frame and hand it to the render thread.
    ///
    /// Building is the painter's, so it happens here; everything after — raster,
    /// readback, upload, waiting for the display — is the render thread's, and
    /// this returns as soon as the frame is handed over. What became of it
    /// arrives later as a [`RenderReport`].
    fn redraw(&mut self, viewport: Viewport) -> Result<(), PlatformError> {
        if !self.visibility.visible() {
            return Ok(());
        }
        if !self.render_ready {
            self.scheduler.redraw_pending = false;
            return Ok(());
        }
        // The system can ask for a redraw on its own — a window uncovered, a
        // display changed — while a frame is still with the render thread. That
        // frame will report, and the report builds the one owed now.
        if self.scheduler.in_flight {
            self.scheduler.redraw_pending = true;
            return Ok(());
        }
        self.bootstrap_redraw_retry = None;
        self.scheduler.redraw_started();
        // Only the first frame carries startup marks. Cloning the handle (an `Arc`)
        // once here keeps the marks free of a `&self` borrow, and skips the work
        // on every later frame.
        let build_started = self.first_frame.is_none().then(std::time::Instant::now);

        // Retained-layer path: a painter that publishes a scene has only what
        // moved re-rasterized. Everything else is painted whole, here, because
        // `paint` draws as it goes and the painter lives on this thread.
        let content = match self.painter.compose(viewport) {
            Some(scene) => FrameContent::Scene(scene),
            None => {
                let pixels = {
                    let _paint = tracing::info_span!(
                        "paint",
                        width = viewport.width,
                        height = viewport.height,
                        scale_factor = viewport.scale_factor
                    )
                    .entered();
                    self.whole_surface
                        .rasterize_whole(&mut *self.painter, viewport)?
                };
                FrameContent::Pixels(pixels)
            }
        };
        let startup_ready = self.painter.startup_ready();
        let trace = if build_started.is_some() && startup_ready {
            self.config.startup_trace.clone()
        } else {
            None
        };
        if let Some(trace) = trace.as_ref() {
            trace.mark_at("chrome_build_started", build_started.unwrap());
            if matches!(&content, FrameContent::Pixels(_)) {
                trace.mark("chrome_raster_complete");
            }
            trace.mark("chrome_build_complete");
        }
        self.work.frames_started += 1;

        let render = self.render.as_ref().expect("ready implies a render thread");
        if !render.submit(FrameJob {
            content,
            viewport,
            trace,
            startup_ready,
        }) {
            return Err(PlatformError::RenderThread(
                "the render thread stopped taking frames".to_owned(),
            ));
        }

        // First frames and resizes use the same asynchronous completion as any
        // other frame. Keep the last presented image while the worker draws;
        // input and later resize events must not wait for raster or a drawable.
        // The scheduler coalesces them into one subsequent frame at the latest
        // native viewport, rather than queuing every intermediate size.
        Ok(())
    }

    /// Act on one thing the render thread said.
    fn handle_render_report(&mut self, event_loop: &dyn ActiveEventLoop, report: RenderReport) {
        match report {
            RenderReport::Ready => {
                self.mark("gpu_ready");
                self.render_ready = true;
                self.request_frame(FrameRequest::Now);
                // A lost native launch redraw must recover even without a new
                // input event. This one-shot deadline shares ControlFlow with
                // normal painter deadlines and is cancelled when a frame starts.
                if self.work.frames_started == 0 {
                    self.bootstrap_redraw_retry =
                        Some(std::time::Instant::now() + std::time::Duration::from_millis(50));
                }
            }
            RenderReport::Failed(error) => self.fail(event_loop, error),
            RenderReport::Frame(frame) => self.frame_finished(event_loop, frame),
        }
        self.sync_control_flow(event_loop);
    }

    /// Complete the submitted job without consuming damage if the window hid
    /// before its report arrived. The render job still releases its flight slot.
    fn complete_frame(&mut self, frame: &FrameReport) -> (bool, bool) {
        let presented = frame.outcome == Presented::Frame && self.visibility.visible();
        self.painter.frame_complete(presented);
        if presented && let Some(trace) = frame.trace.as_ref() {
            trace.mark("first_frame_report_received");
        }
        let owed = self.scheduler.frame_done();
        self.work.rasterized_pixels = self
            .work
            .rasterized_pixels
            .saturating_add(frame.rasterized_pixels);
        (presented, owed)
    }

    /// The frame in flight is done: account for it, and build the next one if
    /// anything asked for it meanwhile.
    fn frame_finished(&mut self, event_loop: &dyn ActiveEventLoop, frame: FrameReport) {
        let (presented, owed) = self.complete_frame(&frame);
        self.note_presentation(frame.outcome, std::time::Instant::now());

        match frame.outcome {
            Presented::Frame | Presented::Occluded => {
                self.dropped_frames = 0;
                if let Err(error) = self.after_present(
                    if presented {
                        Presented::Frame
                    } else {
                        Presented::Occluded
                    },
                    frame.viewport,
                    frame.uploaded_bytes,
                    &frame.trace,
                    frame.startup_ready,
                ) {
                    self.fail(event_loop, error);
                    return;
                }
                if self.startup_report_written {
                    event_loop.exit();
                    return;
                }
                let next = self.painter.next_frame();
                // An animation in a window nobody can see has nobody to show
                // itself to, and nothing would pace it: a hidden swapchain hands
                // back at once. The window coming back asks for a frame itself.
                if !(frame.outcome == Presented::Occluded && next == FrameRequest::Vsync) {
                    self.request_frame(next);
                }
            }
            // Ask for the frame again. Bounded, because a swapchain that fails
            // forever must not turn the blocking loop into a spinning one — that
            // would trade a black window for a hot CPU.
            Presented::Dropped => {
                self.dropped_frames += 1;
                if self.dropped_frames <= MAX_DROPPED_FRAMES {
                    self.request_frame(FrameRequest::Now);
                } else {
                    tracing::warn!(
                        dropped = self.dropped_frames,
                        "the swapchain keeps refusing frames; waiting for the next event"
                    );
                }
            }
        }

        if owed {
            self.issue_redraw();
        }
    }

    /// Frame bookkeeping shared by the whole-surface and composited paths: upload
    /// accounting, the first-frame startup report, the per-frame log, and the
    /// accessibility push that describes what is now on screen.
    fn after_present(
        &mut self,
        outcome: Presented,
        viewport: Viewport,
        upload_bytes: u64,
        trace: &Option<crate::StartupTrace>,
        startup_ready: bool,
    ) -> Result<(), PlatformError> {
        if outcome == Presented::Frame {
            if let Some(trace) = trace.as_ref() {
                trace.mark("upload_complete");
            }
            self.work.uploaded_bytes = self.work.uploaded_bytes.saturating_add(upload_bytes);
            self.frames += 1;
            self.work.frames_presented += 1;
            let now = std::time::Instant::now();
            if startup_ready {
                self.record_first_present(now, viewport, trace)?;
            } else if self.first_frame.is_none()
                && let Some(trace) = &self.config.startup_trace
            {
                trace.mark("early_chrome_present_complete");
            }
            self.log_frame();
        }

        // After the frame, because the tree describes what is now on screen.
        if let Some(update) = self.painter.accessibility()
            && let Some(a11y) = self.a11y.as_mut()
        {
            a11y.update(update);
            self.work.accessibility_updates += 1;
        }
        Ok(())
    }

    /// Record the first presented frame's timings and write the startup report.
    fn record_first_present(
        &mut self,
        now: std::time::Instant,
        viewport: Viewport,
        trace: &Option<crate::StartupTrace>,
    ) -> Result<(), PlatformError> {
        if self.first_frame.is_some() {
            return Ok(());
        }
        self.first_frame = Some(now);
        if let Some(trace) = trace.as_ref() {
            trace.mark("first_present_complete");
        }
        let elapsed = now.saturating_duration_since(self.startup_origin);
        tracing::info!(
            elapsed_ms = elapsed.as_secs_f64() * 1000.0,
            visible_ms = self
                .window_visible
                .map(|visible| now.saturating_duration_since(visible).as_secs_f64() * 1000.0),
            "first chrome frame presented; browser interactive"
        );
        if let Some(path) = self.config.startup_report.as_deref() {
            let visible_ms = self.window_visible.map(|visible| {
                visible
                    .saturating_duration_since(self.startup_origin)
                    .as_secs_f64()
                    * 1000.0
            });
            let stages = trace.as_ref().map(|t| t.stages()).unwrap_or_default();
            let report = startup_report_json(
                elapsed.as_secs_f64() * 1000.0,
                visible_ms,
                viewport,
                &stages,
            );
            std::fs::write(path, report).map_err(PlatformError::StartupReport)?;
            self.startup_report_written = true;
        }
        Ok(())
    }

    /// Log the cumulative work counters for one presented frame.
    /// One event another thread posted.
    fn receive(&mut self, _event_loop: &dyn ActiveEventLoop, event: UserEvent) {
        match event {
            UserEvent::Menu(id) => {
                tracing::debug!(id = ?id, "menu command");
                self.deliver(PlatformEvent::MenuCommand(id));
            }
            UserEvent::Woken => self.deliver(PlatformEvent::Woken),
            #[cfg(not(target_os = "macos"))]
            UserEvent::PresenterInstanceReady(instance) => {
                self.attach_presenter(_event_loop, *instance)
            }
        }
    }

    fn attach_presenter(
        &mut self,
        event_loop: &dyn ActiveEventLoop,
        instance: crate::present::PresenterInstance,
    ) {
        self.mark("wgpu_instance_ready");
        let Some(window) = self.window.as_ref().map(Arc::clone) else {
            return;
        };
        let viewport = self.viewport();
        let seed = match Presenter::prepare(instance, window) {
            Ok(seed) => seed,
            Err(error) => {
                self.fail(event_loop, error.into());
                return;
            }
        };
        self.mark("surface_attached");
        // Adapter, device, swapchain and shader setup stay off the UI thread.
        let proxy = self.mailbox.proxy.clone();
        match RenderThread::spawn(
            seed,
            viewport,
            self.config.renderer,
            self.config.startup_trace.clone(),
            Box::new(move || proxy.wake_up()),
        ) {
            Ok(render) => self.render = Some(render),
            Err(error) => self.fail(event_loop, PlatformError::RenderThread(error.to_string())),
        }
    }

    fn log_frame(&self) {
        let painter_work = self.painter.work_counters();
        tracing::debug!(
            frame = self.frames,
            events = self.work.events_delivered,
            redraw_requests = self.work.redraw_requests,
            frames_started = self.work.frames_started,
            frames_presented = self.work.frames_presented,
            accessibility_updates = self.work.accessibility_updates,
            rasterized_pixels = self.work.rasterized_pixels,
            uploaded_bytes = self.work.uploaded_bytes,
            chrome_reconciles = painter_work.chrome_reconciles,
            chrome_layouts = painter_work.chrome_layouts,
            chrome_paints = painter_work.chrome_paints,
            chrome_semantics = painter_work.chrome_semantics,
            page_paints = painter_work.page_paints,
            "frame presented"
        );
    }
}

impl ApplicationHandler for WindowedApp<'_> {
    // Expired timers must enqueue their redraw before native redraw dispatch.
    // In particular, AppKit drains redraws before calling about_to_wait.
    fn new_events(&mut self, event_loop: &dyn ActiveEventLoop, _: winit::event::StartCause) {
        self.wake_due(std::time::Instant::now());
        self.sync_control_flow(event_loop);
    }

    /// Read everything other threads have posted since the last wake.
    fn proxy_wake_up(&mut self, event_loop: &dyn ActiveEventLoop) {
        let _wake = tracing::info_span!("proxy_wake_up").entered();
        while let Ok(event) = self.inbox.try_recv() {
            self.receive(event_loop, event);
        }
        while let Some(report) = self.render.as_ref().and_then(RenderThread::try_report) {
            self.handle_render_report(event_loop, report);
        }
    }

    /// Drain cross-thread work and turn a reached deadline into one redraw.
    fn about_to_wait(&mut self, event_loop: &dyn ActiveEventLoop) {
        if self.window.is_some() && self.first_frame.is_none() {
            self.mark("first_loop_idle");
        }
        // Anything a screen reader asked for arrived on its own thread and was
        // queued. Drained here, between batches of window events, so it reaches
        // the painter as an ordinary event on the loop's thread like every other.
        if let Some(a11y) = self.a11y.as_ref() {
            for (node, action) in a11y.take_actions() {
                self.deliver(PlatformEvent::AccessibilityRequest { node, action });
            }
        }

        self.wake_due(std::time::Instant::now());
        self.sync_control_flow(event_loop);
    }

    fn can_create_surfaces(&mut self, event_loop: &dyn ActiveEventLoop) {
        if self.window.is_some() {
            // macOS can resume an already-running application; recreating the
            // window here would orphan the surface.
            return;
        }

        self.mark("event_loop_resumed");

        // Both before the window, so the icon and menu bar are in place the moment
        // anything is on screen.
        if let Some(icon) = self.config.icon {
            crate::icon::set_dock_icon(icon, self.config.startup_trace.as_ref());
        }
        self.mark("icon_ready");

        if !self.config.menu_bar.menus.is_empty() {
            match NativeMenu::install(&self.config.menu_bar, self.config.startup_trace.as_ref()) {
                Ok(menu) => self.menu = Some(menu),
                Err(error) => {
                    self.fail(event_loop, error.into());
                    return;
                }
            }
        }
        self.mark("menu_ready");

        // Created hidden: the accessibility adapter must exist before the window is
        // shown for the first time, and it says so by panicking otherwise.
        self.mark("window_attributes_started");
        let attributes = WindowAttributes::default()
            .with_title(self.config.title.clone())
            .with_visible(false)
            .with_surface_size(winit::dpi::LogicalSize::new(
                self.config.logical_size.0,
                self.config.logical_size.1,
            ));

        self.mark("window_attributes_ready");
        let window = match event_loop.create_window(attributes) {
            Ok(window) => Arc::<dyn Window>::from(window),
            Err(error) => {
                self.fail(event_loop, PlatformError::WindowCreation(error.to_string()));
                return;
            }
        };
        self.mark("window_created");

        // AccessKit requires the window to remain hidden until its adapter is
        // attached. GPU initialization has no such requirement and is much
        // slower, so it starts only after the hidden-window work is complete.
        match window.window_handle() {
            Ok(handle) => self.a11y = Some(Accessibility::new(handle.as_raw())),
            Err(error) => tracing::warn!(%error, "no window handle for accessibility"),
        }
        self.mark("accesskit_attached");
        // The painter may already want the window pinned — a saved preference
        // says Dark — and that has to land before the titlebar is ever seen.
        if let Some(wanted) = self.painter.window_appearance() {
            window.set_theme(Some(match wanted {
                crate::ColorScheme::Light => winit::window::Theme::Light,
                crate::ColorScheme::Dark => winit::window::Theme::Dark,
            }));
            self.pinned_scheme = Some(wanted);
        } else if let Some(scheme) = window.theme().map(translate_theme) {
            // What the environment is *now*, before the first frame: without
            // this the embedder would draw its first frame in the default
            // palette and switch on the first change, which reads as a flash.
            self.work.events_delivered += 1;
            let _ = self
                .painter
                .handle_event(PlatformEvent::AppearanceChanged(scheme));
        }

        let viewport = {
            let size = window.surface_size();
            Viewport::new(size.width, size.height, window.scale_factor())
        };
        self.window = Some(Arc::clone(&window));
        self.work.events_delivered += 1;
        let _ = self
            .painter
            .handle_event(PlatformEvent::SurfaceReady(viewport));

        #[cfg(target_os = "macos")]
        {
            // Metal's instance is inexpensive and independent of the display.
            // Attach its layer while the window is hidden, instead of showing
            // an ordinary AppKit backing layer and replacing it one turn later.
            // Only layer attachment runs here; expensive setup stays on the
            // render thread and painting still waits for its Ready report.
            self.mark("wgpu_instance_started");
            let instance = Presenter::instance_without_window();
            self.mark("wgpu_instance_created");
            self.attach_presenter(event_loop, instance);
            if self.failure.is_some() {
                return;
            }
        }

        window.set_visible(true);
        self.deliver(PlatformEvent::VisibilityChanged(true));
        // A window that is key the moment it shows says nothing about it, and
        // the adapter publishes nothing until it hears the window has focus.
        if let Some(a11y) = self.a11y.as_mut() {
            a11y.focus_changed(window.has_focus());
        }
        let visible = std::time::Instant::now();
        self.window_visible = Some(visible);
        self.mark("visibility_requested");
        tracing::info!(
            elapsed_ms = visible
                .saturating_duration_since(self.startup_origin)
                .as_secs_f64()
                * 1000.0,
            width = viewport.width,
            height = viewport.height,
            scale_factor = viewport.scale_factor,
            "window visible; gpu initialization continues in background"
        );

        #[cfg(not(target_os = "macos"))]
        {
            let mailbox = self.mailbox.clone();
            let gpu_window = Arc::clone(&window);
            let trace = self.config.startup_trace.clone();
            std::thread::spawn(move || {
                if let Some(trace) = trace.as_ref() {
                    trace.mark("wgpu_instance_started");
                }
                let instance = Presenter::instance(gpu_window);
                if let Some(trace) = trace.as_ref() {
                    trace.mark("wgpu_instance_created");
                }
                mailbox.send(UserEvent::PresenterInstanceReady(Box::new(instance)));
            });
        }
    }

    fn window_event(
        &mut self,
        event_loop: &dyn ActiveEventLoop,
        _window_id: WindowId,
        event: WindowEvent,
    ) {
        if let (WindowEvent::Focused(focused), Some(a11y)) = (&event, self.a11y.as_mut()) {
            a11y.focus_changed(*focused);
        }

        match event {
            WindowEvent::CloseRequested => {
                let _ = self.painter.handle_event(PlatformEvent::CloseRequested);
                event_loop.exit();
            }
            // Both mean the same thing above us: the drawable changed. winit
            // separates them because scale and pixel size can change alone.
            WindowEvent::SurfaceResized(_) | WindowEvent::ScaleFactorChanged { .. } => {
                self.sync_visibility(None);
                let viewport = self.viewport();
                self.work.events_delivered += 1;
                let request = self.painter.handle_event(PlatformEvent::Resized(viewport));
                self.request_frame(match request {
                    FrameRequest::None => FrameRequest::Now,
                    request => request,
                });
                if !self.visibility.visible() {
                    self.request_frame(self.painter.next_frame());
                }
            }
            // The window became visible or came to the front. Both mean the last
            // frame may never have reached the screen — a swapchain hands back an
            // occluded texture and the paint goes nowhere — and in a loop that
            // blocks in `Wait` nothing else will ask for another one.
            WindowEvent::Occluded(occluded) => {
                self.occlusion_changed(occluded);
            }
            WindowEvent::Focused(focused) => {
                self.sync_visibility(None);
                if focused {
                    self.dropped_frames = 0;
                    self.request_frame(FrameRequest::Now);
                }
            }
            WindowEvent::ThemeChanged(theme) => {
                // While the window is pinned, this event is our own pin coming
                // back, not the system changing its mind — reporting it would
                // poison what *System* later resumes following.
                if self.pinned_scheme.is_none() {
                    self.deliver(PlatformEvent::AppearanceChanged(translate_theme(theme)));
                }
            }

            WindowEvent::ModifiersChanged(modifiers) => {
                let state = modifiers.state();
                self.modifiers = crate::Modifiers {
                    shift: state.shift_key(),
                    control: state.control_key(),
                    alt: state.alt_key(),
                    command: state.meta_key(),
                };
            }

            // Where the pointer came in is where it is: winit says so once, on
            // entering, and sends no move to go with it.
            WindowEvent::PointerEntered { position, .. }
            | WindowEvent::PointerMoved { position, .. } => {
                let scale = self.viewport().scale_factor;
                self.pointer = (position.x / scale, position.y / scale);
                self.deliver(PlatformEvent::PointerMoved {
                    x: self.pointer.0,
                    y: self.pointer.1,
                });
            }
            WindowEvent::PointerLeft { primary: true, .. } => {
                self.deliver(PlatformEvent::PointerLeft);
            }

            WindowEvent::PointerButton { state, button, .. } => {
                // A touch presses as the primary button does; a pointer with no
                // button this knows presses nothing.
                let Some(button) = button.mouse_button() else {
                    return;
                };
                let pressed = state == ElementState::Pressed;
                // The right button asks for a context menu everywhere, and on
                // macOS so does the primary button with control held — which is
                // the gesture that predates a second button and the one this
                // platform's readers still use with a trackpad.
                let secondary = button == MouseButton::Right
                    || (button == MouseButton::Left
                        && cfg!(target_os = "macos")
                        && self.modifiers.control);
                if secondary {
                    // Only the press: what a release of it would mean is
                    // nothing, and delivering one would end a drag nobody began.
                    if pressed {
                        self.deliver(PlatformEvent::ContextMenuRequested);
                    }
                    return;
                }
                if button == MouseButton::Left {
                    let event = if pressed {
                        let clicks = self.count_click();
                        PlatformEvent::PointerPressed { clicks }
                    } else {
                        PlatformEvent::PointerReleased
                    };
                    self.deliver(event);
                }
            }

            WindowEvent::KeyboardInput { event, .. } => {
                if event.state != ElementState::Pressed {
                    return;
                }
                if let Some(key) = translate_key(&event.logical_key) {
                    self.deliver(PlatformEvent::KeyPressed {
                        key,
                        modifiers: self.modifiers,
                    });
                }
                // Text is what the key produced *after* layout, dead keys and the
                // input method had their say — which is why it is a separate event
                // and not something this layer works out from the key.
                if !self.modifiers.command && !self.modifiers.control {
                    for character in event.text.iter().flat_map(|text| text.chars()) {
                        if !character.is_control() {
                            self.deliver(PlatformEvent::TextInput(character));
                        }
                    }
                }
            }

            WindowEvent::MouseWheel { delta, .. } => {
                let scale = self.viewport().scale_factor;
                if let Some(event) = scroll_event(delta, scale, self.modifiers) {
                    self.deliver(event);
                }
            }
            WindowEvent::RedrawRequested => {
                self.sync_visibility(None);
                if let Err(error) = self.redraw(self.viewport()) {
                    self.fail(event_loop, error);
                }
            }
            _ => {}
        }
    }
}

/// Stable wire format consumed by the startup benchmark runner.
///
/// `stages` is the ordered milestone table, each entry milliseconds from the
/// process origin. It is emitted as an array so the aggregator keeps the launch
/// order and can turn adjacent milestones into per-stage durations.
fn startup_report_json(
    process_to_first_frame_ms: f64,
    process_to_visible_ms: Option<f64>,
    viewport: Viewport,
    stages: &[(&'static str, f64)],
) -> String {
    let visible = process_to_visible_ms
        .map(|value| format!("{value:.6}"))
        .unwrap_or_else(|| "null".to_owned());
    let visible_to_first_frame = process_to_visible_ms
        .map(|value| format!("{:.6}", process_to_first_frame_ms - value))
        .unwrap_or_else(|| "null".to_owned());
    let stages_json = if stages.is_empty() {
        "[]".to_owned()
    } else {
        let mut body = String::new();
        for (index, (name, ms)) in stages.iter().enumerate() {
            let comma = if index + 1 < stages.len() { "," } else { "" };
            body.push_str(&format!(
                "\n    {{ \"name\": \"{name}\", \"ms\": {ms:.6} }}{comma}"
            ));
        }
        format!("[{body}\n  ]")
    };
    format!(
        concat!(
            "{{\n",
            "  \"schema\": 2,\n",
            "  \"process_to_visible_ms\": {visible},\n",
            "  \"process_to_first_frame_ms\": {process_to_first_frame_ms:.6},\n",
            "  \"visible_to_first_frame_ms\": {visible_to_first_frame},\n",
            "  \"physical_width\": {width},\n",
            "  \"physical_height\": {height},\n",
            "  \"scale_factor\": {scale_factor:.6},\n",
            "  \"stages\": {stages}\n",
            "}}\n"
        ),
        visible = visible,
        process_to_first_frame_ms = process_to_first_frame_ms,
        visible_to_first_frame = visible_to_first_frame,
        width = viewport.width,
        height = viewport.height,
        scale_factor = viewport.scale_factor,
        stages = stages_json,
    )
}

/// Turn one winit scroll delta into the event the browser above understands.
///
/// Kept apart from the handler so the one thing here that is easy to get
/// backwards can be looked at directly. Two facts decide it, and both are
/// winit's rather than ours:
///
/// - Which variant arrives says which device it was. Winit reports a *precise*
///   delta as pixels and everything else as lines, and precise means a trackpad.
/// - Both variants use the same sign: positive means the content should move
///   down, which is the reader going *up*. Our event says how far down the page
///   the reader went, so it is negated exactly once — here.
///
/// On macOS the natural-scrolling preference has already been applied to the
/// delta by the system, to a wheel and a trackpad alike, so the one negation
/// serves both and neither device needs a case of its own.
fn scroll_event(
    delta: winit::event::MouseScrollDelta,
    scale: f64,
    modifiers: crate::Modifiers,
) -> Option<PlatformEvent> {
    let (x, y, source) = match delta {
        // A notch, not a distance. What it is worth in pixels is a platform
        // convention; 40 is the figure browsers settled on.
        winit::event::MouseScrollDelta::LineDelta(x, y) => (
            f64::from(x) * LINE_SCROLL,
            f64::from(y) * LINE_SCROLL,
            crate::ScrollSource::Wheel,
        ),
        // Already a distance, in device pixels. Multiplied by nothing: a
        // trackpad has said how far, and a browser that scaled it would move a
        // page by a screen for a gesture that moved a finger a hair.
        winit::event::MouseScrollDelta::PixelDelta(position) => (
            position.x / scale,
            position.y / scale,
            crate::ScrollSource::Trackpad,
        ),
        // winit keeps the list open for kinds of delta it may add; one this
        // does not know scrolls nothing rather than by a guess.
        _ => return None,
    };
    Some(PlatformEvent::Scroll {
        x: -x,
        y: -y,
        source,
        modifiers,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use winit::dpi::PhysicalPosition;
    use winit::event::MouseScrollDelta;

    #[derive(Debug)]
    struct TestProxy;

    impl winit::event_loop::EventLoopProxyProvider for TestProxy {
        fn wake_up(&self) {}
    }

    #[derive(Default)]
    struct InputScene {
        events: u64,
        resized: Option<Viewport>,
        observed: Vec<PlatformEvent>,
        completions: Vec<bool>,
        deadline: Option<std::time::Instant>,
        rearm: Option<std::time::Instant>,
    }

    impl Painter for InputScene {
        fn handle_event(&mut self, event: PlatformEvent) -> FrameRequest {
            self.events += 1;
            self.observed.push(event);
            if event == PlatformEvent::Woken {
                self.deadline = self.rearm.take();
            }
            if let PlatformEvent::Resized(viewport) = event {
                self.resized = Some(viewport);
            }
            FrameRequest::Now
        }

        fn next_frame(&self) -> FrameRequest {
            self.deadline.map_or(FrameRequest::None, FrameRequest::At)
        }

        fn frame_complete(&mut self, presented: bool) {
            self.completions.push(presented);
        }

        fn compose(&mut self, viewport: Viewport) -> Option<crate::Scene> {
            if let Some(latest) = self.resized {
                assert_eq!(viewport, latest, "compose must use the latest resize");
            }
            Some(crate::Scene {
                layers: vec![crate::SceneLayer {
                    id: crate::LayerId(1),
                    rect: crate::LayerRect {
                        x: 0,
                        y: 0,
                        width: viewport.width,
                        height: viewport.height,
                    },
                    epoch: self.events,
                    list: Arc::new(otlyra_gfx::DisplayList::new()),
                    offsets: Vec::new(),
                    background: None,
                    dirty: None,
                }],
            })
        }

        fn paint(&mut self, _: &mut dyn otlyra_gfx::PaintTarget, _: Viewport) {
            panic!("the scene path must run on the worker");
        }
    }

    fn test_app(painter: &mut dyn Painter, render: Option<RenderThread>) -> WindowedApp<'_> {
        let config = WindowConfig::default();
        let startup_origin = config.startup_origin;
        let (sender, inbox) = mpsc::channel();
        WindowedApp {
            config,
            painter,
            a11y: None,
            render_ready: render.is_some(),
            bootstrap_redraw_retry: None,
            occluded_presentation: None,
            render,
            window: None,
            mailbox: Mailbox {
                sender,
                proxy: EventLoopProxy::new(Arc::new(TestProxy)),
            },
            inbox,
            whole_surface: SceneCompositor::new(),
            menu: None,
            frames: 0,
            startup_origin,
            window_visible: None,
            first_frame: None,
            startup_report_written: false,
            scheduler: FrameScheduler::default(),
            visibility: WindowVisibility::default(),
            work: WorkCounters::default(),
            modifiers: crate::Modifiers::default(),
            pointer: (-1.0, -1.0),
            last_press: None,
            cursor: crate::Cursor::default(),
            pinned_scheme: None,
            dropped_frames: 0,
            failure: None,
        }
    }

    #[test]
    fn native_occlusion_and_minimization_must_both_clear_before_resuming() {
        let mut visibility = WindowVisibility::default();
        assert_eq!(visibility.update(Some(true), None), Some(false));
        assert_eq!(visibility.update(Some(true), Some(true)), None);
        assert_eq!(
            visibility.update(Some(false), None),
            None,
            "unknown minimized state must not expose a minimized window"
        );
        assert_eq!(visibility.update(None, Some(false)), Some(true));
        assert_eq!(
            visibility.update(None, None),
            None,
            "focus alone changes no visibility state"
        );
        assert_eq!(visibility.update(None, Some(true)), Some(false));
        assert_eq!(visibility.update(Some(false), Some(false)), Some(true));
    }

    #[test]
    fn hidden_redraws_submit_no_jobs_and_restore_uses_the_latest_viewport() {
        use std::time::{Duration, Instant};
        let (submitted, jobs) = mpsc::channel();
        let render = RenderThread::controlled(move |job| {
            submitted.send(job.viewport).unwrap();
            FrameReport {
                outcome: Presented::Frame,
                viewport: job.viewport,
                rasterized_pixels: 0,
                uploaded_bytes: 0,
                trace: None,
                startup_ready: true,
            }
        });
        let mut painter = InputScene::default();
        let mut app = test_app(&mut painter, Some(render));
        let initial = Viewport::new(800, 600, 1.0);
        let latest = Viewport::new(2000, 1200, 2.0);
        app.redraw(initial).unwrap();
        assert_eq!(jobs.recv_timeout(Duration::from_secs(2)).unwrap(), initial);
        app.scheduler.deadline = Some(Instant::now() + Duration::from_secs(1));
        app.update_visibility(Some(true), Some(false));
        assert_eq!(app.scheduler.deadline, None);
        app.deliver(PlatformEvent::Resized(latest));
        for _ in 0..40 {
            app.deliver(PlatformEvent::PointerMoved { x: 40.0, y: 20.0 });
            app.request_frame(FrameRequest::Vsync);
            app.redraw(latest).unwrap();
        }
        assert_eq!(
            app.work.frames_started, 1,
            "hidden input/animation must submit no raster jobs"
        );
        assert!(jobs.try_recv().is_err());
        let deadline = Instant::now() + Duration::from_secs(2);
        let report = loop {
            if let Some(RenderReport::Frame(frame)) = app.render.as_ref().unwrap().try_report() {
                break frame;
            }
            assert!(Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(1));
        };
        assert_eq!(
            app.complete_frame(&report),
            (false, false),
            "a completion after hiding releases flight without consuming damage"
        );
        app.after_present(Presented::Occluded, report.viewport, 0, &None, true)
            .unwrap();
        assert!(
            app.first_frame.is_none(),
            "a hidden completion cannot satisfy startup"
        );
        assert!(!app.scheduler.in_flight);
        app.update_visibility(Some(false), Some(false));
        app.redraw(latest).unwrap();
        assert_eq!(jobs.recv_timeout(Duration::from_secs(2)).unwrap(), latest);
        assert_eq!(app.work.frames_started, 2);
        drop(app);
        assert_eq!(painter.completions, [false]);
        assert_eq!(
            painter
                .observed
                .iter()
                .filter(|event| matches!(event, PlatformEvent::VisibilityChanged(_)))
                .copied()
                .collect::<Vec<_>>(),
            [
                PlatformEvent::VisibilityChanged(false),
                PlatformEvent::VisibilityChanged(true)
            ]
        );
    }

    #[test]
    fn hidden_timer_deadlines_wake_the_painter_without_a_frame() {
        let now = std::time::Instant::now();
        let next = now + std::time::Duration::from_secs(1);
        let mut painter = InputScene {
            deadline: Some(now),
            rearm: Some(next),
            ..Default::default()
        };
        let mut app = test_app(&mut painter, None);
        app.update_visibility(Some(true), None);
        assert_eq!(app.scheduler.deadline, Some(now));
        app.wake_due(now);
        assert_eq!(
            app.scheduler.deadline,
            Some(next),
            "a timer rearmed by this turn must keep its next wake"
        );
        assert!(!app.scheduler.redraw_pending);
        assert_eq!(app.work.frames_started, 0);
        assert_eq!(app.work.redraw_requests, 0);
        app.wake_due(now);
        app.wake_due(next);
        assert_eq!(app.scheduler.deadline, None);
        drop(app);
        assert_eq!(
            painter.observed,
            [
                PlatformEvent::VisibilityChanged(false),
                PlatformEvent::Woken,
                PlatformEvent::Woken
            ]
        );
    }

    #[test]
    fn a_visual_deadline_that_requires_painting_does_not_spin_while_hidden() {
        struct PaintDeadline(std::time::Instant);
        impl Painter for PaintDeadline {
            fn handle_event(&mut self, _: PlatformEvent) -> FrameRequest {
                FrameRequest::None
            }
            fn next_frame(&self) -> FrameRequest {
                FrameRequest::At(self.0)
            }
            fn paint(&mut self, _: &mut dyn otlyra_gfx::PaintTarget, _: Viewport) {
                panic!("hidden deadlines must not paint");
            }
        }
        let now = std::time::Instant::now();
        let mut painter = PaintDeadline(now);
        let mut app = test_app(&mut painter, None);
        app.update_visibility(Some(true), None);
        app.wake_due(now);
        assert_eq!(app.scheduler.deadline, None);
        assert_eq!(app.work.events_delivered, 2);
        for _ in 0..40 {
            app.wake_due(now);
        }
        assert_eq!(
            app.work.events_delivered, 2,
            "one consumed visual deadline must not create repeated wakes"
        );
        assert_eq!(app.work.frames_started, 0);
    }

    #[test]
    fn first_frame_and_resizes_accept_input_while_rendering_at_both_scales() {
        use std::time::{Duration, Instant};

        for scale in [1, 2] {
            let (started, jobs) = mpsc::channel();
            let (release, gate) = mpsc::channel();
            let render = RenderThread::controlled(move |job| {
                let FrameContent::Scene(scene) = job.content else {
                    panic!("a retained scene is expected");
                };
                started.send((job.viewport, scene.layers[0].epoch)).unwrap();
                // Raster cannot finish until UI input has been processed. Bound
                // the gate so a failing assertion never leaves Drop::join hung.
                gate.recv_timeout(Duration::from_secs(2)).unwrap();
                FrameReport {
                    outcome: Presented::Frame,
                    viewport: job.viewport,
                    rasterized_pixels: 0,
                    uploaded_bytes: 0,
                    trace: None,
                    startup_ready: job.startup_ready,
                }
            });
            let config = WindowConfig::default();
            let startup_origin = config.startup_origin;
            let (sender, inbox) = mpsc::channel();
            let mut painter = InputScene::default();
            let mut app = WindowedApp {
                config,
                painter: &mut painter,
                a11y: None,
                render: Some(render),
                render_ready: true,
                bootstrap_redraw_retry: None,
                occluded_presentation: None,
                window: None,
                mailbox: Mailbox {
                    sender,
                    proxy: EventLoopProxy::new(Arc::new(TestProxy)),
                },
                inbox,
                whole_surface: SceneCompositor::new(),
                menu: None,
                frames: 0,
                startup_origin,
                window_visible: None,
                first_frame: None,
                startup_report_written: false,
                scheduler: FrameScheduler::default(),
                visibility: WindowVisibility::default(),
                work: WorkCounters::default(),
                modifiers: crate::Modifiers::default(),
                pointer: (-1.0, -1.0),
                last_press: None,
                cursor: crate::Cursor::default(),
                pinned_scheme: None,
                dropped_frames: 0,
                failure: None,
            };
            for (index, width) in [800, 900, 1000].into_iter().enumerate() {
                let viewport = Viewport::new(width * scale, 600 * scale, f64::from(scale));
                let began = Instant::now();
                app.redraw(viewport).unwrap();
                assert!(
                    began.elapsed() < Duration::from_millis(80),
                    "first frame/resize must not wait 100 ms for raster completion"
                );
                assert_eq!(
                    jobs.recv_timeout(Duration::from_secs(2)).unwrap(),
                    (viewport, (index * 3) as u64)
                );
                app.deliver(PlatformEvent::Resized(Viewport::new(
                    (width + 30) * scale,
                    600 * scale,
                    f64::from(scale),
                )));
                let latest = Viewport::new((width + 100) * scale, 600 * scale, f64::from(scale));
                app.deliver(PlatformEvent::Resized(latest));
                app.deliver(PlatformEvent::PointerMoved { x: 40.0, y: 20.0 });
                // More redraws while the worker is busy owe one replacement,
                // and neither submit an obsolete frame nor build another list.
                app.redraw(latest).unwrap();
                assert!(jobs.try_recv().is_err());
                assert!(app.render.as_ref().unwrap().try_report().is_none());
                assert_eq!(app.work.events_delivered, ((index + 1) * 3) as u64);
                assert_eq!(app.work.frames_started, (index + 1) as u64);
                release.send(()).unwrap();
                let deadline = Instant::now() + Duration::from_secs(2);
                loop {
                    if let Some(RenderReport::Frame(frame)) =
                        app.render.as_ref().unwrap().try_report()
                    {
                        assert_eq!(frame.viewport, viewport);
                        break;
                    }
                    assert!(
                        Instant::now() < deadline,
                        "worker must complete after release"
                    );
                    std::thread::yield_now();
                }
                assert!(
                    app.scheduler.frame_done(),
                    "input owes exactly one successor"
                );
            }
        }
    }

    #[test]
    fn bootstrap_retry_preserves_one_owed_frame_and_never_repeats() {
        let mut painter = InputScene::default();
        let mut app = test_app(&mut painter, None);
        app.render_ready = true;
        let due = std::time::Instant::now() + std::time::Duration::from_millis(50);
        app.bootstrap_redraw_retry = Some(due);
        assert!(
            app.scheduler
                .request(FrameRequest::Now, std::time::Instant::now())
        );
        app.scheduler
            .set_deadline(due + std::time::Duration::from_secs(1));
        assert_eq!(app.next_deadline(), Some(due));
        assert!(!app.take_bootstrap_redraw_retry(due - std::time::Duration::from_millis(1)));
        assert_eq!(app.bootstrap_redraw_retry, Some(due));
        assert!(app.take_bootstrap_redraw_retry(due));
        assert!(app.scheduler.redraw_pending);
        assert!(!app.scheduler.in_flight);
        assert!(!app.take_bootstrap_redraw_retry(due));
        app.scheduler.redraw_started();
        app.bootstrap_redraw_retry = Some(due);
        assert!(!app.take_bootstrap_redraw_retry(due));
    }

    #[test]
    fn bootstrap_retry_does_not_repeat_started_or_hidden_frames() {
        let mut painter = InputScene::default();
        let mut app = test_app(&mut painter, None);
        app.render_ready = true;
        let due = std::time::Instant::now() + std::time::Duration::from_millis(50);
        assert!(
            app.scheduler
                .request(FrameRequest::Now, std::time::Instant::now())
        );
        app.work.frames_started = 1;
        app.bootstrap_redraw_retry = Some(due);
        assert!(!app.take_bootstrap_redraw_retry(due));
        app.work.frames_started = 0;
        app.bootstrap_redraw_retry = Some(due);
        app.update_visibility(Some(true), Some(false));
        assert!(!app.take_bootstrap_redraw_retry(due));
        assert!(!app.scheduler.redraw_pending);
        app.update_visibility(Some(false), Some(false));
        assert!(app.visibility.visible());
        assert_eq!(app.work.events_delivered, 2);
        assert!(!app.take_bootstrap_redraw_retry(due));
    }

    #[test]
    fn an_occluded_presentation_of_a_visible_window_stays_owed_and_backs_off() {
        use std::time::Duration;
        let mut painter = InputScene::default();
        let mut app = test_app(&mut painter, None);
        app.render_ready = true;
        let now = std::time::Instant::now();
        // The first frame started and its report said occluded, so the
        // bootstrap retry no longer applies; this one must.
        app.scheduler.redraw_started();
        app.work.frames_started = 1;
        app.note_presentation(Presented::Occluded, now);
        let mut expected = now + OCCLUDED_RETRY_FIRST;
        assert_eq!(app.next_deadline(), Some(expected));
        assert!(!app.take_occluded_retry(expected - Duration::from_millis(1)));
        assert!(app.take_occluded_retry(expected));
        assert!(
            !app.take_occluded_retry(expected),
            "each retry is consumed once"
        );
        assert_eq!(app.next_deadline(), None);
        let mut delays = Vec::new();
        for _ in 1..40 {
            app.note_presentation(Presented::Occluded, now);
            expected = app.next_deadline().expect("an owed frame is retried");
            delays.push((expected - now).as_millis());
            assert!(app.take_occluded_retry(expected));
        }
        assert_eq!(delays[..6], [100, 200, 400, 800, 1000, 1000]);
        assert!(
            delays.iter().all(|&delay| delay <= 1000),
            "a persistent disagreement retries at most once a second instead of spinning"
        );
        assert!(app.occluded_presentation.is_some());
        app.note_presentation(Presented::Dropped, now);
        assert!(app.occluded_presentation.is_some());
        app.note_presentation(Presented::Frame, now);
        assert_eq!(app.occluded_presentation, None);
    }

    #[test]
    fn a_due_occluded_retry_owes_exactly_one_frame() {
        let mut painter = InputScene::default();
        let mut app = test_app(&mut painter, None);
        app.render_ready = true;
        let now = std::time::Instant::now();
        app.note_presentation(Presented::Occluded, now);
        // Keep a frame in flight so the owed request is observable without a
        // native window: it must coalesce behind that frame, not be dropped.
        app.scheduler.redraw_started();
        app.wake_due(now + OCCLUDED_RETRY_FIRST);
        assert!(app.scheduler.redraw_pending);
        assert!(app.scheduler.frame_done(), "the retry owes one successor");
        app.scheduler.redraw_started();
        app.wake_due(now + OCCLUDED_RETRY_FIRST * 4);
        assert!(
            !app.scheduler.redraw_pending,
            "a consumed retry does not repeat"
        );
    }

    #[test]
    fn a_visible_occlusion_event_answers_an_occluded_presentation() {
        let mut painter = InputScene::default();
        let mut app = test_app(&mut painter, None);
        app.render_ready = true;
        app.scheduler.redraw_started();
        // Without an occluded presentation, a no-op visibility event asks
        // for nothing.
        app.occlusion_changed(false);
        assert!(!app.scheduler.redraw_pending);
        app.note_presentation(Presented::Occluded, std::time::Instant::now());
        app.occlusion_changed(false);
        assert!(
            app.scheduler.redraw_pending,
            "the notification that arrives after the refused frame must redraw"
        );
        assert_eq!(app.work.events_delivered, 0, "no visibility transition");
    }

    #[test]
    fn hidden_windows_do_not_retry_occluded_presentations() {
        let mut painter = InputScene::default();
        let mut app = test_app(&mut painter, None);
        let now = std::time::Instant::now();
        app.note_presentation(Presented::Occluded, now);
        assert!(app.occluded_presentation.is_some());
        app.occlusion_changed(true);
        assert_eq!(app.occluded_presentation, None);
        app.note_presentation(Presented::Occluded, now);
        assert_eq!(
            app.occluded_presentation, None,
            "a hidden window's occluded frames are expected"
        );
        assert!(!app.take_occluded_retry(now + OCCLUDED_RETRY_FIRST * 64));
        assert_eq!(app.next_deadline(), None);
    }

    #[test]
    fn loading_frame_is_not_recorded_as_complete_startup() {
        let config = WindowConfig::default();
        let startup_origin = config.startup_origin;
        let (sender, inbox) = mpsc::channel();
        let mut painter = InputScene::default();
        let mut app = WindowedApp {
            config,
            painter: &mut painter,
            a11y: None,
            render: None,
            render_ready: false,
            bootstrap_redraw_retry: None,
            occluded_presentation: None,
            window: None,
            mailbox: Mailbox {
                sender,
                proxy: EventLoopProxy::new(Arc::new(TestProxy)),
            },
            inbox,
            whole_surface: SceneCompositor::new(),
            menu: None,
            frames: 0,
            startup_origin,
            window_visible: None,
            first_frame: None,
            startup_report_written: false,
            scheduler: FrameScheduler::default(),
            visibility: WindowVisibility::default(),
            work: WorkCounters::default(),
            modifiers: crate::Modifiers::default(),
            pointer: (-1.0, -1.0),
            last_press: None,
            cursor: crate::Cursor::default(),
            pinned_scheme: None,
            dropped_frames: 0,
            failure: None,
        };
        let viewport = Viewport::new(800, 600, 1.0);
        assert!(app.painter.startup_ready());
        app.after_present(Presented::Frame, viewport, 0, &None, false)
            .unwrap();
        assert_eq!(app.frames, 1);
        assert!(app.first_frame.is_none());
        app.after_present(Presented::Frame, viewport, 0, &None, true)
            .unwrap();
        assert_eq!(app.frames, 2);
        assert!(app.first_frame.is_some());
    }

    #[test]
    fn startup_report_is_stable_machine_readable_json() {
        let stages = [
            ("main_entered", 0.5),
            ("visibility_requested", 40.0),
            ("first_present_complete", 91.25),
        ];
        let report =
            startup_report_json(91.25, Some(40.0), Viewport::new(2048, 1536, 2.0), &stages);
        let value: serde_json::Value = serde_json::from_str(&report).expect("valid JSON");

        assert_eq!(value["schema"], 2);
        assert_eq!(value["process_to_visible_ms"], 40.0);
        assert_eq!(value["process_to_first_frame_ms"], 91.25);
        assert_eq!(value["visible_to_first_frame_ms"], 51.25);
        assert_eq!(value["physical_width"], 2048);
        assert_eq!(value["physical_height"], 1536);
        assert_eq!(value["scale_factor"], 2.0);

        let recorded = value["stages"].as_array().expect("stages is an array");
        assert_eq!(recorded.len(), 3);
        assert_eq!(recorded[0]["name"], "main_entered");
        assert_eq!(recorded[0]["ms"], 0.5);
        assert_eq!(recorded[2]["name"], "first_present_complete");
        assert_eq!(recorded[2]["ms"], 91.25);
    }

    #[test]
    fn a_startup_trace_records_each_milestone_once_in_order() {
        let trace = crate::StartupTrace::new(std::time::Instant::now());
        trace.mark("main_entered");
        trace.mark("window_created");
        // A path that runs twice must not double-count its milestone.
        trace.mark("window_created");
        let stages = trace.stages();
        assert_eq!(stages.len(), 2);
        assert_eq!(stages[0].0, "main_entered");
        assert_eq!(stages[1].0, "window_created");
        assert!(stages[0].1 <= stages[1].1);
    }

    #[test]
    fn startup_milestones_from_workers_remain_chronological() {
        let trace = crate::StartupTrace::new(std::time::Instant::now());
        let names = [
            "one", "two", "three", "four", "five", "six", "seven", "eight",
        ];
        let barrier = std::sync::Barrier::new(names.len());
        std::thread::scope(|scope| {
            for name in names {
                let trace = &trace;
                let barrier = &barrier;
                scope.spawn(move || {
                    barrier.wait();
                    trace.mark(name);
                });
            }
        });
        let stages = trace.stages();
        assert_eq!(stages.len(), names.len());
        assert!(stages.windows(2).all(|pair| pair[0].1 <= pair[1].1));
    }

    #[test]
    fn a_startup_report_without_a_trace_emits_an_empty_stage_array() {
        let report = startup_report_json(10.0, None, Viewport::new(2, 2, 1.0), &[]);
        let value: serde_json::Value = serde_json::from_str(&report).expect("valid JSON");
        assert_eq!(value["process_to_visible_ms"], serde_json::Value::Null);
        assert_eq!(value["stages"].as_array().expect("array").len(), 0);
    }

    #[test]
    fn a_wheel_notch_is_worth_a_notch_and_says_it_was_a_wheel() {
        // Winit's positive is the content moving down, which is the reader going
        // up the page, so the event that comes out is negative.
        let event = scroll_event(
            MouseScrollDelta::LineDelta(0.0, 1.0),
            1.0,
            crate::Modifiers::default(),
        );
        assert_eq!(
            event,
            Some(PlatformEvent::Scroll {
                x: 0.0,
                y: -LINE_SCROLL,
                source: crate::ScrollSource::Wheel,
                modifiers: Default::default(),
            })
        );
    }

    #[test]
    fn a_trackpad_delta_is_a_distance_in_logical_pixels() {
        // Precise deltas arrive in device pixels, so a 2× display reports twice
        // as many for the same gesture.
        let event = scroll_event(
            MouseScrollDelta::PixelDelta(PhysicalPosition::new(0.0, 24.0)),
            2.0,
            crate::Modifiers::default(),
        );
        assert_eq!(
            event,
            Some(PlatformEvent::Scroll {
                x: 0.0,
                y: -12.0,
                source: crate::ScrollSource::Trackpad,
                modifiers: Default::default(),
            })
        );
    }

    #[test]
    fn both_devices_agree_about_which_way_is_down() {
        // The whole point of one negation in one place: a gesture and a notch
        // that winit reports the same way come out of here the same way too.
        let wheel = scroll_event(
            MouseScrollDelta::LineDelta(0.0, -1.0),
            1.0,
            crate::Modifiers::default(),
        );
        let trackpad = scroll_event(
            MouseScrollDelta::PixelDelta(PhysicalPosition::new(0.0, -1.0)),
            1.0,
            crate::Modifiers::default(),
        );
        let down = |event| match event {
            Some(PlatformEvent::Scroll { y, .. }) => y > 0.0,
            _ => unreachable!("scroll_event only makes scrolls"),
        };
        assert!(down(wheel), "a wheel rolled away from the reader goes down");
        assert!(down(trackpad), "and so does the same gesture on a trackpad");
    }

    #[test]
    fn immediate_frame_requests_are_coalesced_until_the_redraw_starts() {
        let now = std::time::Instant::now();
        let mut scheduler = FrameScheduler::default();

        assert!(scheduler.request(FrameRequest::Now, now));
        assert!(
            !scheduler.request(FrameRequest::Now, now),
            "winit already has one redraw request"
        );

        scheduler.redraw_started();
        assert!(
            !scheduler.request(FrameRequest::Now, now),
            "a change during that frame is owed, not asked for"
        );
        assert!(scheduler.frame_done(), "the frame's report asks for it");
        scheduler.redraw_started();
        scheduler.frame_done();
        assert!(
            scheduler.request(FrameRequest::Now, now),
            "a change after that frame needs the next one at once"
        );
    }

    #[test]
    fn the_earliest_deadline_wins_and_wakes_once() {
        let now = std::time::Instant::now();
        let later = now + std::time::Duration::from_secs(2);
        let sooner = now + std::time::Duration::from_secs(1);
        let mut scheduler = FrameScheduler::default();

        assert!(!scheduler.request(FrameRequest::At(later), now));
        assert!(!scheduler.request(FrameRequest::At(sooner), now));
        assert_eq!(scheduler.deadline, Some(sooner));
        assert!(!scheduler.wake_due(now));
        assert!(scheduler.wake_due(sooner));
        assert_eq!(scheduler.deadline, None);
        assert!(
            !scheduler.wake_due(later),
            "a reached deadline is consumed exactly once"
        );
    }

    #[test]
    fn a_vsync_request_is_owed_behind_the_frame_in_flight() {
        let now = std::time::Instant::now();
        let mut scheduler = FrameScheduler::default();

        assert!(
            scheduler.request(FrameRequest::Vsync, now),
            "with nothing in flight the animation frame starts at once"
        );
        scheduler.redraw_started();
        assert!(
            !scheduler.request(FrameRequest::Vsync, now),
            "the frame in flight paces the next one"
        );
        assert!(scheduler.frame_done(), "and its report asks for it");
        assert_eq!(scheduler.deadline, None, "no timer guesses at the display");
    }

    #[test]
    fn requests_while_a_frame_is_in_flight_become_one_frame() {
        let now = std::time::Instant::now();
        let mut scheduler = FrameScheduler::default();

        assert!(scheduler.request(FrameRequest::Now, now));
        scheduler.redraw_started();
        for _ in 0..5 {
            assert!(!scheduler.request(FrameRequest::Now, now));
        }
        assert!(scheduler.frame_done(), "five requests, one owed frame");
        scheduler.redraw_started();
        assert!(
            !scheduler.frame_done(),
            "nothing asked during the second one"
        );
    }

    #[test]
    fn an_immediate_frame_supersedes_a_pending_deadline() {
        let now = std::time::Instant::now();
        let mut scheduler = FrameScheduler::default();

        assert!(!scheduler.request(
            FrameRequest::At(now + std::time::Duration::from_millis(500)),
            now
        ));
        assert!(scheduler.deadline.is_some());
        assert!(scheduler.request(FrameRequest::Now, now));
        assert_eq!(
            scheduler.deadline, None,
            "the painter will publish a fresh deadline after this frame"
        );
    }
}
