//! Exercise the real CLI and protocols with a profile that must not be used.

use std::collections::BTreeMap;
use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::thread;
use std::time::{Duration, SystemTime};

use otlyra_net::cache::{Directives, Disk, Stored, Times, lifetime};
use serde_json::{Value, json};
use tungstenite::Message;

struct Scratch(PathBuf);

impl Scratch {
    fn new() -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let path = std::env::temp_dir().join(format!(
            "otlyra-profile-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&path).expect("temporary test directory");
        Self(path)
    }

    fn cli(&self, profile: &str) -> Command {
        let mut cli = Command::new(env!("CARGO_BIN_EXE_otlyra"));
        cli.env("OTLYRA_CONFIG_DIR", self.0.join(profile))
            .env("OTLYRA_NO_KEYCHAIN", "1")
            .env("OTLYRA_LOG", "info")
            .env("NO_PROXY", "127.0.0.1");
        cli
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

struct Stop(Child);

impl Drop for Stop {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// One loopback response per explicit navigation. Nothing depends on DNS or
/// third-party services. The page reads storage before it changes it.
fn serve(requests: usize) -> (String, thread::JoinHandle<Vec<String>>) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind loopback");
    let origin = format!("http://{}", listener.local_addr().unwrap());
    listener.set_nonblocking(true).unwrap();
    let deadline = std::time::Instant::now() + Duration::from_secs(30);
    let handle = thread::spawn(move || {
        let mut seen = Vec::new();
        while seen.len() < requests && std::time::Instant::now() < deadline {
            let (mut stream, _) = match listener.accept() {
                Ok(pending) => pending,
                Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                    thread::sleep(Duration::from_millis(5));
                    continue;
                }
                Err(error) => panic!("accept: {error}"),
            };
            stream.set_nonblocking(false).unwrap();
            stream
                .set_read_timeout(Some(Duration::from_secs(3)))
                .unwrap();
            let mut reader = BufReader::new(&stream);
            let mut head = String::new();
            loop {
                let mut line = String::new();
                if reader.read_line(&mut line).unwrap() == 0 || line == "\r\n" {
                    break;
                }
                head.push_str(&line);
            }
            seen.push(head);
            let body = r#"<!doctype html><title>Network document</title>
                <p id="previous"></p><script>
                document.getElementById('previous').textContent =
                    'Prior storage: ' + (localStorage.getItem('marker') ?? 'empty');
                localStorage.setItem('marker', 'ephemeral');
                document.cookie = 'temporary=1; Max-Age=3600';
                </script>"#;
            write!(
                stream,
                "HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Type: text/html\r\nCache-Control: max-age=3600\r\nContent-Length: {}\r\n\r\n{body}",
                body.len()
            )
            .unwrap();
        }
        seen
    });
    (origin, handle)
}

fn seed_profile(profile: &Path, origin: &str) {
    fs::create_dir_all(profile.join("code-cache")).unwrap();
    fs::write(profile.join("preferences.toml"), "text_scale = 175\n").unwrap();
    fs::write(
        profile.join("bookmarks.tsv"),
        format!("2026-01-01T00:00:00Z\t{origin}/marker\tProfile bookmark\n"),
    )
    .unwrap();
    fs::write(profile.join("cookies.dat"), b"cookie file marker").unwrap();
    fs::write(
        profile.join("local-storage.tsv"),
        format!("{origin}\tmarker\tordinary-profile\n"),
    )
    .unwrap();
    fs::write(
        profile.join("code-cache").join("marker"),
        b"script cache marker",
    )
    .unwrap();
    let mut disk = Disk::open(profile.join("cache"), 1024 * 1024).unwrap();
    let now = SystemTime::now();
    let times = Times {
        requested: now,
        received: now,
        date: now,
        age: Duration::ZERO,
    };
    let directives = Directives::parse(["max-age=3600"]);
    let url = format!("{origin}/");
    disk.write(
        &url,
        &Stored {
            status: 200,
            headers: vec![
                ("content-type".to_owned(), "text/html".to_owned()),
                ("cache-control".to_owned(), "max-age=3600".to_owned()),
            ],
            body: b"<title>Profile cache marker</title><p>Profile cache marker".to_vec(),
            final_url: url.clone(),
            directives,
            lifetime: lifetime(directives, None, None, times),
            times,
            varied: Vec::new(),
            varies_on_everything: false,
        },
    );
}

fn snapshot(root: &Path) -> BTreeMap<PathBuf, Option<Vec<u8>>> {
    fn walk(dir: &Path, out: &mut BTreeMap<PathBuf, Option<Vec<u8>>>) {
        for item in fs::read_dir(dir).unwrap() {
            let item = item.unwrap();
            let path = item.path();
            if item.file_type().unwrap().is_dir() {
                out.insert(path.clone(), None);
                walk(&path, out);
            } else {
                out.insert(path.clone(), Some(fs::read(path).unwrap()));
            }
        }
    }
    let mut result = BTreeMap::new();
    walk(root, &mut result);
    result
}

fn success(output: Output) -> String {
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "{stderr}");
    assert!(!stderr.contains("the cache on disk was opened"), "{stderr}");
    assert!(!stderr.contains("OTLYRA_NO_KEYCHAIN is set"), "{stderr}");
    String::from_utf8(output.stdout).unwrap()
}

fn mcp(cli: &mut Command, url: &str, window: bool) -> String {
    cli.arg("--mcp");
    if window {
        cli.arg("--window");
    }
    let mut child = cli
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut input = child.stdin.take().unwrap();
    let mut calls = vec![
        ("browser_tabs", json!({})),
        ("browser_navigate", json!({ "url": url })),
        ("browser_read", json!({})),
        ("browser_cookies", json!({})),
    ];
    if window {
        calls.push(("browser_navigate", json!({ "url": "about:settings" })));
        // Reach Load images and toggle it. This used to save to the ordinary
        // profile even though browser state was supposed to be disposable.
        calls.extend((0..7).map(|_| ("browser_press", json!({ "key": "Tab" }))));
        calls.push(("browser_press", json!({ "key": "Enter" })));
    }
    for (id, (name, arguments)) in calls.into_iter().enumerate() {
        writeln!(
            input,
            "{}",
            json!({ "jsonrpc": "2.0", "id": id, "method": "tools/call",
                    "params": { "name": name, "arguments": arguments } })
        )
        .unwrap();
    }
    drop(input);
    success(child.wait_with_output().unwrap())
}

#[test]
fn mcp_uses_fresh_storage_and_leaves_the_profile_alone() {
    let scratch = Scratch::new();
    let profile = scratch.0.join("profile");
    let (origin, network) = serve(2);
    seed_profile(&profile, &origin);
    let before = snapshot(&profile);
    for window in [false, true] {
        let replies = mcp(&mut scratch.cli("profile"), &format!("{origin}/"), window);
        assert!(replies.contains("Prior storage: empty"), "{replies}");
        assert!(replies.contains("temporary"), "{replies}");
        assert!(!replies.contains("Profile cache marker"), "{replies}");
        assert!(!replies.contains("\"isError\":true"), "{replies}");
    }
    let requests = network.join().unwrap();
    assert_eq!(requests.len(), 2);
    assert!(
        requests
            .iter()
            .all(|head| !head.to_lowercase().contains("\ncookie:"))
    );
    assert_eq!(snapshot(&profile), before);
}

#[test]
fn bidi_navigation_uses_the_network_not_the_ordinary_profile() {
    let scratch = Scratch::new();
    let profile = scratch.0.join("profile");
    let (origin, network) = serve(2);
    seed_profile(&profile, &origin);
    let before = snapshot(&profile);
    for window in [false, true] {
        let mut cli = scratch.cli("profile");
        cli.args(["--bidi", "0"]);
        if window {
            cli.arg("--window");
        }
        let mut child = Stop(cli.stdout(Stdio::piped()).spawn().unwrap());
        let mut line = String::new();
        BufReader::new(child.0.stdout.take().unwrap())
            .read_line(&mut line)
            .unwrap();
        let endpoint = url::Url::parse(line.trim()).unwrap();
        let transport = TcpStream::connect(("127.0.0.1", endpoint.port().unwrap())).unwrap();
        transport
            .set_read_timeout(Some(Duration::from_secs(10)))
            .unwrap();
        let (mut bidi, _) = tungstenite::client(endpoint.as_str(), transport).unwrap();
        let mut ask = |id, method, params| {
            let request = json!({ "id": id, "method": method, "params": params });
            bidi.send(Message::Text(request.to_string().into()))
                .unwrap();
            let reply: Value =
                serde_json::from_str(bidi.read().unwrap().to_text().unwrap()).unwrap();
            assert_eq!(reply["type"], "success", "{reply}");
            reply["result"].clone()
        };
        ask(1, "session.new", json!({}));
        ask(
            2,
            "browsingContext.navigate",
            json!({ "url": format!("{origin}/"), "wait": "complete" }),
        );
        let page = ask(3, "otlyra:readPage", json!({}));
        assert!(page.to_string().contains("Prior storage: empty"), "{page}");
        ask(4, "browser.close", json!({}));
        let cutoff = std::time::Instant::now() + Duration::from_secs(10);
        loop {
            if let Some(status) = child.0.try_wait().unwrap() {
                assert!(status.success(), "{status}");
                break;
            }
            assert!(std::time::Instant::now() < cutoff, "BiDi did not exit");
            thread::sleep(Duration::from_millis(10));
        }
    }
    assert_eq!(network.join().unwrap().len(), 2);
    assert_eq!(snapshot(&profile), before);
}

#[test]
fn screenshots_and_dumps_do_not_create_a_profile() {
    let scratch = Scratch::new();
    let (origin, network) = serve(3);
    let screenshot = scratch.0.join("page.png");
    let list = scratch.0.join("display-list.json");
    let url = format!("{origin}/");
    for (flag, path) in [
        ("--screenshot", &screenshot),
        ("--dump-display-list", &list),
    ] {
        success(
            scratch
                .cli("absent")
                .args(["--url", &url, flag])
                .arg(path)
                .output()
                .unwrap(),
        );
        assert!(path.is_file(), "{path:?}");
    }
    let dom = success(
        scratch
            .cli("absent")
            .args(["--url", &url, "--dump-dom"])
            .output()
            .unwrap(),
    );
    assert!(dom.contains("Network document"), "{dom}");
    let layers: Value = serde_json::from_slice(&fs::read(list).unwrap()).unwrap();
    assert!(!layers["layers"].as_array().unwrap().is_empty());
    assert_eq!(network.join().unwrap().len(), 3);
    assert!(!scratch.0.join("absent").exists());
}

#[cfg(target_os = "macos")]
#[test]
#[ignore = "requires a visible macOS desktop"]
fn native_no_secrets_and_no_interface_do_not_open_a_profile() {
    let scratch = Scratch::new();
    let fixture = scratch.0.join("local.html");
    fs::write(&fixture, "<title>Local page</title><p>Local fixture").unwrap();
    for mode in ["--no-secrets", "--no-interface"] {
        let profile = scratch.0.join(&mode[2..]);
        let report = scratch.0.join(format!("{}-frame.json", &mode[2..]));
        success(
            scratch
                .cli(&mode[2..])
                .args([mode, "--cpu-raster", "--file"])
                .arg(&fixture)
                .arg("--startup-report")
                .arg(&report)
                .output()
                .unwrap(),
        );
        assert!(report.is_file());
        assert!(!profile.exists());
    }
}

#[cfg(target_os = "macos")]
#[test]
#[ignore = "requires a visible macOS desktop"]
fn a_regular_window_still_opens_the_saved_home_page() {
    let scratch = Scratch::new();
    let profile = scratch.0.join("profile");
    let fixture = scratch.0.join("local.html");
    let home = url::Url::from_file_path(&fixture).unwrap();
    fs::create_dir(&profile).unwrap();
    fs::write(
        profile.join("preferences.toml"),
        format!("on_start = \"home\"\nhome = \"{home}\"\n"),
    )
    .unwrap();
    fs::write(
        &fixture,
        "<title>Local page</title><script>console.log('OTLYRA_SAVED_HOME')</script>",
    )
    .unwrap();
    let report = scratch.0.join("regular-frame.json");
    let output = scratch
        .cli("profile")
        .args(["--cpu-raster", "--startup-report"])
        .arg(&report)
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success() && report.is_file(), "{stderr}");
    assert!(stderr.contains("OTLYRA_SAVED_HOME"), "{stderr}");
}
