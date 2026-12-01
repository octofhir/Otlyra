use super::*;

fn retained_window(viewport: Viewport) -> WindowBrowser {
    let mut window = WindowBrowser::spawn(viewport, false, |_| {
        let mut browser = Browser::with_fetcher_and_text(
            Fetcher::spawn(Pages),
            Default::default(),
            TextEngine::isolated(),
        );
        browser.navigate("https://first-frame.test/");
        browser
    })
    .unwrap();
    window.text = TextEngine::isolated();
    window
}

fn offer(window: &mut WindowBrowser, document: u64) -> (TabId, u64) {
    let tab = window.tabs[window.active].id;
    window.snapshot.early_render = Some(EarlyRenderMarker {
        tab,
        document,
        serial: window.snapshot.serial,
    });
    (tab, document)
}

fn submitted_offer(window: &WindowBrowser) -> Option<(TabId, u64)> {
    window
        .composed_content
        .as_ref()
        .and_then(|frame| frame.early_render)
        .map(EarlyRenderMarker::identity)
}

#[test]
fn only_a_presented_page_at_the_published_viewport_acknowledges_the_offer() {
    let viewport = Viewport::new(900, 640, 1.0);
    let mut window = retained_window(viewport);
    ready(&mut window);
    let _resume = pause_owner(&window);
    window.receive();
    let identity = offer(&mut window, 47);

    window.compose(Viewport::new(1800, 1280, 2.0)).unwrap();
    assert_eq!(submitted_offer(&window), None);
    window.frame_complete(true);
    assert_eq!(window.last_early_render_ack, None);

    window.compose(viewport).unwrap();
    assert_eq!(submitted_offer(&window), Some(identity));
    window.frame_complete(false);
    assert_eq!(window.last_early_render_ack, None);

    window.compose(viewport).unwrap();
    window.frame_complete(true);
    assert_eq!(window.last_early_render_ack, Some(identity));

    window.compose(viewport).unwrap();
    assert_eq!(submitted_offer(&window), None);
}

#[test]
fn hiding_or_replacing_a_navigation_revokes_an_in_flight_offer() {
    let viewport = Viewport::new(900, 640, 1.0);
    let mut window = retained_window(viewport);
    ready(&mut window);
    let _resume = pause_owner(&window);
    window.receive();
    offer(&mut window, 47);
    window.compose(viewport).unwrap();

    window.on_event(PlatformEvent::VisibilityChanged(false));
    window.on_event(PlatformEvent::VisibilityChanged(true));
    window.frame_complete(true);
    assert_eq!(window.last_early_render_ack, None);

    offer(&mut window, 48);
    window.compose(viewport).unwrap();
    window.apply(UiAction::Navigate("https://replacement.test/".into()));
    window.frame_complete(true);
    assert_eq!(window.last_early_render_ack, None);
    let fallback = window.compose(viewport).unwrap();
    assert!(
        fallback
            .layers
            .iter()
            .any(|layer| layer.id == LayerId(LAYER_PLACEHOLDER))
    );
    assert_eq!(submitted_offer(&window), None);
}

#[test]
fn a_new_publication_does_not_inherit_the_replaced_scene_offer() {
    let viewport = Viewport::new(900, 640, 1.0);
    let mut window = retained_window(viewport);
    ready(&mut window);
    let _resume = pause_owner(&window);
    window.receive();
    let (tab, _) = offer(&mut window, 47);
    window.compose(viewport).unwrap();

    let (_, scene) = window.scenes.remove(&tab).unwrap();
    window.mailbox.lock().unwrap().latest = Some(Snapshot {
        scene: Some(scene),
        early_render: None,
        full_damage: false,
        metadata: Arc::clone(&window.snapshot.metadata),
    });
    window.receive();
    window.frame_complete(true);
    assert_eq!(window.last_early_render_ack, None);

    window.compose(viewport).unwrap();
    assert_eq!(submitted_offer(&window), None);
}

struct DeferredScript;

impl Loader for DeferredScript {
    fn load(&self, url: &str) -> Result<Loaded, String> {
        let (body, content_type) = if url.ends_with("/app.js") {
            (
                "document.getElementById('state').setAttribute('value', 'After script');",
                "text/javascript",
            )
        } else {
            (
                r#"<!doctype html><title>First frame</title><body style="background: white">
                <input id="state" value="Before script"><script defer src="/app.js"></script>"#,
                "text/html",
            )
        };
        Ok(Loaded {
            bytes: body.as_bytes().to_vec(),
            content_type: Some(content_type.into()),
            final_url: url.into(),
            ..Default::default()
        })
    }
}

fn scripted_window(viewport: Viewport, timeout: Duration) -> WindowBrowser {
    let mut window = WindowBrowser::spawn_native(viewport, true, None, move |_| {
        let mut browser = Browser::with_fetcher_and_text(
            Fetcher::spawn(DeferredScript),
            Default::default(),
            TextEngine::isolated(),
        );
        browser.set_early_render_timeout(timeout);
        browser
    })
    .unwrap();
    window.text = TextEngine::isolated();
    window.on_event(PlatformEvent::SurfaceReady(viewport));
    window.on_event(PlatformEvent::VisibilityChanged(true));
    window.apply(UiAction::Navigate("https://first-frame.test/".into()));
    window
}

fn wait_for_deferred_script(window: &mut WindowBrowser) {
    wait(window, |window| {
        window
            .snapshot
            .document
            .nodes
            .iter()
            .any(|(_, node)| node.value() == Some("After script"))
    });
}

#[test]
fn a_native_owner_publishes_the_styled_frame_and_accepts_presentation() {
    let viewport = Viewport::new(900, 640, 1.0);
    // The test helper waits at most five seconds. The script can only run in
    // time if the owner received the acknowledgment, not its fallback timer.
    let mut window = scripted_window(viewport, Duration::from_secs(10));
    wait(&mut window, |window| window.snapshot.early_render.is_some());
    let offer = window.snapshot.early_render.unwrap().identity();
    assert!(window.tabs[window.active].loading);
    assert!(
        window
            .compose(viewport)
            .unwrap()
            .layers
            .iter()
            .any(is_early_render_page_layer)
    );
    window.frame_complete(true);
    assert_eq!(window.last_early_render_ack, Some(offer));
    wait_for_deferred_script(&mut window);
}

#[test]
fn the_native_owner_does_not_wait_indefinitely_without_a_present_report() {
    let viewport = Viewport::new(900, 640, 1.0);
    let mut window = scripted_window(viewport, Duration::from_secs(1));
    wait(&mut window, |window| window.snapshot.early_render.is_some());
    wait_for_deferred_script(&mut window);
    assert_eq!(window.last_early_render_ack, None);
}
