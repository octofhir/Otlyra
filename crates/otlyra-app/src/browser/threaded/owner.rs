//! Content execution, publication, and native service replies.

use super::*;

pub(super) struct ContentClipboard {
    pub(super) state: Rc<RefCell<ClipboardState>>,
    pub(super) requests: mpsc::Sender<NativeRequest>,
}

#[derive(Default)]
pub(super) struct ClipboardState {
    text: Option<String>,
    revision: u64,
    acknowledged: u64,
    serial: u64,
}

impl Clipboard for ContentClipboard {
    fn read(&mut self) -> Option<String> {
        self.state.borrow().text.clone()
    }
    fn write(&mut self, text: String) {
        let mut state = self.state.borrow_mut();
        state.text = Some(text.clone());
        state.revision += 1;
        let _ = self.requests.send(NativeRequest::Clipboard {
            text,
            revision: state.revision,
            serial: state.serial,
        });
    }
}

impl Snapshot {
    fn capture(
        browser: &mut Browser,
        viewport: Viewport,
        serial: u64,
        cache: &mut MetadataCache,
    ) -> Self {
        let (scene, early_render) = if browser.window_visible {
            let mut scene = browser.compose_content_scene(viewport);
            let early_render = browser
                .early_render_token()
                .filter(|_| scene.layers.iter().any(is_early_render_page_layer))
                .map(|(tab, document)| EarlyRenderMarker {
                    tab,
                    document,
                    serial,
                });
            browser.update_find();
            scene
                .layers
                .retain(|layer| layer.id != LayerId(LAYER_CHROME));
            cache.deferred = false;
            (Some(scene), early_render)
        } else {
            // Loading and timers still progress, but their visual invalidations
            // remain on the page until a visible frame or geometry-bound input.
            if browser.pump() {
                browser.accessibility_dirty = true;
            }
            cache.deferred = true;
            (None, None)
        };
        let tab = &browser.tabs[browser.active];
        let context = ContentContext {
            navigation: tab.navigation,
            system: tab.system,
        };
        let context_changed = cache.tab != Some((tab.id, context));
        if browser.window_visible && (browser.accessibility_dirty || context_changed) {
            let document = browser.world.page(tab.id).map_or_else(
                || crate::a11y::empty_tree(&tab.title),
                |page| crate::a11y::tree_for(page, &tab.title),
            );
            if context_changed || document != *cache.document {
                cache.document = Arc::new(document);
            }
            browser.accessibility_dirty = false;
        } else if context_changed {
            // Never describe a retired document using the last laid-out tree.
            cache.document = Arc::new(crate::a11y::empty_tree(&tab.title));
            browser.accessibility_dirty = true;
        }
        cache.tab = Some((tab.id, context));
        if browser.window_visible {
            let (focused, described) = match tab.system {
                Some(SystemPage::Settings) => {
                    (browser.settings.focused(), browser.settings.describe())
                }
                Some(SystemPage::History) => (
                    browser.history_page.focused(),
                    browser.history_page.describe(),
                ),
                Some(SystemPage::Downloads) => (
                    browser.downloads_page.focused(),
                    browser.downloads_page.describe(),
                ),
                Some(SystemPage::Bookmarks) => (
                    browser.bookmarks_page.focused(),
                    browser.bookmarks_page.describe(),
                ),
                Some(SystemPage::Cookies) => (
                    browser.cookies_page.focused(),
                    browser.cookies_page.describe(),
                ),
                Some(SystemPage::About | SystemPage::Automation) => {
                    (browser.about.focused(), browser.about.describe())
                }
                _ => (None, Vec::new()),
            };
            cache.focused = focused;
            if *cache.described != described {
                cache.described = Arc::new(described);
            }
        } else if context_changed {
            cache.focused = None;
            cache.described = Arc::new(Vec::new());
        }
        let revision = (browser.bookmarks.revision(), browser.history.revision());
        if cache.revision != Some(revision) {
            cache.suggestions = Arc::new(
                browser
                    .bookmarks
                    .bookmarks()
                    .map(|entry| Suggestion {
                        title: entry.title.clone(),
                        url: entry.url.clone(),
                        kept: true,
                    })
                    .chain(browser.history.visits().map(|entry| Suggestion {
                        title: entry.title.clone(),
                        url: entry.url.clone(),
                        kept: false,
                    }))
                    .collect(),
            );
            cache.revision = Some(revision);
        }
        if cache.tabs.len() != browser.tabs.len()
            || !cache
                .tabs
                .iter()
                .zip(&browser.tabs)
                .all(|(previous, tab)| previous.matches(tab, browser.world.loading(tab.id)))
        {
            cache.tabs = Arc::new(
                browser
                    .tabs
                    .iter()
                    .map(|tab| WindowTab::from_tab(tab, browser.world.loading(tab.id)))
                    .collect(),
            );
            if !labels_match(&cache.labels, &cache.tabs) {
                cache.labels = tab_labels(&cache.tabs);
            }
        }
        Self {
            scene,
            early_render,
            full_damage: false,
            metadata: Arc::new(SnapshotMetadata {
                serial,
                tabs: Arc::clone(&cache.tabs),
                groups: Arc::clone(&browser.tab_groups),
                active: browser.active,
                window_visible: browser.window_visible,
                labels: Arc::clone(&cache.labels),
                viewport,
                cursor: browser.cursor,
                chrome_focused: browser.keyboard_surface == SURFACE_CHROME,
                content_chrome: browser.keyboard_surface == SURFACE_SYSTEM
                    || browser.keyboard_surface == super::super::SURFACE_INSPECTOR,
                find_wants_keyboard: browser.ui.find_wants_keyboard(),
                picking: browser.inspector.picking,
                address_focused: browser.ui.address_focused()
                    || browser.ui.address_wants_keyboard(),
                find: browser
                    .ui
                    .finding()
                    .then(|| browser.ui.find.text().to_owned()),
                find_status: browser.ui.find_status,
                bookmark: browser.ui.bookmark,
                zoom: browser.zoom,
                theme: browser.theme.clone(),
                appearance: browser.window_appearance(),
                next: browser.frame_request(false),
                work: browser.work_counters(),
                document: Arc::clone(&cache.document),
                described: Arc::clone(&cache.described),
                focused: (browser.keyboard_surface == SURFACE_SYSTEM)
                    .then_some(cache.focused)
                    .flatten(),
                suggestions: Arc::clone(&cache.suggestions),
                context: browser.ui.context_menu(),
            }),
        }
    }
}

impl SnapshotMetadata {
    fn unchanged_hidden(&self, previous: &Self) -> bool {
        // Labels are derived entirely from tabs; semantics use retained handles.
        self.context == previous.context
            && self.serial == previous.serial
            && self.tabs == previous.tabs
            && Arc::ptr_eq(&self.groups, &previous.groups)
            && self.active == previous.active
            && self.window_visible == previous.window_visible
            && self.viewport == previous.viewport
            && self.cursor == previous.cursor
            && self.chrome_focused == previous.chrome_focused
            && self.content_chrome == previous.content_chrome
            && self.find_wants_keyboard == previous.find_wants_keyboard
            && self.picking == previous.picking
            && self.address_focused == previous.address_focused
            && self.find == previous.find
            && self.find_status == previous.find_status
            && self.bookmark == previous.bookmark
            && self.zoom == previous.zoom
            && self.theme == previous.theme
            && self.appearance == previous.appearance
            && self.work == previous.work
            && self.focused == previous.focused
            && Arc::ptr_eq(&self.document, &previous.document)
            && Arc::ptr_eq(&self.described, &previous.described)
            && Arc::ptr_eq(&self.suggestions, &previous.suggestions)
        // `next` belongs to content's scheduler. Native hidden windows request
        // no frame, so changing a timer deadline does not need a UI publication.
    }
}

struct MetadataCache {
    tab: Option<(TabId, ContentContext)>,
    tabs: Arc<Vec<WindowTab>>,
    labels: Arc<[TabLabel]>,
    document: Arc<accesskit::TreeUpdate>,
    revision: Option<(u64, u64)>,
    suggestions: Arc<Vec<Suggestion>>,
    described: Arc<Vec<Described>>,
    focused: Option<FocusId>,
    deferred: bool,
    last_hidden: Option<Arc<SnapshotMetadata>>,
}

/// Keep input ordered while the native loop creates its window. Waiting is
/// confined to content's owner, after its metadata handoff to native chrome.
pub(super) fn await_surface(
    receiver: &mpsc::Receiver<Command>,
) -> Option<(Viewport, VecDeque<Command>)> {
    let mut queued = VecDeque::new();
    loop {
        match receiver.recv().ok()? {
            Command::SurfaceReady(viewport) => return Some((viewport, queued)),
            Command::Shutdown => return None,
            command => queued.push_back(command),
        }
    }
}

pub(super) fn content_loop(
    mut browser: Browser,
    receiver: mpsc::Receiver<Command>,
    mailbox: Arc<Mutex<Mailbox>>,
    clipboard_state: Rc<RefCell<ClipboardState>>,
    mut viewport: Viewport,
    mut queued: VecDeque<Command>,
    native_surface: bool,
) {
    let mut serial = 0;
    let mut cache = MetadataCache {
        tab: None,
        tabs: Arc::default(),
        labels: Arc::default(),
        document: Arc::new(crate::a11y::empty_tree("")),
        revision: None,
        suggestions: Arc::new(Vec::new()),
        described: Arc::new(Vec::new()),
        focused: None,
        deferred: false,
        last_hidden: None,
    };
    let mut first = true;
    let mut published = None;
    'content: loop {
        let next = if queued.is_empty() {
            let mut snapshot = Snapshot::capture(&mut browser, viewport, serial, &mut cache);
            let context = (snapshot.tabs[snapshot.active].id, snapshot.viewport);
            if let Some(scene) = &mut snapshot.scene {
                if published != Some(context) {
                    full_damage(scene);
                    snapshot.full_damage = true;
                }
                published = Some(context);
            } else {
                // Hidden metadata can replace an unconsumed scene. Conservatively
                // invalidate the first resumed scene, including that lost damage.
                published = None;
            }
            let next = snapshot.next;
            let publish = snapshot.window_visible
                || cache
                    .last_hidden
                    .as_ref()
                    .is_none_or(|previous| !snapshot.metadata.unchanged_hidden(previous));
            if snapshot.window_visible {
                cache.last_hidden = None;
            } else if publish {
                cache.last_hidden = Some(Arc::clone(&snapshot.metadata));
            }
            if publish {
                let (previous, waker) = {
                    let mut mailbox = mailbox.lock().unwrap();
                    if first && snapshot.scene.is_some() {
                        if let Some(trace) = &mailbox.startup {
                            trace.mark("first_content_scene_ready");
                        }
                        first = false;
                    }
                    if let Some(previous) = &mailbox.latest
                        && let Some(scene) = &mut snapshot.scene
                        && let Some(previous_scene) = &previous.scene
                    {
                        if previous.tabs[previous.active].id == context.0
                            && previous.viewport == context.1
                        {
                            if previous.full_damage || snapshot.full_damage {
                                full_damage(scene);
                                snapshot.full_damage = true;
                            } else {
                                accumulate_damage(previous_scene, scene);
                            }
                        } else {
                            full_damage(scene);
                            snapshot.full_damage = true;
                        }
                    }
                    let previous = mailbox.latest.replace(snapshot);
                    (previous, mailbox.waker.clone())
                };
                drop(previous);
                if let Some(waker) = waker {
                    waker.wake();
                }
            }
            next
        } else {
            // Apply the finite pre-surface prefix (appearance, visibility and
            // input) before any initial script or scene can observe the world.
            FrameRequest::None
        };
        let command = if let Some(command) = queued.pop_front() {
            command
        } else {
            match next {
                FrameRequest::At(at) => {
                    match receiver.recv_timeout(at.saturating_duration_since(Instant::now())) {
                        Ok(command) => command,
                        Err(mpsc::RecvTimeoutError::Timeout) => Command::Wake,
                        Err(mpsc::RecvTimeoutError::Disconnected) => break,
                    }
                }
                _ => match receiver.recv() {
                    Ok(command) => command,
                    Err(_) => break,
                },
            }
        };
        // Limit input batching so a stream of pointer events cannot indefinitely
        // postpone a content result. This preserves ordered keys/navigation.
        for command in std::iter::once(command)
            .chain(std::iter::from_fn(|| queued.pop_front()))
            .chain(receiver.try_iter())
            .take(64)
        {
            let command = match command {
                Command::Pointer(slot) => match slot.lock().unwrap().take() {
                    Some(input) => Command::Input(input),
                    None => continue,
                },
                command => command,
            };
            match command {
                Command::Pointer(_) => unreachable!("pointer slot was expanded"),
                Command::SaveDownload { id, path } => {
                    if let Some(bytes) = browser
                        .downloads
                        .get(id)
                        .map(crate::downloads::Download::payload)
                    {
                        browser.start_save(id, crate::downloads::Destination::Exact(path), bytes);
                    }
                }
                Command::DownloadDirectory(path) => {
                    browser
                        .settings
                        .settings
                        .apply(crate::settings::Action::SetDownloadDirectory(
                            path.to_string_lossy().into_owned(),
                        ));
                    browser.save_preferences();
                }
                Command::Shutdown => break 'content,
                Command::Visibility(visible) => {
                    browser.set_early_render_allowed(native_surface && visible);
                    browser.on_event(PlatformEvent::VisibilityChanged(visible));
                }
                Command::EarlyRenderPresented { tab, document } => {
                    if native_surface {
                        browser.ack_early_render(tab, document);
                    }
                }
                Command::Wake => {
                    mailbox.lock().unwrap().wake_pending = false;
                }
                Command::ClipboardWritten(revision) => {
                    clipboard_state.borrow_mut().acknowledged = revision;
                }
                #[cfg(test)]
                Command::Task(task) => task(&mut browser),
                Command::Frame => {
                    {
                        let mut mailbox = mailbox.lock().unwrap();
                        viewport = mailbox.viewport;
                        mailbox.frame_pending = false;
                    }
                    browser.handle_event(PlatformEvent::Resized(viewport));
                }
                Command::SurfaceReady(actual) => {
                    viewport = actual;
                    browser.handle_event(PlatformEvent::Resized(viewport));
                }
                Command::Input(input) => {
                    let Input {
                        serial: received,
                        tab,
                        context,
                        intent,
                        chrome,
                        action,
                        event,
                        position,
                        clipboard,
                        system_index,
                    } = *input;
                    serial = received;
                    if context.is_some_and(|expected| {
                        browser
                            .tab_index(tab)
                            .is_none_or(|index| !expected.matches(&browser.tabs[index]))
                    }) {
                        continue;
                    }
                    if let Some(intent) = &intent {
                        intent.apply(&mut browser);
                    } else if browser.active_id() != tab {
                        let Some(index) = browser.tab_index(tab) else {
                            continue;
                        };
                        browser.select_tab(index);
                    }
                    if cache.deferred && context.is_some() {
                        // Restore and input may share a command batch. Hit tests,
                        // focus traversal and accessibility actions need current
                        // layout even before the next visible publication.
                        browser.compose_content_scene(viewport);
                        cache.deferred = false;
                    }
                    {
                        let mut state = clipboard_state.borrow_mut();
                        state.serial = serial;
                        if let Some(text) = clipboard
                            && state.revision <= state.acknowledged
                        {
                            state.text = text;
                        }
                    }
                    if let Some(chrome) = chrome {
                        if !chrome.context_open {
                            browser.ui.dismiss_context_menu();
                            if !matches!(action, UiAction::Context(_)) {
                                browser.context_target = None;
                            }
                        }
                        if chrome.focused {
                            browser.activate_surface(SURFACE_CHROME);
                            browser.ui.focus_address();
                        }
                        browser.ui.address = chrome.address;
                        match chrome.find {
                            Some(query) => browser.ui.restore_find(&query),
                            None => browser.ui.close_find(),
                        }
                        if browser.window_visible {
                            browser.update_find();
                        }
                    }
                    match action {
                        UiAction::NewTab
                        | UiAction::CloseTab(_)
                        | UiAction::SelectTab(_)
                        | UiAction::CloseTabId(_)
                        | UiAction::SelectTabId(_)
                        | UiAction::MoveTab { .. }
                        | UiAction::SetTabPinned(..)
                        | UiAction::CreateTabGroup(_)
                        | UiAction::RenameTabGroup(..)
                        | UiAction::MoveTabToGroup(..)
                        | UiAction::SetTabGroupCollapsed(..)
                        | UiAction::SetTabBranchCollapsed(..)
                        | UiAction::RemoveTabGroup(_) => {}
                        UiAction::NavigateInNewTab(url) => browser.navigate(&url),
                        UiAction::OpenPage(page) => browser.open_system(page),
                        action => browser.apply(action),
                    }
                    if let Some(mut event) = event {
                        if let Some(position) = position {
                            browser.pointer = position;
                        }
                        if let (Some(index), PlatformEvent::AccessibilityRequest { node, .. }) =
                            (system_index, &mut event)
                        {
                            *node =
                                crate::a11y::described_node(browser.ui.describe().len() + index);
                        }
                        browser.handle_event(event);
                    }
                }
                Command::Files {
                    tab,
                    navigation,
                    request,
                    paths,
                } => {
                    if let Some(index) = browser.tab_index(tab)
                        && browser.tabs[index].navigation == navigation
                        && !paths.is_empty()
                    {
                        let files = super::super::input::read_chosen_files(paths);
                        if let Some(page) = browser.world.page_mut(tab) {
                            page.set_files(request.node, files);
                            browser.accessibility_dirty = true;
                        }
                    }
                }
            }
        }
    }
    browser.shutdown_content_services();
}
