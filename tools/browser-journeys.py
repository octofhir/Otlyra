#!/usr/bin/env python3
"""Run deterministic Otlyra browser workflows against loopback-only fixtures."""

import argparse
import contextlib
import functools
import hashlib
import http.server
import importlib.util
import json
import os
import pathlib
import platform
import re
import selectors
import subprocess
import sys
import tempfile
import threading
import time
import urllib.parse

TOOLS = pathlib.Path(__file__).resolve().parent
FIXTURES = TOOLS / "fixtures" / "browser-journeys"
DEFAULT_REPORT = TOOLS.parent / "target" / "browser-journeys-record.json"
LOOPBACK = "127.0.0.1"
TIMEOUT = 10
CONTENT_TYPES = {
    ".html": "text/html; charset=utf-8",
    ".js": "text/javascript; charset=utf-8",
    ".json": "application/json",
    ".txt": "text/plain; charset=utf-8",
}

# Reuse the standard-library BiDi transport, as module-smoke.py does.
_spec = importlib.util.spec_from_file_location("bidi_smoke", TOOLS / "bidi-smoke.py")
bidi = importlib.util.module_from_spec(_spec)
_spec.loader.exec_module(bidi)


class WorkflowFailure(Exception):
    """The browser responded, but a workflow did not produce the expected result."""


class BrowserExit(Exception):
    """The browser exited before the runner asked it to."""


class CapabilityGap(Exception):
    """A probe reproduced a known browser limitation, not a harness failure."""

    def __init__(self, key, detail):
        super().__init__(detail)
        self.key = key


class DocumentLoading(Exception):
    """Otlyra has not committed a document that can be inspected yet."""


class WaitExpired(TimeoutError):
    """The browser was responsive, but the expected outcome did not arrive."""


def expect(label, actual, expected):
    if actual != expected:
        raise WorkflowFailure(f"{label}: expected {expected!r}, got {actual!r}")


def wait_for(label, read, expected, seconds=TIMEOUT):
    deadline = time.monotonic() + seconds
    while True:
        try:
            actual = read()
            if actual == expected:
                return
        except DocumentLoading:
            actual = "document is still loading"
        if time.monotonic() >= deadline:
            raise WaitExpired(f"{label}: expected {expected!r}, last result {actual!r}")
        time.sleep(0.05)


class FixtureServer(http.server.ThreadingHTTPServer):
    def __init__(self):
        super().__init__((LOOPBACK, 0), FixtureHandler)
        self.origin = f"http://{LOOPBACK}:{self.server_port}"
        self.paths = set()
        self.lock = threading.Lock()

    def remember(self, path):
        with self.lock:
            self.paths.add(path)

    def saw(self, path):
        with self.lock:
            return path in self.paths


class FixtureHandler(http.server.BaseHTTPRequestHandler):
    def log_message(self, *_):
        pass

    def do_GET(self):
        parsed = urllib.parse.urlsplit(self.path)
        name = parsed.path.removeprefix("/")
        if parsed.scheme or parsed.netloc or not re.fullmatch(r"[a-z][a-z0-9.-]*", name):
            self.send_error(404)
            return
        if name == "account.html":
            # The signed-in page is chosen server-side from the real Cookie header.
            cookies = {part.strip() for part in self.headers.get("Cookie", "").split(";")}
            name = "signed-in.html" if "journey_session=otlyra" in cookies else "signed-out.html"
        file = FIXTURES / name
        content_type = CONTENT_TYPES.get(file.suffix)
        if content_type is None or file.is_symlink() or not file.is_file():
            self.send_error(404)
            return
        body = file.read_bytes()
        self.server.remember(self.path)
        self.send_response(200)
        self.send_header("Content-Type", content_type)
        self.send_header("Content-Length", str(len(body)))
        self.send_header("Cache-Control", "no-store")
        if name == "journey-note.txt":
            self.send_header("Content-Disposition", 'attachment; filename="journey-note.txt"')
        self.end_headers()
        self.wfile.write(body)

    def do_POST(self):
        if self.path != "/session":
            self.send_error(404)
            return
        length = self.headers.get("Content-Length", "")
        if length != str(len(b"name=otlyra")) or self.rfile.read(int(length)) != b"name=otlyra":
            self.send_error(400)
            return
        self.send_response(303)
        self.send_header("Location", "/account.html")
        self.send_header("Set-Cookie", "journey_session=otlyra; Path=/; HttpOnly; SameSite=Lax")
        self.send_header("Content-Length", "0")
        self.send_header("Cache-Control", "no-store")
        self.end_headers()


@contextlib.contextmanager
def serve_fixtures():
    with FixtureServer() as server:
        thread = threading.Thread(target=server.serve_forever, daemon=True)
        thread.start()
        try:
            yield server
        finally:
            server.shutdown()
            thread.join()


def local_bidi_url(line):
    match = re.fullmatch(r"ws://127\.0\.0\.1:([1-9][0-9]{0,4})/session", line)
    if match is None or int(match[1]) > 65535:
        raise RuntimeError(f"expected a loopback BiDi endpoint, got {line!r}")
    return line


def fixture_url(origin, path):
    match = re.fullmatch(r"http://127\.0\.0\.1:([1-9][0-9]{0,4})", origin)
    if match is None or int(match[1]) > 65535:
        raise ValueError("fixture origin must be a numeric loopback HTTP address")
    parsed = urllib.parse.urlsplit(path)
    if (
        not parsed.path or parsed.path.startswith("/") or parsed.scheme or parsed.netloc
        or parsed.fragment or "\\" in path or any(ord(char) <= 32 or ord(char) == 127 for char in path)
    ):
        raise ValueError("fixture URL must be a relative path on the local server")
    return f"{origin}/{path}"


def read_bidi_url(output):
    deadline = time.monotonic() + TIMEOUT
    with selectors.DefaultSelector() as selector:
        selector.register(output, selectors.EVENT_READ)
        buffer = b""
        while len(buffer) <= 256:
            remaining = deadline - time.monotonic()
            if remaining <= 0 or not selector.select(remaining):
                raise TimeoutError("browser did not announce a BiDi endpoint")
            chunk = os.read(output.fileno(), 257 - len(buffer))
            if not chunk:
                raise RuntimeError("browser closed stdout before announcing a BiDi endpoint")
            buffer += chunk
            if b"\n" in buffer:
                return local_bidi_url(buffer.split(b"\n", 1)[0].decode("ascii").rstrip("\r"))
    raise RuntimeError("browser announced an oversized BiDi endpoint")


def browser_env(profile, downloads):
    proxies = {"http_proxy", "https_proxy", "all_proxy", "no_proxy"}
    env = {key: value for key, value in os.environ.items() if key.lower() not in proxies}
    env.update(
        OTLYRA_CONFIG_DIR=str(profile), OTLYRA_DOWNLOAD_DIR=str(downloads),
        OTLYRA_NO_KEYCHAIN="1", OTLYRA_LOG="error",
    )
    return env


class Browser:
    def __init__(self, client, fixtures, downloads):
        self.client = client
        self.fixtures = fixtures
        self.origin = fixtures.origin
        self.downloads = downloads
        context, = self.contexts()
        self.context = context["context"]

    def call(self, method, **params):
        return self.client.call(method, params)

    def contexts(self):
        return self.call("browsingContext.getTree")["contexts"]

    def current_url(self):
        return next(tab["url"] for tab in self.contexts() if tab["context"] == self.context)

    def navigate(self, path, context=None):
        return self.call(
            "browsingContext.navigate", context=context or self.context,
            url=fixture_url(self.origin, path), wait="complete",
        )

    def value(self, expression, context=None):
        try:
            response = self.call(
                "script.evaluate", expression=expression,
                target={"context": context or self.context}, awaitPromise=False,
            )
        except RuntimeError as error:
            # A real click can start an asynchronous navigation. The BiDi smoke
            # client exposes command errors as strings rather than typed results.
            if str(error) == "script.evaluate: invalid argument: the context's document is still loading":
                raise DocumentLoading("document is still loading") from error
            raise
        if response["type"] == "exception":
            raise WorkflowFailure(f"{expression}: {response['exceptionDetails']['text']}")
        return response["result"].get("value")

    def text(self, selector, context=None):
        return self.value(f"document.querySelector({json.dumps(selector)})?.textContent.trim()", context)

    def click(self, selector):
        nodes = self.call(
            "browsingContext.locateNodes", context=self.context,
            locator={"type": "css", "value": selector},
        )["nodes"]
        expect(f"matches for {selector}", len(nodes), 1)
        self.call(
            "input.performActions", context=self.context,
            actions=[{
                "type": "pointer", "id": "mouse",
                "actions": [
                    {"type": "pointerMove", "x": 0, "y": 0, "origin": {
                        "type": "element", "element": {"sharedId": nodes[0]["sharedId"]},
                    }},
                    {"type": "pointerDown", "button": 0},
                    {"type": "pointerUp", "button": 0},
                ],
            }],
        )

    def type_text(self, text):
        actions = [
            {"type": action, "value": character}
            for character in text for action in ("keyDown", "keyUp")
        ]
        self.call(
            "input.performActions", context=self.context,
            actions=[{"type": "key", "id": "keyboard", "actions": actions}],
        )

    def scroll_down(self, pixels):
        self.call(
            "input.performActions", context=self.context,
            actions=[{
                "type": "wheel", "id": "wheel",
                "actions": [{"type": "scroll", "x": 180, "y": 240, "deltaX": 0, "deltaY": pixels}],
            }],
        )


def navigation_and_back(browser):
    browser.navigate("index.html")
    expect("index content", browser.text("h1"), "Reading list")
    browser.click("#article")
    wait_for("article content", lambda: browser.text("h1"), "A short article")
    browser.call("browsingContext.traverseHistory", context=browser.context, delta=-1)
    expect("index after going back", browser.text("h1"), "Reading list")


def sign_in(browser):
    browser.navigate("sign-in.html")
    browser.click("#account-name")
    browser.type_text("otlyra")
    browser.click("#sign-in")
    wait_for("server accepted the sign-in", lambda: browser.text("h1"), "Signed in as otlyra")
    browser.navigate("article.html")
    reopened = browser.call("browsingContext.create", type="tab")["context"]
    browser.navigate("account.html", reopened)
    expect("the reopened site sees the session cookie", browser.text("h1", reopened), "Signed in as otlyra")


def signed_out(browser):
    browser.navigate("account.html")
    expect("a new disposable session does not share the sign-in", browser.text("h1"), "Signed out")


def sign_in_and_reopen(launch):
    launch(sign_in)
    launch(signed_out)


def form_validation(browser):
    browser.navigate("form.html")
    browser.click("#continue")
    expect("empty form feedback", browser.text("#feedback"), "Enter a display name.")
    browser.click("#display-name")
    browser.type_text("otlyra")
    expect("field value", browser.value("document.querySelector('#display-name').value"), "otlyra")
    browser.click("#continue")
    wait_for("submitted name", lambda: browser.text("#confirmation"), "Saved: otlyra")


def embedded_frame_keyboard(browser):
    browser.navigate("embedded-frame.html")
    wait_for("child document is running", lambda: browser.fixtures.saw("/frame-event.json?ready=1"), True)
    browser.click("#embedded-form")
    browser.type_text("frame")
    try:
        wait_for(
            "child input received the typed text",
            lambda: browser.fixtures.saw("/frame-event.json?input=frame"), True, seconds=2,
        )
    except WaitExpired as error:
        if all(not tab["children"] for tab in browser.contexts()):
            raise CapabilityGap(
                "iframe-input-unrouted",
                "the child loaded, but no frame context or keyboard input was observed",
            ) from error
        raise WorkflowFailure(str(error)) from error


def modules_and_fetch(browser):
    browser.navigate("modules.html")
    wait_for("imported module rendered fetched data", lambda: browser.text("#result"), "2 notes: pear, plum")


def long_page(browser):
    browser.navigate("long-page.html")
    expect("long page starts at the top", browser.value("scrollY"), 0)
    browser.scroll_down(740)
    wait_for("wheel moved the page", lambda: browser.value("scrollY > 500"), True)
    position = browser.value("scrollY")
    browser.navigate("article.html")
    browser.call("browsingContext.traverseHistory", context=browser.context, delta=-1)
    expect("Back returned to the long page", browser.text("h1"), "A long reading list")
    wait_for("Back restored the scroll position", lambda: browser.value("scrollY"), position)


def file_download(browser):
    browser.call(
        "browser.setDownloadBehavior",
        downloadBehavior={"type": "allowed", "destinationFolder": str(browser.downloads)},
    )
    browser.navigate("download.html")
    browser.click("#download")
    output = browser.downloads / "journey-note.txt"
    wait_for("the file was saved", output.is_file, True)
    expect("saved attachment bytes", output.read_bytes(), (FIXTURES / output.name).read_bytes())


def many_tabs(browser):
    opened = {browser.context: 1}
    browser.navigate("tab.html?n=1")
    for number in range(2, 21):
        context = browser.call("browsingContext.create", type="tab")["context"]
        opened[context] = number
        browser.navigate(f"tab.html?n={number}", context)
    expect(
        "20 distinct tabs with the requested URLs",
        {tab["context"]: tab["url"] for tab in browser.contexts()},
        {context: f"{browser.origin}/tab.html?n={number}" for context, number in opened.items()},
    )
    for context, number in opened.items():
        if number in (1, 10, 20):
            browser.call("browsingContext.activate", context=context)
            expect(f"content after selecting tab {number}", browser.text("h1", context), f"Notebook {number}")
    browser.call("browsingContext.close", context=browser.context)
    expect(
        "only the requested tab was closed",
        {tab["context"] for tab in browser.contexts()},
        set(opened) - {browser.context},
    )


def windowed_headless_parity(launch):
    def probe(browser, window):
        modules_and_fetch(browser)
        if window:
            screenshot = browser.call("otlyra:captureWindow")
            expect("windowed session produced a composited frame", screenshot["frames"] > 0, True)
            expect("windowed session returned a PNG", screenshot["data"].startswith("iVBORw0KGgo"), True)
        return browser.text("h1"), browser.text("#result"), browser.current_url()

    headless = launch(functools.partial(probe, window=False))
    windowed = launch(functools.partial(probe, window=True), window=True)
    expect("page results in headless and offscreen windowed sessions", windowed, headless)


def one_session(workflow):
    return lambda launch: launch(workflow)


WORKFLOWS = {
    "navigation-and-back": one_session(navigation_and_back),
    "sign-in-and-reopen": sign_in_and_reopen,
    "form-validation": one_session(form_validation),
    "embedded-frame-keyboard": one_session(embedded_frame_keyboard),
    "modules-and-fetch": one_session(modules_and_fetch),
    "long-page": one_session(long_page),
    "file-download": one_session(file_download),
    "20-tabs": one_session(many_tabs),
    "crash-recovery": None,
    "windowed-headless-parity": windowed_headless_parity,
}


# Only these exact skips are accepted. A passing probe with a stale entry
# fails --check until the entry is removed; --record always reports the result.
EXPECTED_GAPS = {
    "crash-recovery": ("not_implemented", "session-crash-recovery-fixture-missing"),
}
UNIMPLEMENTED = {"crash-recovery": "session-crash-recovery-fixture-missing"}
OFFSCREEN_OPT_IN = "offscreen-window-not-requested"


@contextlib.contextmanager
def browser_session(binary, fixtures, window=False, profile=None):
    with tempfile.TemporaryDirectory(prefix="otlyra-journey-") as temporary:
        directory = pathlib.Path(temporary)
        downloads = directory / "downloads"
        downloads.mkdir()
        args = [str(binary), "--no-secrets", "--bidi", "0"]
        if window:
            args.append("--window")
        with subprocess.Popen(
            args,
            stdout=subprocess.PIPE,
            env=browser_env(directory / "profile" if profile is None else profile, downloads),
        ) as process:
            client = None
            closing = False
            try:
                client = bidi.Client(read_bidi_url(process.stdout))
                client.sock.settimeout(TIMEOUT)
                client.call("session.new", {"capabilities": {}})
                yield Browser(client, fixtures, downloads)
                closing = True
                client.call("browser.close", {})
                if process.wait(timeout=TIMEOUT) != 0:
                    raise BrowserExit(f"browser exited with code {process.returncode} during shutdown")
            except Exception as error:
                if not closing and process.poll() is not None:
                    raise BrowserExit(f"browser exited with code {process.returncode}: {error}") from error
                raise
            finally:
                if client is not None:
                    client.sock.close()
                if process.poll() is None:
                    with contextlib.suppress(ProcessLookupError):
                        process.kill()
                    process.wait()


def drive(binary, fixtures, workflow, window=False, profile=None):
    with browser_session(binary, fixtures, window, profile) as browser:
        try:
            return workflow(browser)
        except CapabilityGap as error:
            # A completed capability probe still gets a normal browser shutdown.
            gap = error
    raise gap


def runner_isolation(launch, origin):
    with tempfile.TemporaryDirectory(prefix="otlyra-journey-isolation-") as directory:
        profile = pathlib.Path(directory) / "mock-regular-profile"
        profile.mkdir()
        (profile / "preferences.toml").write_text(
            f'on_start = "home"\nhome = "{fixture_url(origin, "article.html")}"\n', encoding="utf-8",
        )
        (profile / "local-storage.tsv").write_text(
            f"{origin}\tjourney-isolation\tregular-profile-marker\n", encoding="utf-8",
        )

        def snapshot():
            entries = {}
            for path in profile.rglob("*"):
                kind = "symlink" if path.is_symlink() else "file" if path.is_file() else "other"
                entries[path.relative_to(profile)] = (kind, path.read_bytes() if kind == "file" else None)
            return entries

        before = snapshot()

        def trace(browser, write):
            expect("startup network trace", browser.call("otlyra:network")["requests"], [])
            try:
                # Exercise the guard without letting a failure send a browser command.
                fixture_url(origin, "https://outside.invalid/")
            except ValueError:
                pass
            else:
                raise WorkflowFailure("fixture navigation accepted an external URL")
            browser.navigate("index.html")
            expect("a local fixture was loaded", browser.text("h1"), "Reading list")
            expect("storage in a fresh session", browser.value("localStorage.getItem('journey-isolation')"), None)
            if write:
                browser.value("localStorage.setItem('journey-isolation', 'disposable-marker')")
                expect(
                    "storage within the disposable session",
                    browser.value("localStorage.getItem('journey-isolation')"), "disposable-marker",
                )
            routes = [(request["method"], request["url"]) for request in browser.call("otlyra:network")["requests"]]
            expect("browser network trace", routes, [("GET", fixture_url(origin, "index.html"))])
            return ["GET /index.html"]

        first = launch(functools.partial(trace, write=True), profile=profile)
        expect("seeded profile after the first session", snapshot(), before)
        second = launch(functools.partial(trace, write=False), profile=profile)
        expect("seeded profile after the second session", snapshot(), before)
        return {
            "startup_requests_per_session": [0, 0],
            "fixture_trace_per_session": [first, second],
            "seeded_profile_unchanged": True,
            "storage_not_shared": True,
            "external_url_rejected_by_runner": True,
        }


def collect(workflows, execute, enable_windowed=False):
    results = []
    for name, workflow in workflows.items():
        start = time.monotonic()
        detail = None
        gap_key = None
        observations = None
        if workflow is None:
            status, gap_key = "not_implemented", UNIMPLEMENTED.get(name)
        elif workflow is windowed_headless_parity and not enable_windowed:
            status, detail = "opt_in_required", "rerun with --windowed-parity"
            gap_key = OFFSCREEN_OPT_IN
        else:
            try:
                observations = execute(workflow)
                status = "pass"
            except WorkflowFailure as error:
                status, detail = "workflow_failure", str(error)
            except CapabilityGap as error:
                status, detail = "capability_gap", str(error)
                gap_key = error.key
            except (TimeoutError, subprocess.TimeoutExpired) as error:
                status, detail = "timeout", str(error)
            except BrowserExit as error:
                status, detail = "browser_exit", str(error)
            except (DocumentLoading, RuntimeError, ValueError, OSError, LookupError, TypeError) as error:
                status, detail = "harness_error", str(error)
        entry = {
            "name": name, "status": status, "detail": detail,
            "elapsed_ms": round((time.monotonic() - start) * 1000),
        }
        if gap_key is not None:
            entry["gap_key"] = gap_key
        if observations is not None:
            entry["observations"] = observations
        results.append(entry)
    return results


def check_problems(results, windowed_requested=False):
    problems = []
    passed = 0
    for row in results:
        name, status = row["name"], row["status"]
        key = row.get("gap_key")
        expected = EXPECTED_GAPS.get(name)
        if status == "pass":
            passed += 1
            if expected is not None:
                problems.append(f"{name}: passed; remove stale expected gap {expected[1]!r}")
        elif status == "opt_in_required":
            if name != "windowed-headless-parity" or key != OFFSCREEN_OPT_IN or windowed_requested:
                problems.append(f"{name}: unexpected opt-in skip {key!r}")
        elif status in {"not_implemented", "capability_gap"}:
            if key is None or expected != (status, key):
                problems.append(f"{name}: unexpected gap ({status}, {key!r}); expected {expected!r}")
        else:
            problems.append(f"{name}: {status}")
    if not passed:
        problems.append("no selected journey passed")
    return problems


def exit_status(results, record, windowed_requested=False):
    if not record:
        return int(bool(check_problems(results, windowed_requested)))
    statuses = {row["status"] for row in results}
    if statuses & {"timeout", "browser_exit", "harness_error"}:
        return 1
    return int(not (statuses & {"pass", "workflow_failure", "capability_gap"}))


def binary_hash(binary):
    digest = hashlib.sha256()
    with binary.open("rb") as file:
        for chunk in iter(lambda: file.read(1024 * 1024), b""):
            digest.update(chunk)
    return digest.hexdigest()


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", required=True, type=pathlib.Path)
    mode = parser.add_mutually_exclusive_group(required=True)
    mode.add_argument("--record", action="store_true", help="record observed outcomes, including mismatches")
    mode.add_argument("--check", action="store_true", help="require all selected supported workflows to pass")
    parser.add_argument("--journey", choices=WORKFLOWS, action="append", help="run only the named journey (repeatable)")
    parser.add_argument("--windowed-parity", action="store_true", help="opt in to the offscreen --window comparison")
    parser.add_argument("--isolation-only", action="store_true", help="trace profile and fixture access in two fresh sessions")
    parser.add_argument("--output", type=pathlib.Path, help=f"write JSON; --record defaults to {DEFAULT_REPORT}")
    args = parser.parse_args(argv)
    binary = args.binary.resolve()
    if not binary.is_file() or not os.access(binary, os.X_OK):
        parser.error(f"not an executable file: {binary}")
    if args.isolation_only and (args.journey or args.windowed_parity):
        parser.error("--isolation-only cannot be combined with --journey or --windowed-parity")

    default_report = DEFAULT_REPORT.with_name("browser-isolation-record.json") if args.isolation_only else DEFAULT_REPORT
    output = args.output or (default_report if args.record else None)
    try:
        with serve_fixtures() as fixtures:
            launch = functools.partial(drive, binary, fixtures)
            selected = {
                name: workflow for name, workflow in WORKFLOWS.items()
                if args.journey is None or name in args.journey
            }
            if args.isolation_only:
                selected = {"runner-isolation": functools.partial(runner_isolation, origin=fixtures.origin)}
            results = collect(selected, lambda workflow: workflow(launch), args.windowed_parity)
        for result in results:
            detail = f": {result['detail']}" if result["detail"] else ""
            gap = f" [{result['gap_key']}]" if "gap_key" in result else ""
            print(f"{result['status']:>16}  {result['name']}{gap}{detail}")
        if args.check:
            for problem in check_problems(results, args.windowed_parity):
                print(f"check: {problem}", file=sys.stderr)
        if output is not None:
            report = {
                "schema_version": 1,
                "mode": "record" if args.record else "check",
                "browser_mode": "headless-and-offscreen-window-bidi" if args.windowed_parity else "headless-bidi",
                "binary": str(binary),
                "binary_sha256": binary_hash(binary),
                "system": platform.system(),
                "system_version": platform.mac_ver()[0] or platform.release(),
                "architecture": platform.machine(),
                "results": results,
            }
            output.parent.mkdir(parents=True, exist_ok=True)
            output.write_text(json.dumps(report, indent=2) + "\n", encoding="utf-8")
            print(f"Report: {output}")
    except OSError as error:
        print(f"browser-journeys: {error}", file=sys.stderr)
        return 2
    return exit_status(results, args.record, args.windowed_parity)


if __name__ == "__main__":
    sys.exit(main())
