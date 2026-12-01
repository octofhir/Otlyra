//! IndexedDB's browser lifetime and origin boundaries through ordinary page script.

use std::time::{Duration, Instant};

use otlyra_platform::Viewport;

use super::{Browser, tests::on_content_stack};
use crate::fetcher::{Loaded, Loader};
use crate::page::PageScene;

const ORIGIN: &str = "https://indexeddb.test:9443";
const OPAQUE_FILE: &str = "file:///indexeddb-fixture.html";
const FRAMES: &str = "https://indexeddb.test:9443/frames";
const SAME_FRAME: &str = "https://indexeddb.test:9443/frame";
const SANDBOX_FRAME: &str = "https://indexeddb.test:9443/sandbox";
const FOREIGN_FRAME: &str = "https://foreign.indexeddb.test:9443/frame";
const CSP_FRAME: &str = "https://indexeddb.test:9443/csp";
const TIMEOUT: Duration = Duration::from_secs(5);
const FIXTURE: &str = r#"<!doctype html><script>
const report = (value) => document.documentElement.setAttribute('data-idb', value);
const action = location.pathname;
let fresh = false;
const open = indexedDB.open('browser-fixture', 1);
open.onerror = () => report('open-error:' + open.error.name);
open.onupgradeneeded = () => {
    fresh = true;
    open.result.createObjectStore('records');
};
open.onsuccess = () => {
    try {
        const db = open.result;
        if (action === '/read' || action === '/frame') {
            const get = db.transaction('records').objectStore('records').get('entry');
            get.onerror = () => report('read-error:' + get.error.name);
            get.onsuccess = () => {
                const data = get.result;
                report((fresh ? 'fresh:' : 'existing:') +
                    (data ? data.name + ':' + data.values.join(',') : 'missing'));
                db.close();
            };
            return;
        }

        const tx = db.transaction('records', 'readwrite');
        const store = tx.objectStore('records');
        const value = { name: action.slice(1), values: [17, 21] };
        let accepted = false;
        tx.oncomplete = () => {
            if (action === '/winner') localStorage.setItem('idb-winner-committed', 'yes');
            report('committed:' + value.name);
            db.close();
        };
        tx.onabort = () => {
            report('aborted:' + accepted + ':' + (tx.error?.name || 'explicit'));
            db.close();
        };
        const put = store.put(value, 'entry');
        put.onsuccess = () => {
            accepted = true;
            if (action === '/abort') tx.abort();
            if (action === '/stale') {
                // Keep at least one request queued until the other realm has
                // committed. This forces a conflict, independent of timing.
                const waitForWinner = () => {
                    if (localStorage.getItem('idb-winner-committed') !== 'yes') {
                        store.get('entry').onsuccess = waitForWinner;
                    }
                };
                waitForWinner();
                report('write-in-progress');
            }
        };
    } catch (error) {
        report('fixture-error:' + error.name + ':' + error.message);
    }
};
</script>"#;
const OPAQUE: &str = r#"<!doctype html><script>
const report = (value) => document.documentElement.setAttribute('data-idb', value);
try {
    const request = indexedDB.open('browser-fixture');
    request.onerror = () => report('async:' + request.error.name);
    request.onsuccess = () => report('opened');
} catch (error) {
    report('sync:' + error.name);
}
</script>"#;
const FRAMES_PAGE: &str = r#"<!doctype html>
<style>iframe { display: block; width: 240px; height: 65px }</style>
<iframe src="/frame"></iframe>
<iframe src="/sandbox" sandbox="allow-scripts"></iframe>
<iframe src="https://foreign.indexeddb.test:9443/frame"></iframe>
<iframe src="/csp"></iframe>"#;

struct IndexedDbPages;

impl Loader for IndexedDbPages {
    fn load(&self, url: &str) -> Result<Loaded, String> {
        let address = url::Url::parse(url).map_err(|error| error.to_string())?;
        let body = match url {
            FRAMES => FRAMES_PAGE,
            SAME_FRAME => FIXTURE,
            OPAQUE_FILE | SANDBOX_FRAME | FOREIGN_FRAME | CSP_FRAME => OPAQUE,
            _ if matches!(
                address.path(),
                "/write" | "/read" | "/abort" | "/stale" | "/winner"
            ) =>
            {
                FIXTURE
            }
            _ => return Err(format!("unexpected fixture: {url}")),
        };
        let mut response_headers = Vec::new();
        if url == CSP_FRAME {
            response_headers.push((
                "Content-Security-Policy".to_owned(),
                "sandbox allow-scripts".to_owned(),
            ));
        }
        Ok(Loaded {
            bytes: body.as_bytes().to_vec(),
            final_url: url.to_owned(),
            content_type: Some("text/html".to_owned()),
            charset: Some("utf-8".to_owned()),
            status: Some(200),
            response_headers,
            ..Loaded::default()
        })
    }
}

fn document_marker(page: &PageScene) -> Option<&str> {
    let doc = page.document();
    doc.attr(doc.first_element_child(doc.root())?, "data-idb")
}

fn marker(browser: &mut Browser, expected: &str, previous: Option<&str>) {
    let deadline = Instant::now() + TIMEOUT;
    loop {
        browser.pump();
        let found = browser.active_page().and_then(document_marker);
        if let Some(found) = found.filter(|found| Some(*found) != previous) {
            assert_eq!(found, expected, "{}", browser.url());
            return;
        }
        let now = Instant::now();
        assert!(
            now < deadline,
            "{} never reported {expected:?}; last marker {found:?}",
            browser.url()
        );
        // Wake for the next script task, never for a guessed fixture delay.
        if let Some(wake) = browser.next_timer_deadline() {
            std::thread::park_timeout(wake.min(deadline).saturating_duration_since(now));
        } else {
            std::thread::yield_now();
        }
    }
}

fn navigate_and_see(browser: &mut Browser, origin: &str, path: &str, expected: &str) {
    let url = format!("{origin}{path}");
    browser.navigate(&url);
    browser.wait_for_load(TIMEOUT);
    assert_eq!(
        browser
            .active_page()
            .expect("fixture document")
            .url()
            .as_str(),
        url
    );
    marker(browser, expected, None);
}

#[test]
fn committed_data_is_shared_by_the_same_origin_not_other_origins_or_browsers() {
    on_content_stack(|| {
        let mut browser = Browser::new(IndexedDbPages);
        navigate_and_see(&mut browser, ORIGIN, "/write", "committed:write");
        navigate_and_see(&mut browser, ORIGIN, "/read", "existing:write:17,21");
        browser.new_tab();
        navigate_and_see(&mut browser, ORIGIN, "/read", "existing:write:17,21");

        for origin in [
            "http://indexeddb.test:9443",
            "https://other.indexeddb.test:9443",
            "https://indexeddb.test:9444",
        ] {
            navigate_and_see(&mut browser, origin, "/read", "fresh:missing");
        }

        let mut separate = Browser::new(IndexedDbPages);
        navigate_and_see(&mut separate, ORIGIN, "/read", "fresh:missing");
        navigate_and_see(&mut browser, ORIGIN, "/read", "existing:write:17,21");
    });
}

#[test]
fn aborted_and_stale_writes_leave_only_the_last_committed_record() {
    on_content_stack(|| {
        let mut browser = Browser::new(IndexedDbPages);
        navigate_and_see(&mut browser, ORIGIN, "/write", "committed:write");
        navigate_and_see(&mut browser, ORIGIN, "/abort", "aborted:true:explicit");
        navigate_and_see(&mut browser, ORIGIN, "/read", "existing:write:17,21");

        navigate_and_see(&mut browser, ORIGIN, "/stale", "write-in-progress");
        browser.new_tab();
        navigate_and_see(&mut browser, ORIGIN, "/winner", "committed:winner");
        browser.select_tab(0);
        marker(
            &mut browser,
            "aborted:true:AbortError",
            Some("write-in-progress"),
        );
        browser.close_tab(0);
        navigate_and_see(&mut browser, ORIGIN, "/read", "existing:winner:17,21");
    });
}

#[test]
fn a_file_document_with_an_opaque_origin_cannot_open_indexeddb() {
    on_content_stack(|| {
        let mut browser = Browser::new(IndexedDbPages);
        browser.navigate(OPAQUE_FILE);
        browser.wait_for_load(TIMEOUT);
        assert_eq!(browser.active_page().unwrap().url().as_str(), OPAQUE_FILE);
        marker(&mut browser, "sync:SecurityError", None);
    });
}

#[test]
fn only_the_unsandboxed_same_origin_frame_can_open_the_parent_origin_database() {
    on_content_stack(|| {
        let mut browser = Browser::new(IndexedDbPages);
        navigate_and_see(&mut browser, ORIGIN, "/write", "committed:write");
        browser.navigate(FRAMES);
        browser.wait_for_load(TIMEOUT);
        // The parent layout requests the frames. Let their own documents load
        // before polling for the inline probes or the allowed async read.
        let viewport = Viewport::new(800, 600, 1.0);
        browser.draw_frame(viewport);
        browser.wait_for_load(TIMEOUT);
        browser.draw_frame(viewport);

        let deadline = Instant::now() + TIMEOUT;
        let addresses = [SAME_FRAME, SANDBOX_FRAME, FOREIGN_FRAME, CSP_FRAME];
        loop {
            browser.pump();
            let frames = browser.world.frame_sizes();
            let results = addresses.map(|url| {
                frames
                    .iter()
                    .filter_map(|(tab, _)| browser.world.page(*tab))
                    .find(|page| page.url().as_str() == url)
                    .and_then(document_marker)
            });
            if results.iter().all(Option::is_some) {
                assert_eq!(
                    results,
                    [
                        Some("existing:write:17,21"),
                        Some("sync:SecurityError"),
                        Some("sync:SecurityError"),
                        Some("sync:SecurityError")
                    ]
                );
                break;
            }
            let now = Instant::now();
            assert!(
                now < deadline,
                "frame probes did not finish: {addresses:?}: {results:?}"
            );
            if let Some(wake) = browser.next_timer_deadline() {
                std::thread::park_timeout(wake.min(deadline).saturating_duration_since(now));
            } else {
                std::thread::yield_now();
            }
        }
    });
}
