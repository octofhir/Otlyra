//! Navigation's styled preview, deferred script queue and cancellation boundary.

use std::time::{Duration, Instant};

use otlyra_gfx::{SkiaPainter, peniko::Color, render_scrolled};
use otlyra_platform::{Key, LayerId, Modifiers, Painter, PlatformEvent, Viewport};

use super::{Browser, Readiness, frame::LAYER_PAGE, tests::on_content_stack};
use crate::fetcher::{Loaded, Loader};

const FIRST: &str = "https://early-render.test/first";
const STYLED: &str = "https://early-render.test/styled";
const CANCEL: &str = "https://early-render.test/cancel";
const PARSER: &str = "https://early-render.test/parser";
const MAIN_CSS: &str = "https://early-render.test/css/main.css";
const COLOR_CSS: &str = "https://early-render.test/css/parts/color.css";
const DEFER_ONE: &str = "https://early-render.test/one.js";
const DEFER_TWO: &str = "https://early-render.test/two.js";
const BROKEN: &str = "https://early-render.test/broken.js";
const AFTER: &str = "https://early-render.test/after.js";
const BACKGROUND_ONE: &str = "https://early-render.test/background-one";
const BACKGROUND_TWO: &str = "https://early-render.test/background-two";
const SHARED_BACKGROUND: &str = "https://early-render.test/shared.png";

const CSS_COLOR: [u8; 4] = [18, 104, 160, 255];
const DEFER_COLOR: [u8; 4] = [16, 133, 61, 255];
const UNSTYLED_COLOR: [u8; 4] = [191, 0, 0, 255];

struct Pages;

impl Loader for Pages {
    fn load(&self, url: &str) -> Result<Loaded, String> {
        let html = match url {
            FIRST => {
                r#"<!doctype html><style>body{margin:0}</style><input id="field">
                <script>
                document.addEventListener("keydown", () => {
                    document.documentElement.setAttribute("data-previous-realm", "called");
                });
                </script>"#
            }
            STYLED => {
                r#"<!doctype html><style>
                    body{margin:0} #probe{width:240px;height:160px;background:#bf0000}
                </style><link rel="stylesheet" href="/css/main.css">
                <script defer src="/one.js"></script><script defer src="/two.js"></script>
                <script>
                    const stages = ["inline:" + document.readyState];
                    function stage(name) {
                        stages.push(name + ":" + document.readyState);
                        document.documentElement.setAttribute("data-events", stages.join(","));
                    }
                    document.documentElement.setAttribute("data-events", stages.join(","));
                    document.addEventListener("DOMContentLoaded", () => stage("dcl"));
                    window.addEventListener("load", () => stage("load"));
                </script><body><div id="probe">Visible content</div>"#
            }
            CANCEL => {
                r#"<!doctype html><style>
                    body{margin:0} #probe{width:240px;height:160px;background:#bf0000}
                </style><link rel="stylesheet" href="/css/main.css">
                <script defer src="/one.js"></script>
                <script>
                    document.addEventListener("DOMContentLoaded", () => {
                        document.documentElement.setAttribute("data-events", "unexpected");
                    });
                </script>
                <body><div id="probe"><input id="field"></div>"#
            }
            PARSER => {
                r#"<!doctype html><body><p>prefix</p><script src="/broken.js"></script>
                <p id="suffix">suffix</p><script defer src="/after.js"></script>
                <script>
                    document.addEventListener("DOMContentLoaded", () => {
                        const root = document.documentElement;
                        const before = root.getAttribute("data-events");
                        root.setAttribute("data-events", before + ",dcl:" + document.readyState);
                    });
                    window.addEventListener("load", () => {
                        const root = document.documentElement;
                        const before = root.getAttribute("data-events");
                        root.setAttribute("data-events", before + ",load:" + document.readyState);
                    });
                </script>"#
            }
            BACKGROUND_ONE | BACKGROUND_TWO => {
                r#"<!doctype html><style>
                    body{margin:0} #probe{
                        width:240px;height:160px;background-color:#bf0000;
                        background-image:url('/shared.png');
                        background-size:100% 100%;background-repeat:no-repeat;
                    }
                </style><body><div id="probe"></div>"#
            }
            _ => return Err(format!("unexpected request: {url}")),
        };
        Ok(response(url, "text/html", html))
    }
}

fn response(url: &str, content_type: &str, body: &str) -> Loaded {
    Loaded {
        content_type: Some(content_type.to_owned()),
        bytes: body.as_bytes().to_vec(),
        charset: Some("utf-8".to_owned()),
        final_url: url.to_owned(),
        status: Some(200),
        ..Default::default()
    }
}

fn gated_browser() -> Browser {
    let mut browser = Browser::new(Pages);
    // Keep the frame deadline outside the bounded test poll so host load
    // cannot turn the explicit acknowledgement assertions into timeouts.
    browser.set_early_render_timeout(Duration::from_secs(30));
    browser.hold_requests(Some(Box::new(|url| {
        url.ends_with(".css") || url.ends_with(".js")
    })));
    browser
}

fn until<T>(
    browser: &mut Browser,
    what: &str,
    mut observe: impl FnMut(&Browser) -> Option<T>,
) -> T {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        browser.pump();
        if let Some(result) = observe(browser) {
            return result;
        }
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        // No resource relies on how long this waits: the gate chooses which
        // reply becomes available, and this only yields to the fetch thread.
        std::thread::sleep(Duration::from_millis(1));
    }
}

fn held(browser: &mut Browser, url: &str) -> u64 {
    until(browser, url, |browser| {
        browser
            .held()
            .iter()
            .find(|request| request.url == url)
            .map(|request| request.id)
    })
}

fn fulfil(browser: &mut Browser, url: &str, kind: &str, body: &str) {
    let id = held(browser, url);
    assert!(browser.fulfil_request(id, response(url, kind, body)));
    browser.pump();
}

fn settle(browser: &mut Browser) {
    until(browser, "complete", |browser| {
        (browser.readiness(browser.active()) == Readiness::Complete).then_some(())
    });
}

fn document_attr<'a>(browser: &'a Browser, name: &str) -> Option<&'a str> {
    let doc = browser.active_page()?.document();
    doc.attr(doc.first_element_child(doc.root())?, name)
}

fn page_pixel(browser: &mut Browser) -> [u8; 4] {
    let viewport = Viewport::new(360, 260, 1.0);
    let frame = browser.compose_content_scene(viewport);
    let layer = frame
        .layers
        .iter()
        .find(|layer| layer.id == LayerId(LAYER_PAGE))
        .unwrap();
    let mut raster = SkiaPainter::new_raster(viewport.width, viewport.height).unwrap();
    raster.clear(layer.background.unwrap_or(Color::WHITE));
    render_scrolled(&layer.list, &mut raster, &layer.offsets);
    // Inside the probe but outside its text, below the toolbar even when it
    // remains visible. Palette-independent solid CSS colours, no glyph raster.
    let index = (126 * viewport.width as usize + 100) * 4;
    raster.read_rgba8().unwrap()[index..index + 4]
        .try_into()
        .unwrap()
}

fn release_styles(browser: &mut Browser) {
    fulfil(browser, MAIN_CSS, "text/css", "@import 'parts/color.css';");
    let _ = held(browser, COLOR_CSS);
    assert!(
        browser.blocked_on_style(browser.active()),
        "the linked sheet arrived but its import is still outstanding",
    );
    let pixel = page_pixel(browser);
    assert_ne!(pixel, CSS_COLOR, "the import has not arrived");
    assert_ne!(
        pixel, UNSTYLED_COLOR,
        "an outstanding import keeps unstyled content off screen"
    );
    fulfil(
        browser,
        COLOR_CSS,
        "text/css",
        "#probe { background: #1268a0; }",
    );
}

fn press_key_in_field(browser: &mut Browser) {
    // Whitespace-free bodies put the text field just inside the page's inset.
    browser.on_event(PlatformEvent::PointerMoved {
        x: 16.0,
        y: crate::ui::UI_HEIGHT + 10.0,
    });
    browser.on_event(PlatformEvent::PointerPressed { clicks: 1 });
    browser.on_event(PlatformEvent::PointerReleased);
    browser.on_event(PlatformEvent::KeyPressed {
        key: Key::Character('x'),
        modifiers: Modifiers::default(),
    });
}

#[test]
fn first_styled_pixels_precede_defer_and_the_ack_preserves_script_order() {
    on_content_stack(|| {
        let mut browser = gated_browser();
        browser.set_early_render_allowed(true);
        browser.navigate(STYLED);
        let _ = held(&mut browser, MAIN_CSS);
        assert!(browser.blocked_on_style(browser.active()));
        assert_ne!(page_pixel(&mut browser), UNSTYLED_COLOR);
        release_styles(&mut browser);

        // A genuine paint while defer is still on the wire, not a document
        // count, a new tab title or the loading chrome.
        assert!(!browser.blocked_on_style(browser.active()));
        assert_eq!(page_pixel(&mut browser), CSS_COLOR);
        assert_eq!(
            document_attr(&browser, "data-events"),
            Some("inline:loading")
        );

        // Deliver in reverse order. Having all bytes still does not let the
        // content owner run defer ahead of this navigation's presented frame.
        fulfil(
            &mut browser,
            DEFER_TWO,
            "text/javascript",
            r##"stage("two");
                const late = document.createElement("style");
                late.textContent = "#probe { background: #10853d; }";
                document.head.appendChild(late);"##,
        );
        fulfil(&mut browser, DEFER_ONE, "text/javascript", "stage('one');");
        assert_eq!(
            document_attr(&browser, "data-events"),
            Some("inline:loading")
        );
        assert_ne!(browser.readiness(browser.active()), Readiness::Complete);
        assert_eq!(page_pixel(&mut browser), CSS_COLOR);
        let (tab, token) = browser
            .early_render_token()
            .expect("the styled frame has a token");
        browser.ack_early_render(tab, token.wrapping_add(1));
        browser.pump();
        assert_eq!(
            document_attr(&browser, "data-events"),
            Some("inline:loading")
        );

        browser.ack_early_render(tab, token);
        settle(&mut browser);
        assert_eq!(
            document_attr(&browser, "data-events"),
            Some("inline:loading,one:interactive,two:interactive,dcl:interactive,load:complete"),
        );
        assert_eq!(
            page_pixel(&mut browser),
            DEFER_COLOR,
            "defer's new stylesheet reached the painter"
        );
    });
}

#[test]
fn stop_after_styled_preview_cancels_the_script_and_never_uses_the_previous_realm() {
    on_content_stack(|| {
        let mut browser = gated_browser();
        browser.set_early_render_allowed(false);
        browser.navigate(FIRST);
        settle(&mut browser);
        let _ = page_pixel(&mut browser);
        press_key_in_field(&mut browser);
        assert_eq!(
            document_attr(&browser, "data-previous-realm"),
            Some("called")
        );

        browser.set_early_render_allowed(true);
        browser.navigate(CANCEL);
        release_styles(&mut browser);
        fulfil(
            &mut browser,
            DEFER_ONE,
            "text/javascript",
            r#"document.documentElement.setAttribute("data-defer", "unexpected");"#,
        );
        assert_eq!(page_pixel(&mut browser), CSS_COLOR);
        let (tab, token) = browser
            .early_render_token()
            .expect("the cancelled navigation had a frame");
        assert_eq!(document_attr(&browser, "data-defer"), None);

        browser.stop();
        browser.ack_early_render(tab, token);
        browser.pump();
        assert_eq!(browser.readiness(browser.active()), Readiness::Complete);
        assert_eq!(
            page_pixel(&mut browser),
            CSS_COLOR,
            "Stop kept the styled DOM on screen"
        );
        press_key_in_field(&mut browser);
        assert_eq!(document_attr(&browser, "data-defer"), None);
        assert_eq!(document_attr(&browser, "data-events"), None);
        assert_eq!(document_attr(&browser, "data-previous-realm"), None);
    });
}

#[test]
fn a_failed_parser_blocker_keeps_the_suffix_and_adopts_defer_found_after_it() {
    on_content_stack(|| {
        let mut browser = gated_browser();
        browser.set_early_render_allowed(false);
        browser.navigate(PARSER);
        let failed = held(&mut browser, BROKEN);
        let deferred = held(&mut browser, AFTER);
        assert!(browser.fail_request(failed, "controlled parser-blocking request failed"));
        until(
            &mut browser,
            "the DOM suffix after the failed blocker",
            |browser| {
                let doc = browser.active_page()?.document();
                let mut work = vec![doc.root()];
                while let Some(node) = work.pop() {
                    if doc.attr(node, "id") == Some("suffix") {
                        return Some(());
                    }
                    work.extend(doc.children(node));
                }
                None
            },
        );
        assert!(browser.fulfil_request(
            deferred,
            response(
                AFTER,
                "text/javascript",
                r#"document.documentElement.setAttribute("data-events",
                    document.getElementById("suffix").textContent + ":" + document.readyState);"#,
            ),
        ));
        settle(&mut browser);
        assert!(
            !browser
                .held()
                .iter()
                .any(|request| request.url == AFTER || request.url == BROKEN),
            "the parser neither refetched the known failure nor duplicated defer",
        );
        assert_eq!(
            document_attr(&browser, "data-events"),
            Some("suffix:interactive,dcl:interactive,load:complete")
        );
    });
}

#[test]
fn separate_documents_each_adopt_a_shared_css_background() {
    on_content_stack(|| {
        let mut browser = Browser::new(Pages);
        browser.hold_requests(Some(Box::new(|url| url == SHARED_BACKGROUND)));
        browser.navigate(BACKGROUND_ONE);
        settle(&mut browser);
        assert_eq!(page_pixel(&mut browser), UNSTYLED_COLOR);
        let id = held(&mut browser, SHARED_BACKGROUND);
        let mut bytes = Vec::new();
        {
            let mut encoder = png::Encoder::new(&mut bytes, 1, 1);
            encoder.set_color(png::ColorType::Rgba);
            let mut image = encoder.write_header().unwrap();
            image.write_image_data(&CSS_COLOR).unwrap();
        }
        assert!(browser.fulfil_request(
            id,
            Loaded {
                bytes,
                content_type: Some("image/png".to_owned()),
                final_url: SHARED_BACKGROUND.to_owned(),
                status: Some(200),
                ..Default::default()
            },
        ));
        assert_eq!(page_pixel(&mut browser), CSS_COLOR);

        let second = browser.open_tab();
        browser.select_tab(browser.tab_index(second).unwrap());
        browser.navigate(BACKGROUND_TWO);
        settle(&mut browser);
        // The first pass finds the CSS reference; the second draws the image
        // adopted from the decoded cache rather than another network request.
        let _ = page_pixel(&mut browser);
        assert_eq!(page_pixel(&mut browser), CSS_COLOR);
        assert!(
            !browser
                .held()
                .iter()
                .any(|request| request.url == SHARED_BACKGROUND)
        );

        browser.select_tab(0);
        assert_eq!(page_pixel(&mut browser), CSS_COLOR);
    });
}
