//! An attachment driven through normal BiDi messages and the browser writer.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use super::{Command, Error, Session, Value, json};
use crate::browser::Browser;
use crate::downloads::AutomationDirectory;
use crate::fetcher::{Loaded, Loader};

const METHOD: &str = "browser.setDownloadBehavior";
const BYTES: &[u8] = b"exact attachment bytes";
const NOTE: &str = "https://download.example/note";

struct Attachments;

impl Loader for Attachments {
    fn load(&self, url: &str) -> Result<Loaded, String> {
        Ok(Loaded {
            final_url: url.to_owned(),
            response_headers: vec![(
                "Content-Disposition".into(),
                "attachment; filename=note.txt".into(),
            )],
            bytes: BYTES.to_owned(),
            ..Default::default()
        })
    }
}

struct Scratch(PathBuf);

impl Scratch {
    fn new() -> Self {
        let timestamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let directory = std::env::temp_dir().join(format!(
            "otlyra-bidi-download-{}-{timestamp}",
            std::process::id()
        ));
        std::fs::create_dir(&directory).unwrap();
        Self(directory)
    }

    fn child(&self, name: &str) -> PathBuf {
        let path = self.0.join(name);
        std::fs::create_dir(&path).unwrap();
        path
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn call(session: &mut Session, method: &str, params: Value) -> Result<Value, Error> {
    session.dispatch(&Command {
        id: 1,
        method: method.to_owned(),
        params,
    })
}

fn allowed(directory: &Path) -> Value {
    json!({ "downloadBehavior": { "type": "allowed", "destinationFolder": directory } })
}

fn download(session: &mut Session) {
    let tree = call(session, "browsingContext.getTree", json!({})).unwrap();
    let context = tree["contexts"][0]["context"].as_str().unwrap();
    call(
        session,
        "browsingContext.navigate",
        json!({ "context": context, "url": NOTE, "wait": "complete" }),
    )
    .unwrap();
}

fn settle_write(session: &mut Session, path: &Path) {
    let until = Instant::now() + Duration::from_secs(3);
    while !path.is_file() {
        assert!(Instant::now() < until, "{} did not arrive", path.display());
        session.pump();
        std::thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(std::fs::read(path).unwrap(), BYTES);
}

#[test]
fn allowed_download_policy_uses_only_the_launcher_directory_and_resets() {
    let scratch = Scratch::new();
    let trusted = scratch.child("trusted");
    let other = scratch.child("other");
    let mut session = Session::new(Browser::new(Attachments), (800, 600));
    call(&mut session, "session.new", json!({})).unwrap();
    // Generic sessions, including the one MCP uses, never receive socket authority.
    assert_eq!(
        call(&mut session, METHOD, allowed(&trusted))
            .unwrap_err()
            .code,
        "unsupported operation"
    );

    session.attach_download_protocol(None);
    assert_eq!(
        call(&mut session, METHOD, allowed(&trusted))
            .unwrap_err()
            .code,
        "unsupported operation"
    );
    call(
        &mut session,
        METHOD,
        json!({ "downloadBehavior": { "type": "denied" } }),
    )
    .unwrap();
    call(&mut session, METHOD, json!({ "downloadBehavior": null })).unwrap();

    session.attach_download_protocol(Some(AutomationDirectory::open(&trusted).unwrap()));
    assert_eq!(
        call(&mut session, METHOD, allowed(&other))
            .unwrap_err()
            .code,
        "unsupported operation"
    );
    assert_eq!(
        call(&mut session, METHOD, allowed(Path::new("relative")))
            .unwrap_err()
            .code,
        "invalid argument"
    );
    assert_eq!(
        call(&mut session, METHOD, json!({})).unwrap_err().code,
        "invalid argument"
    );
    let mut bad_context = allowed(&trusted);
    bad_context["userContexts"] = json!(["absent"]);
    assert_eq!(
        call(&mut session, METHOD, bad_context).unwrap_err().code,
        "no such user context"
    );

    call(&mut session, METHOD, allowed(&trusted)).unwrap();
    assert_eq!(
        call(&mut session, METHOD, allowed(&other))
            .unwrap_err()
            .code,
        "unsupported operation"
    );
    download(&mut session);
    settle_write(&mut session, &trusted.join("note.txt"));

    // A context override survives updating the fallback, and resetting the
    // context restores the currently allowed fallback.
    call(
        &mut session,
        METHOD,
        json!({ "downloadBehavior": { "type": "denied" }, "userContexts": ["default"] }),
    )
    .unwrap();
    download(&mut session);
    assert_ne!(session.browser.url(), "about:downloads");
    assert_eq!(std::fs::read_dir(&trusted).unwrap().count(), 1);
    call(
        &mut session,
        METHOD,
        json!({ "downloadBehavior": null, "userContexts": ["default"] }),
    )
    .unwrap();
    download(&mut session);
    settle_write(&mut session, &trusted.join("note (1).txt"));

    call(&mut session, METHOD, json!({ "downloadBehavior": null })).unwrap();
    download(&mut session);
    assert_eq!(session.browser.url(), "about:downloads");
    assert_eq!(std::fs::read_dir(&trusted).unwrap().count(), 2);
    assert_eq!(std::fs::read_dir(&other).unwrap().count(), 0);

    call(&mut session, METHOD, allowed(&trusted)).unwrap();
    call(&mut session, "session.end", json!({})).unwrap();
    call(&mut session, "session.new", json!({})).unwrap();
    download(&mut session);
    assert_eq!(std::fs::read_dir(&trusted).unwrap().count(), 2);

    session.disconnected();
    assert_eq!(
        call(&mut session, METHOD, allowed(&trusted))
            .unwrap_err()
            .code,
        "unsupported operation"
    );
}

#[test]
fn a_socket_cannot_grant_download_authority_to_a_persistent_browser() {
    let scratch = Scratch::new();
    let trusted = scratch.child("trusted");
    let mut browser = Browser::new(Attachments);
    browser.open_profile(crate::profile::ProfileMode::Persistent(
        scratch.child("profile"),
    ));
    let mut session = Session::new(browser, (800, 600));
    session.attach_download_protocol(Some(AutomationDirectory::open(&trusted).unwrap()));
    call(&mut session, "session.new", json!({})).unwrap();
    assert_eq!(
        call(&mut session, METHOD, allowed(&trusted))
            .unwrap_err()
            .code,
        "unsupported operation"
    );
    assert_eq!(std::fs::read_dir(&trusted).unwrap().count(), 0);
}
