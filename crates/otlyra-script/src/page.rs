//! The parser's script point, answered.
//!
//! [`PageScripts`] is what the HTML parser calls when it stops at a
//! `<script>`: it owns the page's isolate, names each script for diagnostics,
//! runs it, and reports what happened. It reports rather than returns, because
//! a failing script does not fail a document — a browser that stopped parsing
//! at the first exception would render almost nothing on the modern web.

use std::time::{Duration, Instant};

use otlyra_dom::{Document, NodeId};
use otlyra_html::ScriptRunner;
use otter_runtime::ConsoleSinkHandle;

use crate::host::{ScriptError, ScriptHost};

#[path = "page_modules.rs"]
mod modules;

/// Yield between complete timer tasks so a due cohort cannot monopolize content.
const TIMER_SLICE: Duration = Duration::from_millis(4);

/// One page's scripts, and the isolate they run in.
#[derive(Debug)]
pub struct PageScripts {
    /// The document's URL, which every script in it is named after.
    document_url: String,
    /// The isolate. Absent only if building one failed, which is our bug and
    /// not the page's — in that case the page renders without script rather
    /// than not at all.
    host: Option<ScriptHost>,
    /// Where the page's console goes, kept so that a second parse of the same
    /// document gets a new isolate writing to the same place.
    console: Option<ConsoleSinkHandle>,
    /// How many scripts have been handed to us.
    seen: usize,
    /// How many of them ended in an error.
    failed: usize,
    /// Whether any of them changed the document.
    mutated: bool,
    /// The browser fires `load` itself, once the document's subresources are
    /// in, rather than when its last script has run.
    hold_load: bool,
    /// A module finishing its graph cannot fire DOMContentLoaded ahead of
    /// the parser's external classic defer queue.
    hold_classic_defer: bool,
    /// What this page's turns write down: whether the document changed, whether
    /// a frame is owed, where the page thinks it is, where it asked to go.
    ///
    /// This page's, not the thread's — it is lent to the isolate alongside the
    /// document, for exactly as long.
    state: crate::dom::PageState,
    /// The document's module scripts that have not run yet.
    modules: modules::ModuleScripts,
    /// Where the compiled form of fetched scripts and modules is kept between
    /// runs, when the browser keeps it.
    code_cache: Option<std::sync::Arc<crate::code_cache::CodeCache>>,
    /// Each script run through the code cache, by specifier, with the key
    /// its compiled form is kept under.
    cached_scripts: Vec<(String, String)>,
    /// Fetched scripts being compiled, or read back from the code cache, on
    /// the preparing threads, by the key their compiled form is kept under.
    preparing:
        std::collections::HashMap<String, std::sync::mpsc::Receiver<otter_runtime::PreparedScript>>,
    /// The threads that prepare them, started with the first.
    workers: Option<ScriptWorkers>,
}

/// Threads that compile fetched scripts while the page's own thread parses,
/// styles and fetches: a script's bytes arrive long before the parse reaches
/// the point where it runs.
struct ScriptWorkers {
    jobs: std::sync::mpsc::Sender<Box<dyn FnOnce() + Send>>,
}

impl std::fmt::Debug for ScriptWorkers {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ScriptWorkers").finish_non_exhaustive()
    }
}

impl ScriptWorkers {
    /// One thread fewer than the machine has, at least one and at most four;
    /// they end when the page drops its end of the queue.
    fn start() -> Option<Self> {
        let (jobs, queue) = std::sync::mpsc::channel::<Box<dyn FnOnce() + Send>>();
        let queue = std::sync::Arc::new(std::sync::Mutex::new(queue));
        let count = std::thread::available_parallelism()
            .map_or(2, |count| count.get().saturating_sub(1))
            .clamp(1, 4);
        for _ in 0..count {
            let queue = std::sync::Arc::clone(&queue);
            std::thread::Builder::new()
                .name("otlyra-script-compile".to_owned())
                .spawn(move || {
                    loop {
                        let job = queue
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner)
                            .recv();
                        match job {
                            Ok(job) => job(),
                            Err(_) => break,
                        }
                    }
                })
                .ok()?;
        }
        Some(Self { jobs })
    }
}

impl PageScripts {
    /// A script world for the document at `document_url`.
    #[must_use]
    pub fn new(document_url: impl Into<String>) -> Self {
        Self::build(document_url.into(), None)
    }

    /// The same, with somewhere else for the page's console to go.
    #[must_use]
    pub fn with_console(document_url: impl Into<String>, console: ConsoleSinkHandle) -> Self {
        Self::build(document_url.into(), Some(console))
    }

    /// Fire the window's `load` only when [`ScriptRunner::release_load_event`]
    /// says the document's subresources are in, not when parsing ends.
    pub fn hold_load_event(&mut self) {
        self.hold_load = true;
    }

    /// Give `document.cookie` the browser's jar.
    pub fn set_cookies(&mut self, cookies: std::sync::Arc<dyn crate::dom::DocumentCookies>) {
        self.state.set_cookies(cookies);
    }

    /// Give `localStorage` and `sessionStorage` the browser's areas: one for
    /// every tab, and one for this tab.
    pub fn set_storage(
        &mut self,
        local: std::sync::Arc<crate::storage::StorageArea>,
        session: std::sync::Arc<crate::storage::StorageArea>,
    ) {
        self.state.set_storage(local, session);
    }

    /// Use the browser's in-memory IndexedDB store for this document's
    /// creation origin. `None` withholds IndexedDB from a restricted context.
    pub fn set_indexed_db(
        &mut self,
        store: Option<std::sync::Arc<crate::indexeddb_store::IndexedDbStore>>,
    ) {
        match (&mut self.state.indexed_db, store) {
            (Some(access), Some(store)) => access.store = store,
            (_, None) => self.state.indexed_db = None,
            (None, Some(_)) => {}
        }
    }

    /// Set the initial state before any page script runs, without an event.
    pub fn set_initial_hidden(&mut self, hidden: bool) {
        self.state.set_hidden(hidden);
    }

    /// Set the navigation's monotonic origin before parsing begins.
    pub fn set_initial_time_origin(&mut self, at: Instant) {
        self.state.set_clock(Some(crate::clock::PageClock::at(at)));
    }

    /// The palette the page starts with, before its first script runs.
    pub fn set_initial_color_scheme(&mut self, dark: bool) {
        self.state.set_dark(dark);
    }

    /// Set dimensions before the first page script, without a resize event.
    pub fn set_initial_viewport(&mut self, width: f64, height: f64, scale: f64) {
        self.state
            .set_viewport(crate::dom::WindowViewport::new(width, height, scale));
    }

    /// Resize on the script owner; handlers observe the new metrics.
    pub fn set_viewport(&mut self, document: &mut Document, width: f64, height: f64, scale: f64) {
        let viewport = crate::dom::WindowViewport::new(width, height, scale);
        let previous = self.state.viewport();
        if previous == viewport {
            return;
        }
        self.state.set_viewport(viewport);
        if self.seen == 0 {
            return;
        }
        // HTML §8.1.7.3 "update the rendering": the resize steps, then the
        // media query lists that stopped or started matching — which a change
        // of scale alone can do (`resolution`).
        let resized = previous.width != viewport.width || previous.height != viewport.height;
        let source = if resized {
            "window.dispatchEvent(new Event('resize')); __otlyraMediaChanged();"
        } else {
            "__otlyraMediaChanged();"
        };
        let Self { host, state, .. } = self;
        let Some(host) = host.as_mut() else {
            return;
        };
        let outcome = crate::dom::loan(document, state, || {
            host.run_classic_script(source, "<resize>")
        });
        self.absorb_turn();
        if let Err(error) = outcome {
            self.failed += 1;
            tracing::error!(target: "page.script", %error, "a resize listener failed");
        }
    }

    /// Dispatch one user-input event at `target` as its own script turn, and
    /// answer whether the page cancelled it.
    ///
    /// `kind` is an event type and `init` a JSON object, both the browser's
    /// own: page-supplied text never reaches the script source.
    pub fn dispatch_input(
        &mut self,
        document: &mut Document,
        target: NodeId,
        kind: &str,
        init: &str,
    ) -> bool {
        debug_assert!(kind.bytes().all(|byte| byte.is_ascii_lowercase()));
        if !kind.bytes().all(|byte| byte.is_ascii_lowercase()) {
            return false;
        }
        let Self { host, state, .. } = self;
        let Some(host) = host.as_mut() else {
            return false;
        };
        state.set_input_target(Some(target));
        let outcome = crate::dom::loan(document, state, || {
            host.run_classic_script(
                &format!("__otlyraDispatchInput('{kind}', {init})"),
                "<input>",
            )
        });
        self.state.set_input_target(None);
        self.absorb_turn();
        match outcome {
            Ok(outcome) => outcome.completion == "1",
            Err(error) => {
                self.failed += 1;
                tracing::error!(target: "page.script", %error, kind, "an input listener failed");
                false
            }
        }
    }

    /// Run an automation client's script — WebDriver BiDi's `script.evaluate`
    /// or `script.callFunction` — and answer the BiDi result as JSON text.
    ///
    /// One turn runs it; a promise it returns is awaited across that turn's
    /// microtask checkpoint, and a second turn takes the answer. A promise
    /// that waits on a timer or the network has not settled by then.
    pub fn automation_script(
        &mut self,
        document: &mut Document,
        source: &str,
        call: Option<(&str, &str)>,
        await_promise: bool,
    ) -> Result<String, String> {
        let script = match call {
            None => format!(
                "__otlyraBidiEvaluate({}, {await_promise})",
                js_string(source)
            ),
            Some((arguments, this)) => format!(
                "__otlyraBidiCall({}, {}, {}, {await_promise})",
                js_string(source),
                js_string(arguments),
                js_string(this)
            ),
        };
        for turn in [script.as_str(), "__otlyraBidiTake()"] {
            let Self { host, state, .. } = self;
            let Some(host) = host.as_mut() else {
                return Err("this page has no script engine".to_owned());
            };
            let outcome = crate::dom::loan(document, state, || {
                host.run_classic_script(turn, "<automation>")
            });
            self.absorb_turn();
            let outcome = outcome.map_err(|error| error.to_string())?;
            if turn.starts_with("__otlyraBidiTake") {
                if outcome.completion.is_empty() {
                    return Err("the script's promise did not settle within its turn".to_owned());
                }
                return Ok(outcome.completion);
            }
        }
        unreachable!("the second turn answers")
    }

    /// A visibility transition is a script turn on this page's owner. Listeners
    /// see the new state; their mutations and microtasks follow the usual path.
    pub fn set_hidden(&mut self, document: &mut Document, hidden: bool) {
        if self.state.hidden() == hidden {
            return;
        }
        self.state.set_hidden(hidden);
        let Self { host, state, .. } = self;
        let Some(host) = host.as_mut() else {
            return;
        };
        let outcome = crate::dom::loan(document, state, || {
            host.run_classic_script(
                "document.dispatchEvent(new Event('visibilitychange', { bubbles: true }))",
                "<visibilitychange>",
            )
        });
        self.absorb_turn();
        if let Err(error) = outcome {
            self.failed += 1;
            tracing::error!(target: "page.script", %error, "a visibility listener failed");
        }
    }

    fn build(document_url: String, console: Option<ConsoleSinkHandle>) -> Self {
        // The wrapper table is this thread's, and a new page on the same thread
        // inherits it otherwise: entries naming a document nobody will lend
        // again, and roots belonging to an isolate that is gone.
        crate::dom::forget_wrappers();
        let built = match console.clone() {
            Some(console) => ScriptHost::with_console(console),
            None => ScriptHost::new(),
        };
        let host = match built {
            Ok(host) => Some(host),
            Err(error) => {
                tracing::error!(
                    target: "page.script",
                    url = %document_url,
                    %error,
                    "no script engine for this page",
                );
                None
            }
        };
        if let Some(host) = host.as_ref() {
            host.modules().set_document_base(&document_url);
        }
        Self {
            modules: modules::ModuleScripts::default(),
            // What `location` is built from, and what a relative navigation is
            // resolved against.
            state: crate::dom::PageState::new(document_url.clone()),
            document_url,
            host,
            console,
            seen: 0,
            failed: 0,
            mutated: false,
            hold_load: false,
            hold_classic_defer: false,
            code_cache: None,
            cached_scripts: Vec::new(),
            preparing: std::collections::HashMap::new(),
            workers: None,
        }
    }

    /// Run fetched scripts and modules from the compiled form an earlier run
    /// kept in `cache`, and keep what this run compiles there.
    pub fn set_code_cache(&mut self, cache: std::sync::Arc<crate::code_cache::CodeCache>) {
        if let Some(host) = &self.host {
            host.modules().produce_code_caches();
            host.set_engine_code_cache(std::sync::Arc::clone(&cache));
        }
        self.code_cache = Some(cache);
    }

    /// Keep each cached script's compiled form again, with the function
    /// bodies it compiled since it ran, for the next load.
    pub(crate) fn keep_script_caches(&mut self) {
        let (Some(cache), Some(host)) = (&self.code_cache, self.host.as_mut()) else {
            return;
        };
        let warm: Vec<(String, Vec<u8>)> = self
            .cached_scripts
            .iter()
            .filter_map(|(specifier, key)| {
                host.script_code_cache(specifier)
                    .map(|bytes| (key.clone(), bytes))
            })
            .collect();
        cache.store(warm);
    }

    /// Keep the compiled modules the page's module map produced since this
    /// was last called, and every module again whose functions compiled
    /// since, with their bodies.
    pub(crate) fn keep_module_caches(&mut self) {
        let (Some(cache), Some(host)) = (&self.code_cache, self.host.as_mut()) else {
            return;
        };
        let fresh = host.web_module_code_caches();
        cache.store(
            fresh
                .into_iter()
                .map(|fresh| (fresh.request_url, fresh.bytes))
                .collect(),
        );
    }

    /// Take back what the turn that just ended wrote into the page's state.
    ///
    /// Every entry into the isolate ends here. The state came back with the
    /// document when the loan ended; this folds the one flag the page keeps
    /// across turns out of it.
    fn absorb_turn(&mut self) {
        self.mutated |= self.state.take_dirty();
    }

    /// Whether script changed the document since this was last asked, clearing
    /// the answer.
    ///
    /// The page asks after the parse and again after every timer and animation
    /// frame: a document script has rewritten needs its style, layout and paint
    /// run again, and a document it only read does not. Taking rather than
    /// reading is what makes the second question about the second turn — a
    /// sticky flag would make every frame after the first mutation expensive
    /// forever.
    #[must_use]
    pub fn take_mutated(&mut self) -> bool {
        std::mem::take(&mut self.mutated)
    }

    /// How many scripts ran, and how many of those failed.
    #[must_use]
    pub fn tally(&self) -> (usize, usize) {
        (self.seen, self.failed)
    }

    /// The isolate, for a caller that has something else to run in it.
    pub fn host_mut(&mut self) -> Option<&mut ScriptHost> {
        self.host.as_mut()
    }

    /// The document is parsed; run what its scripts deferred.
    ///
    /// `DOMContentLoaded`, then `load`, then the animation-frame and timer
    /// callbacks that were registered while parsing — once each. A page does
    /// most of what it does to itself in exactly those, so a browser that never
    /// ran them would render every scripted page as its skeleton.
    pub fn document_finished(&mut self, document: &mut Document, fire_load_events: bool) {
        self.state.set_ready(true);
        // Ordinary module scripts run after the parse and before
        // `DOMContentLoaded`; while any of them waits for its graph, the
        // event waits with it and is fired by the last one to run.
        let modules_hold = self.modules_hold_content_loaded(document);
        let fire_load_events = fire_load_events && !modules_hold && !self.hold_classic_defer;
        let Self { host, state, .. } = self;
        let Some(host) = host.as_mut() else {
            return;
        };
        let hold = self.hold_load;
        let outcome = crate::dom::loan(document, state, || {
            if fire_load_events && hold {
                host.run_classic_script("__otlyraFlushDeferred('dcl')", "<deferred work>")
            } else {
                host.flush_deferred(fire_load_events)
            }
        });
        self.absorb_turn();
        match outcome {
            Ok(outcome) => tracing::debug!(
                target: "page.script",
                callbacks = outcome.completion.as_str(),
                micros = outcome.duration.as_micros(),
                "deferred work ran",
            ),
            Err(error) => {
                self.failed += 1;
                tracing::error!(target: "page.script", %error, "deferred work failed");
            }
        }
    }

    /// Settle what was waiting on the page's request `id`: a `fetch`
    /// promise, or an `XMLHttpRequest`'s events.
    fn page_response_arrived(
        &mut self,
        document: &mut Document,
        id: u64,
        response: Result<otlyra_html::PageResponse, String>,
    ) {
        // A worker's request: the worker waits for it, the page's script
        // never sees it.
        if self.state.workers.answer(id, &response) {
            return;
        }
        self.state.stage_page_response(id, response);
        let Self { host, state, .. } = self;
        let Some(host) = host.as_mut() else {
            return;
        };
        let source = format!("__otlyraFetchSettle({id})");
        let outcome = crate::dom::loan(document, state, || {
            host.run_classic_script(&source, "<fetch>")
        });
        self.absorb_turn();
        if let Err(error) = outcome {
            self.failed += 1;
            tracing::error!(target: "page.script", %error, "settling a fetch failed");
        }
    }

    /// Whether ordinary module scripts are still to run before
    /// `DOMContentLoaded`. The first call is the end of the parse, which is
    /// when they start running.
    fn modules_hold_content_loaded(&mut self, document: &mut Document) -> bool {
        self.modules_after_parse(document)
    }

    /// When the browser must wake to run this page's next timer, if ever.
    ///
    /// Read between events: it is what turns "wait for the next window event"
    /// into "wait for the next window event, or until this page's `setTimeout`
    /// comes due, whichever is sooner".
    #[must_use]
    pub fn next_deadline(&self) -> Option<Instant> {
        self.host.as_ref()?.timers().next_deadline()
    }

    /// Run a bounded slice of due timer tasks in order, retaining the rest.
    ///
    /// Returns how many callbacks ran. A callback that throws is reported and
    /// the next one still runs, which is what the event loop does: one task's
    /// exception is not the next task's business.
    pub fn run_due_timers(&mut self, document: &mut Document) -> usize {
        self.run_due_timers_until(document, Instant::now() + TIMER_SLICE)
    }

    /// Run complete callbacks and their microtasks until a soft deadline.
    /// A single callback can overrun it; the watchdog retains its own limit.
    pub fn run_due_timers_until(&mut self, document: &mut Document, deadline: Instant) -> usize {
        let cutoff = Instant::now();
        let deadline = deadline.min(cutoff + TIMER_SLICE);
        if cutoff >= deadline {
            return 0;
        }
        // Destructured so the state can be lent while the isolate and the
        // failure tally are still reachable: they are three disjoint fields, and
        // borrowing `self` whole would make them one.
        let Self {
            host,
            state,
            failed,
            ..
        } = self;
        let Some(host) = host.as_mut() else {
            return 0;
        };
        if host.timers().next_deadline().is_none_or(|at| at > cutoff) {
            return 0;
        }
        let mut ran = 0;
        crate::dom::loan(document, state, || {
            while let Some(token) = host.timers().take_due(cutoff) {
                match host.fire_timer(token) {
                    // A token that named nothing was cancelled between coming
                    // due and being run, which the callback before it may have
                    // done. Not a task and not an error.
                    Ok(fired) => ran += usize::from(fired),
                    Err(error) => {
                        *failed += 1;
                        tracing::error!(target: "page.script", %error, "a timer callback failed");
                    }
                }
                if Instant::now() >= deadline {
                    break;
                }
            }
        });
        self.absorb_turn();
        ran
    }

    /// Run the animation-frame callbacks the page has asked for.
    ///
    /// `timestamp` is what `requestAnimationFrame` hands its callback: the time
    /// the frame is being drawn for, in milliseconds since the page began.
    /// Callbacks registered *by* these run in the next frame, not this one — a
    /// frame that ran them would be a loop with no display in it.
    pub fn run_frame(&mut self, document: &mut Document, timestamp: f64) -> usize {
        if self.state.hidden() {
            return 0;
        }
        // Cleared before the callbacks rather than after them: the frame they
        // asked for is the one being drawn now, and a callback that asks again
        // is asking for the next one. Clearing afterwards would throw that
        // second ask away and stop the loop dead.
        self.state.clear_frames_owed();
        let Self { host, state, .. } = self;
        let Some(host) = host.as_mut() else {
            return 0;
        };
        let outcome = crate::dom::loan(document, state, || {
            host.run_classic_script(&format!("__otlyraRunFrame({timestamp})"), "<frame>")
        });
        self.absorb_turn();
        match outcome {
            Ok(outcome) => outcome.completion.parse().unwrap_or(0),
            Err(error) => {
                self.failed += 1;
                tracing::error!(target: "page.script", %error, "a frame callback failed");
                0
            }
        }
    }

    /// Whether the page has asked for an animation frame it has not been given.
    ///
    /// Read once a frame, and answered without entering the isolate: a frame is
    /// drawn sixty times a second and almost none of them are owed a callback.
    #[must_use]
    pub fn frames_pending(&self) -> bool {
        self.host.is_some() && self.state.frames_owed()
    }

    /// Where this page's script asked to go, if it asked.
    ///
    /// Asked of the page rather than of the thread: with two tabs open, a
    /// navigation requested by one of them must not be answered by the other.
    pub fn take_navigation(&mut self) -> Option<crate::dom::Navigation> {
        self.state.take_navigation()
    }

    /// Where `history.pushState`, `replaceState` and the page's own
    /// traversals moved the document since the browser last asked, without a
    /// load, in order.
    pub fn take_url_changes(&mut self) -> Vec<otlyra_html::UrlChange> {
        self.state.take_url_changes()
    }

    /// Move the document `delta` entries through the session history entries
    /// it made, for the browser's back and forward buttons. False when it has
    /// no entry there.
    pub fn traverse_history(&mut self, document: &mut Document, delta: i32) -> bool {
        let Self { host, state, .. } = self;
        let Some(host) = host.as_mut() else {
            return false;
        };
        let outcome = crate::dom::loan(document, state, || {
            host.run_classic_script(&format!("__otlyraTraverse({delta})"), "<history>")
        });
        self.absorb_turn();
        outcome.is_ok_and(|outcome| outcome.completion == "true")
    }

    /// Run this page's deferred work to a standstill, or until `budget` is
    /// spent.
    ///
    /// For a caller with no event loop to be woken from — a screenshot, a test,
    /// a dump. It sleeps until the next deadline, which is exactly what a
    /// browser must never do and exactly what those callers mean by "let the
    /// page settle".
    ///
    /// Returns how many callbacks ran. A page that keeps scheduling more work
    /// stops at the budget rather than holding the process: `setInterval` is a
    /// loop, and a screenshot is not owed all of it.
    pub fn settle(&mut self, document: &mut Document, budget: Duration) -> usize {
        let deadline = Instant::now() + budget;
        let mut ran = 0;
        loop {
            ran += self.run_due_timers_until(document, deadline);
            if Instant::now() >= deadline {
                break;
            }
            let Some(next) = self.next_deadline() else {
                break;
            };
            if next >= deadline {
                break;
            }
            if let Some(wait) = next.checked_duration_since(Instant::now()) {
                std::thread::sleep(wait);
            }
        }
        ran
    }

    /// Start compiling an external script whose bytes arrived from `url`,
    /// or reading its compiled form back, on a preparing thread, for
    /// [`Self::run_external`] to run when the parse reaches it.
    pub fn prepare_external(&mut self, source: &str, url: &str) {
        let Some(cache) = self.code_cache.clone() else {
            return;
        };
        if source.len() < crate::code_cache::MIN_SCRIPT_BYTES {
            return;
        }
        let key = crate::code_cache::CodeCache::script_key(source);
        if self.preparing.contains_key(&key) {
            return;
        }
        if self.workers.is_none() {
            self.workers = ScriptWorkers::start();
        }
        let Some(workers) = &self.workers else {
            return;
        };
        let (done, prepared) = std::sync::mpsc::channel();
        let (text, url, job_key) = (source.to_owned(), url.to_owned(), key.clone());
        let job = Box::new(move || {
            let kept = cache.load(&job_key);
            let script = otter_runtime::PreparedScript::prepare(
                otter_runtime::SourceInput::from_javascript(text),
                &url,
                kept.as_deref(),
            );
            let _ = done.send(script);
        });
        if workers.jobs.send(job).is_ok() {
            self.preparing.insert(key, prepared);
        }
    }

    /// Run an external script whose bytes have arrived.
    ///
    /// It runs in the same isolate and sees everything the inline scripts left
    /// behind, which is what a browser gives it. What it does *not* get is the
    /// parse: our external scripts all behave as `defer` ones, because the
    /// bytes are fetched on another thread and the parse does not wait.
    pub fn run_external(&mut self, source: &str, element: NodeId, document: &mut Document) {
        self.seen += 1;
        // Named by its own address rather than the page's: an error in a
        // fetched bundle belongs to the bundle, and a stack frame that says
        // which file it is in is the difference between a diagnostic and a
        // riddle.
        let specifier = document.attr(element, "src").map_or_else(
            || format!("{} (external script {})", self.document_url, self.seen),
            str::to_owned,
        );
        let Self {
            host,
            state,
            code_cache,
            cached_scripts,
            preparing,
            ..
        } = self;
        // A fetched script's compiled form is kept by its text. One too
        // short to be worth a file compiles faster than the file reads.
        let cache = code_cache
            .as_deref()
            .filter(|_| source.len() >= crate::code_cache::MIN_SCRIPT_BYTES);
        let key = cache.map(|_| crate::code_cache::CodeCache::script_key(source));
        // Prepared on a preparing thread when its bytes arrived; waiting for
        // one still compiling costs no more than compiling it here.
        let prepared = key
            .as_ref()
            .and_then(|key| preparing.remove(key))
            .and_then(|prepared| prepared.recv().ok());
        state.set_current_script(Some(element));
        let outcome = crate::dom::loan(document, state, || match (cache, key) {
            (Some(cache), Some(key)) => match prepared {
                Some(prepared) => {
                    let specifier = prepared.specifier().to_owned();
                    let outcome = Self::execute_prepared(host, prepared, &key, cache);
                    cached_scripts.push((specifier, key));
                    outcome
                }
                None => {
                    let outcome = Self::execute_cached(host, source, &specifier, &key, cache);
                    cached_scripts.push((specifier.clone(), key));
                    outcome
                }
            },
            _ => Self::execute(host, source, &specifier),
        });
        state.set_current_script(None);
        self.absorb_turn();
        match outcome {
            None => self.failed += 1,
            Some(Ok(())) => {}
            Some(Err(error)) => {
                self.failed += 1;
                tracing::error!(
                    target: "page.script",
                    %error,
                    at = error.excerpt(source).unwrap_or_default(),
                    range = ?error.range(),
                    frames = ?error.frames(),
                    "external script failed",
                );
            }
        }
    }

    /// [`Self::execute`] from the compiled form `cache` keeps for
    /// `specifier`, keeping a fresh one when there was none to use.
    fn execute_cached(
        host: &mut Option<ScriptHost>,
        source: &str,
        specifier: &str,
        key: &str,
        cache: &crate::code_cache::CodeCache,
    ) -> Option<Result<(), ScriptError>> {
        let host = host.as_mut()?;
        let kept = cache.load(key);
        Some(
            host.run_classic_script_cached(source, specifier, kept.as_deref())
                .map(|(outcome, fresh)| {
                    tracing::debug!(
                        target: "page.script",
                        specifier,
                        micros = outcome.duration.as_micros(),
                        cached = fresh.is_none(),
                        "script ran",
                    );
                    if let Some(fresh) = fresh {
                        cache.store(vec![(key.to_owned(), fresh)]);
                    }
                }),
        )
    }

    /// [`Self::execute_cached`] of a script a preparing thread compiled or
    /// read back.
    fn execute_prepared(
        host: &mut Option<ScriptHost>,
        prepared: otter_runtime::PreparedScript,
        key: &str,
        cache: &crate::code_cache::CodeCache,
    ) -> Option<Result<(), ScriptError>> {
        let host = host.as_mut()?;
        Some(host.run_prepared_script(prepared).map(|(outcome, fresh)| {
            tracing::debug!(
                target: "page.script",
                micros = outcome.duration.as_micros(),
                cached = fresh.is_none(),
                prepared = true,
                "script ran",
            );
            if let Some(fresh) = fresh {
                cache.store(vec![(key.to_owned(), fresh)]);
            }
        }))
    }

    /// Run one script and report the outcome. The name is what diagnostics
    /// attribute it to. `None` means there was no engine to run it in.
    ///
    /// Takes the isolate rather than the whole page, so that a caller can lend
    /// the page's state to that isolate at the same time.
    fn execute(
        host: &mut Option<ScriptHost>,
        source: &str,
        specifier: &str,
    ) -> Option<Result<(), ScriptError>> {
        let host = host.as_mut()?;
        Some(host.run_classic_script(source, specifier).map(|outcome| {
            tracing::debug!(
                target: "page.script",
                specifier,
                micros = outcome.duration.as_micros(),
                "script ran",
            );
        }))
    }
}

impl ScriptRunner for PageScripts {
    fn run(&mut self, source: &str, element: NodeId, document: &mut Document) {
        self.seen += 1;
        // Inline scripts have no URL of their own, so they borrow the
        // document's and are numbered in document order. That is what makes
        // "third script on this page" a thing an error message can say.
        let specifier = format!("{} (inline script {})", self.document_url, self.seen);
        // The document is the isolate's for exactly this turn. Anything the
        // script changed in it comes back with it, and the flag says whether
        // there was anything.
        let Self { host, state, .. } = self;
        state.set_current_script(Some(element));
        let outcome = crate::dom::loan(document, state, || Self::execute(host, source, &specifier));
        state.set_current_script(None);
        self.absorb_turn();
        match outcome {
            None => self.failed += 1,
            Some(Ok(())) => {}
            Some(Err(error)) => {
                self.failed += 1;
                if error.interrupted {
                    tracing::warn!(target: "page.script", %error, "script stopped by the watchdog");
                } else {
                    tracing::error!(
                        target: "page.script",
                        %error,
                        at = error.excerpt(source).unwrap_or_default(),
                        range = ?error.range(),
                        frames = ?error.frames(),
                        "script failed",
                    );
                }
            }
        }
    }

    fn release_load_event(&mut self, document: &mut Document) {
        self.hold_load = false;
        self.hold_classic_defer = false;
        PageScripts::document_finished(self, document, true);
    }

    fn prepare_external(&mut self, source: &str, url: &str) {
        PageScripts::prepare_external(self, source, url);
    }

    fn keep_code_caches(&mut self) {
        self.keep_script_caches();
        self.keep_module_caches();
        if self.code_cache.is_some()
            && let Some(host) = self.host.as_mut()
        {
            host.keep_eval_code_caches();
        }
    }

    fn document_finished(&mut self, document: &mut Document, more_scripts_coming: bool) {
        // The load events wait for the external scripts when there are any: a
        // page's `DOMContentLoaded` listeners are mostly registered by them, and
        // an event fired before its listener exists is an event nobody heard.
        self.hold_classic_defer = more_scripts_coming;
        PageScripts::document_finished(self, document, !more_scripts_coming);
    }

    fn next_deadline(&self) -> Option<Instant> {
        PageScripts::next_deadline(self)
    }

    fn run_due_timers(&mut self, document: &mut Document) -> usize {
        PageScripts::run_due_timers(self, document)
    }

    fn run_due_timers_until(&mut self, document: &mut Document, deadline: Instant) -> usize {
        PageScripts::run_due_timers_until(self, document, deadline)
    }

    fn frames_pending(&self) -> bool {
        PageScripts::frames_pending(self)
    }

    fn set_hidden(&mut self, document: &mut Document, hidden: bool) {
        PageScripts::set_hidden(self, document, hidden);
    }

    fn set_viewport(&mut self, document: &mut Document, width: f64, height: f64, scale: f64) {
        PageScripts::set_viewport(self, document, width, height, scale);
    }

    fn dispatch_input(
        &mut self,
        document: &mut Document,
        target: NodeId,
        kind: &str,
        init: &str,
    ) -> bool {
        PageScripts::dispatch_input(self, document, target, kind, init)
    }

    fn automation_script(
        &mut self,
        document: &mut Document,
        source: &str,
        call: Option<(&str, &str)>,
        await_promise: bool,
    ) -> Result<String, String> {
        PageScripts::automation_script(self, document, source, call, await_promise)
    }

    fn take_image_requests(&mut self) -> Vec<NodeId> {
        self.state.take_image_requests()
    }

    fn set_color_scheme(&mut self, document: &mut Document, dark: bool) {
        if self.state.dark() == dark {
            return;
        }
        self.state.set_dark(dark);
        if self.seen == 0 {
            return;
        }
        let Self { host, state, .. } = self;
        let Some(host) = host.as_mut() else {
            return;
        };
        let outcome = crate::dom::loan(document, state, || {
            host.run_classic_script("__otlyraMediaChanged();", "<appearance>")
        });
        self.absorb_turn();
        if let Err(error) = outcome {
            self.failed += 1;
            tracing::error!(target: "page.script", %error, "a media query listener failed");
        }
    }

    fn take_canvas_frames(&mut self) -> Vec<(NodeId, otlyra_dom::Bitmap)> {
        self.state.take_canvas_frames()
    }

    fn pump_workers(&mut self, document: &mut Document) -> bool {
        let workers = self.state.drain_workers();
        let sockets = self.state.sockets.drain();
        let storage = self.state.drain_storage();
        if !workers && !sockets && !storage {
            return false;
        }
        let mut source = String::new();
        if workers {
            source.push_str("__otlyraWorkerDeliver();");
        }
        if sockets {
            source.push_str("__otlyraSocketDeliver();");
        }
        if storage {
            source.push_str("__otlyraStorageDeliver();");
        }
        let Self { host, state, .. } = self;
        let Some(host) = host.as_mut() else {
            return false;
        };
        let outcome = crate::dom::loan(document, state, || {
            host.run_classic_script(&source, "<worker>")
        });
        self.absorb_turn();
        if let Err(error) = outcome {
            self.failed += 1;
            tracing::error!(target: "page.script", %error, "a worker's message failed");
        }
        true
    }

    fn take_scroll_request(&mut self) -> Option<(f64, f64)> {
        self.state.take_scroll_request()
    }

    fn wants_wheel_events(&self) -> bool {
        self.host.is_some() && self.state.wants_wheel_events()
    }

    fn wants_geometry_updates(&self) -> bool {
        self.host.is_some() && self.state.wants_geometry()
    }

    fn wants_scroll_events(&self) -> bool {
        self.host.is_some() && self.state.wants_scroll_events()
    }

    fn take_focus_request(&mut self) -> Option<Option<NodeId>> {
        self.state.take_focus_request()
    }

    fn wants_pointer_moves(&self) -> bool {
        self.host.is_some() && self.state.wants_pointer_moves()
    }

    fn take_mutated(&mut self) -> bool {
        PageScripts::take_mutated(self)
    }

    fn take_navigation(&mut self) -> Option<crate::dom::Navigation> {
        PageScripts::take_navigation(self)
    }

    fn take_url_changes(&mut self) -> Vec<otlyra_html::UrlChange> {
        PageScripts::take_url_changes(self)
    }

    fn traverse_history(&mut self, document: &mut Document, delta: i32) -> bool {
        PageScripts::traverse_history(self, document, delta)
    }

    fn take_page_requests(&mut self) -> Vec<otlyra_html::PageRequest> {
        self.state.take_page_requests()
    }

    fn deliver_page_response(
        &mut self,
        document: &mut Document,
        id: u64,
        response: Result<otlyra_html::PageResponse, String>,
    ) {
        self.page_response_arrived(document, id, response);
    }

    fn run_frame(&mut self, document: &mut Document, timestamp: f64) -> usize {
        PageScripts::run_frame(self, document, timestamp)
    }

    fn run_frame_at(&mut self, document: &mut Document, timestamp: f64, at: Instant) -> usize {
        let timestamp = self
            .state
            .clock()
            .map_or(timestamp, |clock| clock.relative(at));
        PageScripts::run_frame(self, document, timestamp)
    }

    fn settle(&mut self, document: &mut Document, budget: Duration) -> usize {
        PageScripts::settle(self, document, budget)
    }

    fn run_external(&mut self, source: &str, element: NodeId, document: &mut Document) {
        PageScripts::run_external(self, source, element, document);
    }

    fn module_script(&mut self, element: NodeId, document: &mut Document) {
        self.add_module_script(element, document);
    }

    fn import_map(&mut self, element: NodeId, document: &mut Document) {
        self.add_import_map(element, document);
    }

    fn take_module_fetches(&mut self) -> Vec<String> {
        self.module_fetches()
    }

    fn deliver_module(
        &mut self,
        document: &mut Document,
        url: &str,
        response: Result<otlyra_html::ModuleResponse, String>,
    ) {
        self.module_arrived(document, url, response);
    }

    fn modules_pending(&self) -> bool {
        self.modules.pending()
    }

    fn reset(&mut self) {
        // A fresh isolate, because the document this one was scripting is being
        // thrown away. Reusing it would leave the second pass's scripts looking
        // at globals the first pass's set. The state goes with it — `build`
        // makes a new one, back to `readyState: "loading"`.
        //
        // And the wrappers too: they name nodes in the tree that is going,
        // and their roots belong to the isolate that is going.
        crate::dom::forget_wrappers();
        let hidden = self.state.hidden();
        let viewport = self.state.viewport();
        let clock = self.state.clock();
        let code_cache = self.code_cache.take();
        let indexed_db = self.state.indexed_db.take();
        *self = Self::build(self.document_url.clone(), self.console.clone());
        self.state.indexed_db = indexed_db;
        self.state.set_hidden(hidden);
        self.state.set_viewport(viewport);
        self.state.set_clock(clock);
        if let Some(code_cache) = code_cache {
            self.set_code_cache(code_cache);
        }
    }
}

/// `text` as a JavaScript string literal.
pub(crate) fn js_string(text: &str) -> String {
    let mut literal = String::with_capacity(text.len() + 2);
    literal.push('"');
    for character in text.chars() {
        match character {
            '"' => literal.push_str("\\\""),
            '\\' => literal.push_str("\\\\"),
            '\n' => literal.push_str("\\n"),
            '\r' => literal.push_str("\\r"),
            '\u{2028}' => literal.push_str("\\u2028"),
            '\u{2029}' => literal.push_str("\\u2029"),
            character if character.is_control() => {
                literal.push_str(&format!("\\u{:04x}", u32::from(character)));
            }
            character => literal.push(character),
        }
    }
    literal.push('"');
    literal
}
