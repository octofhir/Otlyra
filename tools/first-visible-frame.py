#!/usr/bin/env python3
"""Measure colored CSS in a foreground macOS browser window using ScreenCaptureKit.

Examples (each run uses a fresh test session):
  python3 tools/first-visible-frame.py otlyra --runs 3
  python3 tools/first-visible-frame.py chrome --runs 3
  python3 tools/first-visible-frame.py safari --runs 3
  python3 tools/first-visible-frame.py safari --manual

Launch the script from a terminal already permitted to record the screen. The
script does not ask macOS for permissions or change settings. No images are
saved; the stream only samples the benchmark window (matched by process or title).
For Chrome, Otlyra and manual Safari, click the page's Start link when asked.
`--events-only` diagnoses the fixture without claiming to measure pixels.
"""

from __future__ import annotations

import argparse
import contextlib
import hashlib
import http.server
import json
from pathlib import Path
import platform
import queue
import socket
import subprocess
import sys
import tempfile
import threading
import time
import urllib.error
import urllib.parse
import urllib.request
import uuid


ROOT = Path(__file__).resolve().parent.parent
FIXTURES = ROOT / "tools/fixtures/first-visible-frame"
WIDTH, HEIGHT = 1024, 768
RESOURCES = {
    "page.html": ("text/html; charset=utf-8", 0),
    "base.css": ("text/css; charset=utf-8", 250),
    "marker.css": ("text/css; charset=utf-8", 400),
    "work.js": ("text/javascript; charset=utf-8", 950),
}
# PNG containing a single transparent pixel for the timing beacon.
PIXEL = bytes.fromhex(
    "89504e470d0a1a0a0000000d49484452000000010000000108060000001f15c4890000000d"
    "49444154789c6360606060000000050001a5f645400000000049454e44ae426082"
)


class Site(http.server.ThreadingHTTPServer):
    def __init__(self):
        super().__init__(("127.0.0.1", 0), Fixture)
        self.token = uuid.uuid4().hex
        self.events = []
        self.lock = threading.Lock()
        self.finished = threading.Event()
        self.resources = {name: (FIXTURES / name).read_bytes() for name in RESOURCES}

    @property
    def gate(self):
        return f"http://127.0.0.1:{self.server_port}/{self.token}/gate"

    @property
    def page(self):
        return self.gate.removesuffix("gate") + "page.html"

    def note(self, name, **details):
        now = time.monotonic_ns()
        with self.lock:
            self.events.append(dict(event=name, ns=now, **details))


class Fixture(http.server.BaseHTTPRequestHandler):
    def log_message(self, fmt, *args):
        pass

    def respond(self, status, content=b"", content_type="text/plain", redirect=None):
        self.send_response(status)
        self.send_header("Content-Type", content_type)
        self.send_header("Content-Length", str(len(content)))
        self.send_header("Cache-Control", "no-store")
        if redirect:
            self.send_header("Location", redirect)
        self.end_headers()
        self.wfile.write(content)

    def do_GET(self):
        site = self.server
        address = urllib.parse.urlsplit(self.path)
        required_prefix = f"/{site.token}/"
        if not address.path.startswith(required_prefix):
            self.respond(404)
            return
        path = address.path[len(required_prefix):]
        if path == "gate":
            site.note("request:gate")
            body = f"""<!doctype html><meta charset=utf-8><title>{site.token}</title>
<h1>First visible frame benchmark</h1>
<p>After the terminal reports capture ready, <a href="page.html">Start</a>.</p>""".encode()
            self.respond(200, body, "text/html; charset=utf-8")
        elif path == "events":
            try:
                marks = json.loads(urllib.parse.parse_qs(address.query)["marks"][0])
                assert isinstance(marks, list)
            except (KeyError, ValueError, AssertionError):
                self.respond(400)
                return
            site.note("page-events-received", page_marks_ms=marks)
            site.finished.set()
            self.respond(200, PIXEL, "image/png")
        elif path in RESOURCES:
            content_type, delay_ms = RESOURCES[path]
            site.note(f"request:{path}")
            if delay_ms:
                time.sleep(delay_ms / 1000)
            site.note(f"response-start:{path}")
            self.respond(200, site.resources[path], content_type)
        else:
            self.respond(404)


@contextlib.contextmanager
def running_server():
    with Site() as site:
        thread = threading.Thread(target=site.serve_forever, daemon=True)
        thread.start()
        try:
            yield site
        finally:
            site.shutdown()
            thread.join()


def stop(proc):
    if proc.poll() is None:
        proc.terminate()
        try:
            proc.wait(timeout=3)
        except subprocess.TimeoutExpired:
            proc.kill()
            proc.wait()


def webdriver(base, method, route, payload=None, timeout=10):
    headers = {"Content-Type": "application/json"} if payload is not None else {}
    data = json.dumps(payload).encode() if payload is not None else None
    request = urllib.request.Request(base + route, data=data, headers=headers, method=method)
    try:
        with urllib.request.urlopen(request, timeout=timeout) as response:
            return json.load(response)["value"]
    except urllib.error.HTTPError as error:
        raise RuntimeError(f"Safari WebDriver {method} {route}: {error.read().decode()}") from error


@contextlib.contextmanager
def start_browser(args, site, temp):
    """Yield the expected window owner and optional navigation function."""
    initial_url = site.page if args.events_only else site.gate
    if args.browser == "safari":
        if args.manual:
            print(f"Open in a NEW Safari private window: {initial_url}", file=sys.stderr, flush=True)
            yield (0, "com.apple.Safari", "foreground-only"), None
            return
        with socket.socket() as sock:
            sock.bind(("127.0.0.1", 0))
            port = sock.getsockname()[1]
        base = f"http://127.0.0.1:{port}"
        proc = subprocess.Popen(["/usr/bin/safaridriver", "--port", str(port)],
                                stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
        session = None
        try:
            deadline = time.monotonic() + 10
            while True:
                try:
                    webdriver(base, "GET", "/status", timeout=0.3)
                    break
                except OSError:
                    if proc.poll() is not None or time.monotonic() > deadline:
                        raise RuntimeError("Safari WebDriver did not start")
                    time.sleep(0.1)
            try:
                value = webdriver(base, "POST", "/session", {
                    "capabilities": {"alwaysMatch": {"browserName": "safari"}},
                }, timeout=15)
            except (RuntimeError, OSError) as error:
                raise RuntimeError(f"Could not open an isolated Safari WebDriver window: {error}. "
                                   "Use --manual with a new Safari private window if needed.") from error
            session = "/session/" + value["sessionId"]
            def navigate(url):
                webdriver(base, "POST", session + "/url", {"url": url}, timeout=args.timeout)

            navigate(initial_url)
            yield (0, "com.apple.Safari", "activate"), navigate
        finally:
            if session:
                try:
                    webdriver(base, "DELETE", session, timeout=3)
                except (RuntimeError, OSError) as error:
                    print(f"Could not close the Safari automation session: {error}", file=sys.stderr)
            stop(proc)
        return

    if args.browser == "chrome":
        command = [str(args.binary), "--no-first-run", "--no-default-browser-check", "--new-window",
                   "--disable-background-networking", "--use-mock-keychain",
                   f"--user-data-dir={temp / 'profile'}", f"--window-size={WIDTH},{HEIGHT}", initial_url]
    else:
        command = [str(args.binary), "--no-secrets", "--width", str(WIDTH), "--height", str(HEIGHT), "--url", initial_url]
    with (temp / "browser.log").open("w") as log:
        proc = subprocess.Popen(command, stdout=log, stderr=subprocess.STDOUT)
        try:
            yield (proc.pid, "", "activate"), None
        finally:
            stop(proc)


def next_capture_event(messages, deadline):
    try:
        result = messages.get(timeout=max(0, deadline - time.monotonic()))
    except queue.Empty:
        raise RuntimeError("Timed out waiting for a window-pixel sample") from None
    if result["event"] == "capture-error":
        raise RuntimeError(result["reason"])
    return result


def capture_frames(helper, owner, navigate, site, timeout, output):
    pid, bundle, activation = owner
    proc = subprocess.Popen([str(helper), site.token, bundle, str(pid), activation, str(timeout)],
                            stdout=subprocess.PIPE, text=True)
    messages = queue.Queue()

    def read():
        try:
            for line in proc.stdout:
                messages.put(json.loads(line))
        finally:
            messages.put({"event": "capture-error", "reason": "Window-pixel collector exited"})

    reader = threading.Thread(target=read, daemon=True)
    reader.start()
    try:
        deadline = time.monotonic() + timeout
        first_event = next_capture_event(messages, deadline)
        if first_event["event"] != "capture-ready":
            raise RuntimeError(f"Unexpected first capture event: {first_event['event']}")
        output.append(first_event)
        if navigate is None:
            print("Capture ready. Click Start in the benchmark browser window.", file=sys.stderr, flush=True)
        else:
            def start_navigation():
                try:
                    navigate(site.page)
                except (RuntimeError, OSError) as exc:
                    messages.put({"event": "capture-error", "reason": str(exc)})

            threading.Thread(target=start_navigation, daemon=True).start()
        deadline = time.monotonic() + timeout
        while True:
            frame = next_capture_event(messages, deadline)
            output.append(frame)
            if frame["event"] == "final-css":
                break
    finally:
        stop(proc)
        reader.join()
        proc.stdout.close()


def sha256(path):
    digest = hashlib.sha256()
    with path.open("rb") as handle:
        for chunk in iter(lambda: handle.read(1024 * 1024), b""):
            digest.update(chunk)
    return digest.hexdigest()


def run(args, helper, temp):
    capture = []
    error = None
    with running_server() as site:
        try:
            with start_browser(args, site, temp) as (owner, navigate):
                if not args.events_only:
                    capture_frames(helper, owner, navigate, site, args.timeout, capture)
                if not site.finished.wait(args.timeout if args.events_only else 2):
                    error = "The fixture did not report page events"
        except (RuntimeError, OSError) as exc:
            error = str(exc)
        with site.lock:
            observed = site.events + capture
    result = summarize(observed, error)
    log = temp / "browser.log"
    if result["error"] and log.exists():
        result["browser_log_tail"] = log.read_text(errors="replace").splitlines()[-8:]
    return result


def summarize(observed, error):
    ordered = sorted(observed, key=lambda event: event["ns"])
    t0 = next((event["ns"] for event in ordered if event["event"] == "request:page.html"), None)
    ready = next((event["ns"] for event in ordered if event["event"] == "capture-ready"), None)
    if ready is not None and t0 is not None and ready > t0:
        error = "The benchmark page was requested before the capture was ready"
    events = []
    for event in ordered:
        event = event.copy()
        now = event.pop("ns")
        previous = event.pop("previous_frame_ns", None)
        if t0 is not None:
            event["ms_from_page_request"] = round((now - t0) / 1e6, 3)
            if previous is not None:
                event["previous_frame_ms_from_page_request"] = round((previous - t0) / 1e6, 3)
            if event["event"] in {"initial-css", "final-css"} and now < t0:
                error = "Marker detected before the benchmark page request"
        events.append(event)
    first_marker = next((event for event in events if event["event"] in {"initial-css", "final-css"}), None)
    if first_marker and t0 is None:
        error = "No benchmark page request for the captured marker"
    return {
        "error": error,
        "first_css_pixel_ms": first_marker["ms_from_page_request"] if not error and first_marker else None,
        "first_css_marker": first_marker["event"] if not error and first_marker else None,
        "events": events,
    }


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("browser", choices=["otlyra", "chrome", "safari"])
    parser.add_argument("--binary", type=Path, help="Otlyra or Chrome executable")
    parser.add_argument("--manual", action="store_true", help="Open the gate URL in a new Safari private window yourself")
    parser.add_argument("--events-only", action="store_true", help="Report HTTP and page events only, not a visual metric")
    parser.add_argument("--runs", type=int, default=1)
    parser.add_argument("--timeout", type=int, default=30, help="Seconds to wait for each capture stage")
    args = parser.parse_args()
    if platform.system() != "Darwin":
        parser.error("requires macOS")
    if sys.version_info < (3, 10):
        parser.error("requires Python 3.10 or later for a shared macOS monotonic clock")
    if args.runs < 1 or args.timeout < 1:
        parser.error("--runs and --timeout must be positive")
    if args.manual and args.browser != "safari":
        parser.error("--manual is only for Safari")
    if args.browser == "safari" and args.binary:
        parser.error("Safari always uses the system Safari WebDriver or a private window")
    if args.browser != "safari":
        if not args.binary:
            args.binary = (ROOT / "target/release/otlyra" if args.browser == "otlyra" else
                           Path("/Applications/Google Chrome.app/Contents/MacOS/Google Chrome"))
        args.binary = args.binary.expanduser().resolve()
        if not args.binary.is_file():
            parser.error(f"not an installed executable: {args.binary}; use --binary")
    version = None
    if args.browser == "safari":
        version = subprocess.run(["/usr/bin/safaridriver", "--version"], capture_output=True, text=True).stdout.strip()
    elif args.browser == "chrome":
        version = subprocess.run([str(args.binary), "--version"], capture_output=True, text=True).stdout.strip()
    duration_metric = None if args.events_only else "server page GET arrival to first captured window sample containing a CSS marker pair"
    print(json.dumps({"browser": args.browser, "version": version,
                      "binary_sha256": sha256(args.binary) if args.binary else None,
                      "fixture_sha256": {name: sha256(FIXTURES / name) for name in RESOURCES},
                      "macOS": platform.mac_ver()[0], "architecture": platform.machine(),
                      "metric": duration_metric}), flush=True)
    success = True
    with tempfile.TemporaryDirectory(prefix="first-visible-frame-") as temporary:
        temp = Path(temporary)
        helper = temp / "capture"
        if not args.events_only:
            subprocess.run(["/usr/bin/swiftc", "-parse-as-library", "-O", "-module-cache-path", str(temp / "swift-cache"),
                            str(ROOT / "tools/first-visible-frame.swift"), "-o", str(helper)], check=True)
            permission = subprocess.run([str(helper), "--preflight"], check=False, capture_output=True, text=True)
            if permission.returncode != 0:
                print(permission.stdout.strip() or permission.stderr.strip(), file=sys.stderr)
                return 2
        for number in range(1, args.runs + 1):
            this_run = temp / f"run-{number}"
            this_run.mkdir()
            report = run(args, helper, this_run)
            print(json.dumps({"run": number, **report}), flush=True)
            success &= report["error"] is None
    return 0 if success else 1


if __name__ == "__main__":
    sys.exit(main())
