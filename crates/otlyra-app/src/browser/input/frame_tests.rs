//! Real platform pointer and keyboard events across a document boundary.

use std::time::Duration;

use otlyra_dom::NodeId;
use otlyra_platform::{Key, Modifiers, Painter, PlatformEvent, Viewport};

use super::super::tests::on_content_stack;
use super::{Browser, PageScene};
use crate::fetcher::{Loaded, Loader};

const PARENT: &str = "https://parent.example/";
const CHILD: &str = "https://parent.example/child";
const SANDBOX: &str = "https://parent.example/sandbox";
const OTHER: &str = "https://other.example/child";
const REDIRECT: &str = "https://parent.example/redirect";
const REDIRECTED: &str = "https://other.example/redirected";

struct Embedded {
    blocked_frames: bool,
}

impl Loader for Embedded {
    fn load(&self, url: &str) -> Result<Loaded, String> {
        let html = match url {
            PARENT => {
                r#"<style>
                body { margin: 0; min-height: 1000px }
                iframe { display: block; width: 240px; height: 65px; border: 6px solid black; padding: 4px }
                </style>
                <input id=top>
                <div style='height: 85px'></div>
                <iframe id=child src=/child></iframe>
                <!-- extra frames -->
                <script>
                const topField = document.getElementById('top');
                topField.setAttribute('parent-ready', 'yes');
                document.addEventListener('keydown', () => topField.setAttribute('parent-key', 'seen'));
                document.addEventListener('click', e => {
                    if (e.target.tagName === 'IFRAME') topField.setAttribute('parent-click', 'seen');
                });
                </script>"#
            }
            CHILD | SANDBOX | OTHER | REDIRECT => {
                r#"<style>body { margin: 0 } input { display: block; box-sizing: border-box; width: 100%; height: 65px }</style>
                <input id=field>
                <script>
                const probe = document.getElementById('field');
                probe.addEventListener('input', () => {
                    document.getElementById('field').setAttribute('reported', document.getElementById('field').value);
                });
                document.addEventListener('click', e => {
                    document.getElementById('field').setAttribute('coordinates', e.clientX + ',' + e.clientY);
                });
                probe.addEventListener('focus', () => document.getElementById('field').setAttribute('focused', 'yes'));
                document.addEventListener('keydown', e => {
                    document.getElementById('field').setAttribute('seen-key', e.key);
                    if (e.key === 'x') e.preventDefault();
                });
                probe.setAttribute('ready', 'yes');
                </script>"#
            }
            _ => return Err(format!("404 {url}")),
        };
        let extra = if self.blocked_frames {
            r#"<iframe id=sandbox sandbox src=/sandbox></iframe>
                <iframe id=other src=https://other.example/child></iframe>
                <iframe id=redirect src=/redirect></iframe>"#
        } else {
            ""
        };
        Ok(Loaded {
            content_type: Some("text/html".to_owned()),
            bytes: html.replace("<!-- extra frames -->", extra).into_bytes(),
            charset: Some("utf-8".to_owned()),
            final_url: if url == REDIRECT { REDIRECTED } else { url }.to_owned(),
            ..Default::default()
        })
    }
}

fn frame_browser(blocked_frames: bool) -> Browser {
    let mut browser = Browser::new(Embedded { blocked_frames });
    browser.navigate(PARENT);
    let viewport = Viewport::new(800, 600, 1.0);
    browser.wait_for_load(Duration::from_secs(3));
    // The top document's layout asks for the embedded documents and the next
    // pair of frames installs their painted pictures and their hit geometry.
    browser.draw_frame(viewport);
    browser.wait_for_load(Duration::from_secs(3));
    browser.draw_frame(viewport);
    browser.draw_frame(viewport);
    browser.active_page_mut().unwrap().set_scroll(24.0);
    browser
}

fn element(page: &PageScene, id: &str) -> NodeId {
    let doc = page.document();
    let mut pending = vec![doc.root()];
    while let Some(node) = pending.pop() {
        if doc.attr(node, "id") == Some(id) {
            return node;
        }
        pending.extend(doc.children(node));
    }
    panic!("no element {id}");
}

fn location(page: &PageScene, id: &str) -> (f64, f64) {
    let node = element(page, id);
    let box_id = page.boxes().box_for(node).unwrap();
    let rect = page.rect_of(box_id).unwrap();
    (f64::from(rect.x), f64::from(rect.y))
}

fn click(browser: &mut Browser, x: f64, y: f64) {
    browser.on_event(PlatformEvent::PointerMoved { x, y });
    browser.on_event(PlatformEvent::PointerPressed { clicks: 1 });
    browser.on_event(PlatformEvent::PointerReleased);
}

fn key(browser: &mut Browser, key: Key) {
    browser.on_event(PlatformEvent::KeyPressed {
        key,
        modifiers: Modifiers::default(),
    });
}

fn type_text(browser: &mut Browser, text: &str) {
    for character in text.chars() {
        key(browser, Key::Character(character));
        browser.on_event(PlatformEvent::TextInput(character));
    }
}

fn field<'a>(page: &'a PageScene, id: &str) -> &'a str {
    let document = page.document();
    document.form().value(document, element(page, id))
}

fn child_with_address<'a>(browser: &'a Browser, address: &str) -> &'a PageScene {
    browser
        .world
        .frame_sizes()
        .into_iter()
        .filter_map(|(tab, _)| browser.world.page(tab))
        .find(|page| page.url().as_str() == address)
        .unwrap_or_else(|| panic!("no child document at {address}"))
}

#[test]
fn same_origin_frame_receives_the_pointer_and_real_field_input() {
    on_content_stack(|| {
        let mut browser = frame_browser(false);
        let page = child_with_address(&browser, CHILD);
        assert_eq!(
            page.document().attr(element(page, "field"), "ready"),
            Some("yes")
        );
        let (x, y) = location(browser.active_page().unwrap(), "child");
        // 6px border, 4px padding, then a point at (10, 12) in the child.
        click(&mut browser, x + 20.0, y + 22.0);
        type_text(&mut browser, "fxrame!");
        key(&mut browser, Key::Backspace);

        let page = child_with_address(&browser, CHILD);
        let input = element(page, "field");
        assert_eq!(
            field(page, "field"),
            "frame",
            "coords {:?}, focus {:?}, key {:?}, report {:?}",
            page.document().attr(input, "coordinates"),
            page.document().attr(input, "focused"),
            page.document().attr(input, "seen-key"),
            page.document().attr(input, "reported")
        );
        assert_eq!(page.document().attr(input, "reported"), Some("frame"));
        assert_eq!(page.document().attr(input, "coordinates"), Some("10,12"));
        assert_eq!(page.document().attr(input, "focused"), Some("yes"));

        let page = browser.active_page().unwrap();
        let top = element(page, "top");
        assert_eq!(page.document().attr(top, "parent-click"), None);
        assert_eq!(page.document().attr(top, "parent-key"), None);

        // The top input was scrolled off the viewport; bring it back to click it.
        browser.active_page_mut().unwrap().set_scroll(0.0);
        let (x, y) = location(browser.active_page().unwrap(), "top");
        click(&mut browser, x + 20.0, y + 10.0);
        type_text(&mut browser, "plain");
        assert_eq!(field(browser.active_page().unwrap(), "top"), "plain");
        assert_eq!(field(child_with_address(&browser, CHILD), "field"), "frame");
    });
}

#[test]
fn sandbox_and_cross_origin_frames_do_not_give_the_click_or_keys_to_either_document() {
    on_content_stack(|| {
        let mut browser = frame_browser(true);
        let (x, y) = location(browser.active_page().unwrap(), "child");
        click(&mut browser, x + 20.0, y + 22.0);
        type_text(&mut browser, "first");
        for (element_id, address) in [
            ("sandbox", SANDBOX),
            ("other", OTHER),
            ("redirect", REDIRECTED),
        ] {
            let (x, y) = location(browser.active_page().unwrap(), element_id);
            click(&mut browser, x + 20.0, y + 22.0);
            type_text(&mut browser, "not for the parent");
            let page = child_with_address(&browser, address);
            let input = element(page, "field");
            assert_eq!(field(page, "field"), "", "{element_id}");
            assert_eq!(
                page.document().attr(input, "coordinates"),
                None,
                "{element_id}"
            );
            assert_eq!(page.document().attr(input, "focused"), None, "{element_id}");
        }
        let page = browser.active_page().unwrap();
        let top = element(page, "top");
        assert_eq!(field(page, "top"), "");
        assert_eq!(page.document().attr(top, "parent-click"), None);
        assert_eq!(page.document().attr(top, "parent-key"), None);
        assert_eq!(field(child_with_address(&browser, CHILD), "field"), "first");
    });
}

#[test]
fn removing_a_frame_does_not_redirect_remaining_typing_to_the_parent() {
    on_content_stack(|| {
        let mut browser = frame_browser(false);
        let (x, y) = location(browser.active_page().unwrap(), "child");
        click(&mut browser, x + 20.0, y + 22.0);
        type_text(&mut browser, "before");
        browser
            .automation_script(0, "document.querySelector('#child').remove()", None, false)
            .unwrap();
        // This first key can arrive before the next layout notices the removal.
        type_text(&mut browser, "secret");
        assert_eq!(
            field(child_with_address(&browser, CHILD), "field"),
            "before"
        );
        browser.draw_frame(Viewport::new(800, 600, 1.0));
        type_text(&mut browser, "still secret");
        let page = browser.active_page().unwrap();
        assert_eq!(
            page.document().attr(element(page, "top"), "parent-key"),
            None
        );
        assert_eq!(field(page, "top"), "");
    });
}
