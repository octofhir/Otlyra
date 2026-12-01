//! Stylesheet requests made while parsing, and their final owners in the cascade.

use std::sync::Arc;
use std::time::{Duration, Instant};

use otlyra_gfx::{SkiaPainter, peniko::Color, render_scrolled};
use otlyra_platform::{LayerId, Viewport};

use super::{Browser, Readiness, frame::LAYER_PAGE, tests::on_content_stack};
use crate::fetcher::{Loaded, Loader, ResourceKind};

const EARLY: &str = "https://css-discovery.test/early";
const SHARED: &str = "https://css-discovery.test/shared";
const LINK_AND_IMPORT: &str = "https://css-discovery.test/link-and-import";
const MUTATED: &str = "https://css-discovery.test/mutated";
const NEXT: &str = "https://css-discovery.test/next";
const SHEET: &str = "https://css-discovery.test/sheet.css";
const BLOCKER: &str = "https://css-discovery.test/blocker.js";
const ORIGINAL: &str = "https://css-discovery.test/current/original.css";
const REMOVED: &str = "https://css-discovery.test/current/removed.css";
const REPLACEMENT: &str = "https://css-discovery.test/current/replacement.css";
const GREEN: &str = "#probe { background: #10853d }";
const BLUE: &str = "#probe { background: #1268a0 }";
const STALE: &str = "#probe { background: #ff00ff !important }";

struct Pages;

impl Loader for Pages {
    fn load(&self, url: &str) -> Result<Loaded, String> {
        let markup = match url {
            EARLY => {
                r#"<link rel="stylesheet" href="sheet.css">
                <script>
                    localStorage.setItem('inline-marker', 'done');
                    document.documentElement.setAttribute('data-inline', 'done');
                </script>"#
            }
            SHARED => {
                r#"<link rel="stylesheet" href="/sheet.css" media="print">
                <script src="/blocker.js"></script>
                <link rel="stylesheet" href="./sheet.css" media="screen">"#
            }
            LINK_AND_IMPORT => {
                r#"<link rel="stylesheet" href="/sheet.css#link" media="print">
                <script src="/blocker.js"></script>
                <style>@import "./sheet.css#import";</style>"#
            }
            MUTATED => {
                r#"<base id="base" href="/old/">
                <script>document.getElementById('base').setAttribute('href', '/current/')</script>
                <link id="sheet" rel="stylesheet" href="original.css">
                <link id="removed" rel="stylesheet" href="removed.css">
                <script>
                    document.getElementById('sheet').setAttribute('href', 'replacement.css');
                    document.getElementById('removed').remove();
                    document.documentElement.setAttribute('data-inline', 'done');
                </script>"#
            }
            NEXT => r#"<base href="/current/"><link rel="stylesheet" href="replacement.css">"#,
            _ => return Err(format!("unexpected request: {url}")),
        };
        Ok(response(
            url,
            "text/html",
            &format!(
                "<!doctype html><style>body{{margin:0}} #probe{{width:240px;height:160px;background:red}}</style>\
                 {markup}<body><div id=probe></div>"
            ),
        ))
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
        // Only yield to the fetch thread; no assertion compares elapsed times.
        std::thread::sleep(Duration::from_millis(1));
    }
}

fn settled(browser: &mut Browser) {
    until(browser, "complete", |browser| {
        (browser.readiness(browser.active()) == Readiness::Complete).then_some(())
    });
}

fn held_id(browser: &Browser, url: &str) -> Option<u64> {
    browser
        .held()
        .iter()
        .find(|held| held.url == url)
        .map(|held| held.id)
}

fn release(browser: &mut Browser, url: &str, kind: &str, body: &str) {
    let id = until(browser, url, |browser| held_id(browser, url));
    assert!(browser.fulfil_request(id, response(url, kind, body)));
}

fn requested_css(browser: &Browser) -> Vec<&str> {
    browser
        .exchanges()
        .iter()
        .filter(|exchange| exchange.kind == ResourceKind::Stylesheet)
        .map(|exchange| exchange.url.as_str())
        .collect()
}

fn inline_finished(browser: &Browser) -> Option<&str> {
    let document = browser.active_page()?.document();
    document.attr(
        document.first_element_child(document.root())?,
        "data-inline",
    )
}

fn probe_pixel(browser: &mut Browser) -> [u8; 4] {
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
    let index = (126 * viewport.width as usize + 100) * 4;
    raster.read_rgba8().unwrap()[index..index + 4]
        .try_into()
        .unwrap()
}

#[test]
fn request_starts_before_the_following_inline_script_runs() {
    on_content_stack(|| {
        let mut browser = Browser::new(Pages);
        let storage = Arc::clone(browser.world.local_storage());
        let probe = Arc::clone(&storage);
        browser.hold_requests(Some(Box::new(move |url| {
            if url != SHEET {
                return false;
            }
            // The request gate is called by the owner at enqueue time. The
            // following script must not have written its marker yet.
            assert_eq!(
                probe.get("https://css-discovery.test", "inline-marker"),
                None
            );
            true
        })));
        browser.navigate(EARLY);
        release(&mut browser, SHEET, "text/css", GREEN);
        settled(&mut browser);
        assert_eq!(inline_finished(&browser), Some("done"));
        assert_eq!(
            storage
                .get("https://css-discovery.test", "inline-marker")
                .as_deref(),
            Some("done")
        );
    });
}

#[test]
fn the_later_screen_owner_reuses_the_print_owners_response_after_a_parser_blocker() {
    on_content_stack(|| {
        let mut browser = Browser::new(Pages);
        browser.hold_requests(Some(Box::new(|url| url == SHEET || url == BLOCKER)));
        browser.navigate(SHARED);
        until(&mut browser, "print sheet and parser script", |browser| {
            held_id(browser, SHEET).zip(held_id(browser, BLOCKER))
        });

        assert!(
            !browser.blocked_on_style(browser.active()),
            "only the print owner exists while the parser is stopped"
        );
        release(&mut browser, SHEET, "text/css", GREEN);
        browser.pump();
        assert_eq!(requested_css(&browser), [SHEET]);

        release(&mut browser, BLOCKER, "text/javascript", "void 0");
        settled(&mut browser);
        assert_eq!(requested_css(&browser), [SHEET]);
        assert_eq!(probe_pixel(&mut browser), [16, 133, 61, 255]);
    });
}

fn link_then_import(sheet: Result<&str, &str>) -> [u8; 4] {
    let mut browser = Browser::new(Pages);
    browser.hold_requests(Some(Box::new(|url| url == SHEET || url == BLOCKER)));
    browser.navigate(LINK_AND_IMPORT);
    let id = until(&mut browser, "sheet and parser script", |browser| {
        held_id(browser, SHEET)
            .zip(held_id(browser, BLOCKER))
            .map(|(css, _)| css)
    });
    assert_eq!(requested_css(&browser), [SHEET]);
    match sheet {
        Ok(css) => assert!(browser.fulfil_request(id, response(SHEET, "text/css", css))),
        Err(reason) => assert!(browser.fail_request(id, reason)),
    }
    browser.pump();
    release(&mut browser, BLOCKER, "text/javascript", "void 0");
    browser.pump();
    assert_eq!(requested_css(&browser), [SHEET]);
    settled(&mut browser);
    assert_eq!(requested_css(&browser), [SHEET]);
    probe_pixel(&mut browser)
}

#[test]
fn import_reuses_the_link_response_across_url_fragments() {
    on_content_stack(|| {
        // The link is print-only, so only the later @import can turn this green.
        assert_eq!(link_then_import(Ok(GREEN)), [16, 133, 61, 255]);
    });
}

#[test]
fn import_does_not_retry_the_failed_link_request() {
    on_content_stack(|| {
        assert_eq!(
            link_then_import(Err("fixture network error")),
            [255, 0, 0, 255]
        );
    });
}

#[test]
fn dynamic_base_and_link_mutations_do_not_bind_stale_responses() {
    on_content_stack(|| {
        let mut browser = Browser::new(Pages);
        browser.hold_requests(Some(Box::new(|url| url.ends_with(".css"))));
        browser.navigate(MUTATED);
        release(&mut browser, REPLACEMENT, "text/css", GREEN);
        for stale in [ORIGINAL, REMOVED] {
            // A request discovered before the mutation may finish, or it may
            // be canceled. If it does finish, it cannot own a current sheet.
            if let Some(id) = held_id(&browser, stale) {
                assert!(browser.fulfil_request(id, response(stale, "text/css", STALE)));
            }
        }
        assert!(
            requested_css(&browser)
                .iter()
                .all(|url| [ORIGINAL, REMOVED, REPLACEMENT].contains(url)),
            "a base changed before discovery must not produce an /old/ request: {:?}",
            requested_css(&browser)
        );
        settled(&mut browser);
        assert_eq!(inline_finished(&browser), Some("done"));
        assert_eq!(probe_pixel(&mut browser), [16, 133, 61, 255]);

        browser.navigate(NEXT);
        release(&mut browser, REPLACEMENT, "text/css", BLUE);
        settled(&mut browser);
        assert_eq!(
            requested_css(&browser)
                .into_iter()
                .filter(|url| *url == REPLACEMENT)
                .count(),
            2,
            "only owners in the same document share a request"
        );
        assert_eq!(probe_pixel(&mut browser), [18, 104, 160, 255]);
    });
}
