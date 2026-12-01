//! Disposable BiDi processes never share or persist their IndexedDB data.

use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant, SystemTime};

use serde_json::{Value, json};
use tungstenite::{Message, WebSocket};

const TIMEOUT: Duration = Duration::from_secs(10);
const PAGE: &str = r#"<!doctype html><script>
const report = (value) => document.documentElement.setAttribute('data-result', value);
const open = indexedDB.open('profile-check');
let fresh = false;
open.onupgradeneeded = () => {
    fresh = true;
    open.result.createObjectStore('records');
};
open.onerror = () => report(open.error.name);
open.onsuccess = () => {
    const db = open.result;
    if (location.pathname === '/write') {
        const tx = db.transaction('records', 'readwrite');
        tx.oncomplete = () => report('committed');
        tx.onabort = () => report('write aborted');
        tx.objectStore('records').put('disposable-marker', 'value');
    } else {
        const get = db.transaction('records').objectStore('records').get('value');
        get.onsuccess = () => report((fresh ? 'fresh:' : 'existing:') + (get.result ?? 'missing'));
    }
};
</script>"#;

struct Scratch(PathBuf);

impl Scratch {
    fn new() -> Self {
        let nonce = SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let path =
            std::env::temp_dir().join(format!("otlyra-indexeddb-{}-{nonce}", std::process::id()));
        fs::create_dir(&path).unwrap();
        Self(path)
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

struct BrowserProcess(Child);

impl Drop for BrowserProcess {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

struct BiDi {
    socket: WebSocket<TcpStream>,
    id: u64,
}

impl BiDi {
    fn ask(&mut self, method: &str, params: Value) -> Value {
        self.id += 1;
        let request = json!({ "id": self.id, "method": method, "params": params });
        self.socket
            .send(Message::Text(request.to_string().into()))
            .unwrap();
        let reply: Value =
            serde_json::from_str(self.socket.read().unwrap().to_text().unwrap()).unwrap();
        assert_eq!(reply["id"], self.id, "{method}: {reply}");
        assert_eq!(reply["type"], "success", "{method}: {reply}");
        reply["result"].clone()
    }

    fn navigate_and_read(&mut self, context: &Value, url: &str) -> String {
        self.ask(
            "browsingContext.navigate",
            json!({ "context": context, "url": url, "wait": "complete" }),
        );
        let deadline = Instant::now() + TIMEOUT;
        loop {
            let answer = self.ask(
                "script.evaluate",
                json!({
                    "target": { "context": context }, "awaitPromise": false,
                    "expression": "document.documentElement.getAttribute('data-result')",
                }),
            );
            assert_eq!(answer["type"], "success", "{answer}");
            if let Some(marker) = answer["result"]["value"].as_str() {
                return marker.to_owned();
            }
            assert!(
                Instant::now() < deadline,
                "no transaction result at {url}: {answer}"
            );
            // Each reply is another turn of the browser event loop.
        }
    }
}

fn session(profile: &Path, run: impl FnOnce(&mut BiDi, &Value)) {
    // --bidi itself must select the disposable mode; no extra profile switch.
    let mut child = BrowserProcess(
        Command::new(env!("CARGO_BIN_EXE_otlyra"))
            .args(["--bidi", "0"])
            .env("OTLYRA_CONFIG_DIR", profile)
            .env("OTLYRA_NO_KEYCHAIN", "1")
            .env("NO_PROXY", "127.0.0.1")
            .stdout(Stdio::piped())
            .spawn()
            .unwrap(),
    );
    let mut line = String::new();
    let mut stdout = BufReader::new(child.0.stdout.take().unwrap());
    stdout.read_line(&mut line).unwrap();
    let endpoint = url::Url::parse(line.trim()).unwrap();
    assert_eq!(endpoint.host_str(), Some("127.0.0.1"));
    let stream =
        TcpStream::connect_timeout(&([127, 0, 0, 1], endpoint.port().unwrap()).into(), TIMEOUT)
            .unwrap();
    stream.set_read_timeout(Some(TIMEOUT)).unwrap();
    stream.set_write_timeout(Some(TIMEOUT)).unwrap();
    let (socket, _) = tungstenite::client(endpoint.as_str(), stream).unwrap();
    let mut bidi = BiDi { socket, id: 0 };
    bidi.ask("session.new", json!({}));
    let context = bidi.ask("browsingContext.getTree", json!({}))["contexts"][0]["context"].clone();
    assert!(context.is_string());
    run(&mut bidi, &context);
    bidi.ask("browser.close", json!({}));
    let deadline = Instant::now() + TIMEOUT;
    loop {
        if let Some(status) = child.0.try_wait().unwrap() {
            assert!(status.success(), "{status}");
            break;
        }
        assert!(Instant::now() < deadline, "browser.close did not exit");
        std::thread::park_timeout(Duration::from_millis(5));
    }
}

#[test]
fn indexeddb_is_scoped_to_one_disposable_process_and_does_not_touch_the_profile() {
    let scratch = Scratch::new();
    let profile = scratch.0.join("regular-profile");
    fs::create_dir(&profile).unwrap();
    let untouchable = profile.join("preferences.toml");
    let saved = b"text_scale = 175\n";
    fs::write(&untouchable, saved).unwrap();
    let check_profile = || {
        assert_eq!(fs::read(&untouchable).unwrap(), saved);
        assert_eq!(
            fs::read_dir(&profile).unwrap().count(),
            1,
            "disposable session created profile files"
        );
    };

    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let origin = format!("http://{}", listener.local_addr().unwrap());
    let server = std::thread::spawn(move || {
        for path in ["/write", "/read", "/read"] {
            let (mut stream, _) = listener.accept().unwrap();
            stream.set_read_timeout(Some(TIMEOUT)).unwrap();
            let mut reader = BufReader::new(&stream);
            let mut line = String::new();
            reader.read_line(&mut line).unwrap();
            assert!(line.starts_with(&format!("GET {path} ")), "{line}");
            loop {
                line.clear();
                if reader.read_line(&mut line).unwrap() == 0 || line == "\r\n" {
                    break;
                }
            }
            write!(stream, "HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nCache-Control: no-store\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{PAGE}", PAGE.len()).unwrap();
        }
    });

    session(&profile, |bidi, context| {
        assert_eq!(
            bidi.navigate_and_read(context, &format!("{origin}/write")),
            "committed"
        );
        assert_eq!(
            bidi.navigate_and_read(context, &format!("{origin}/read")),
            "existing:disposable-marker"
        );
        check_profile();
    });
    check_profile();
    session(&profile, |bidi, context| {
        assert_eq!(
            bidi.navigate_and_read(context, &format!("{origin}/read")),
            "fresh:missing"
        );
    });
    check_profile();
    server.join().unwrap();
}
