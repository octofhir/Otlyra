#!/usr/bin/env python3
"""Run deterministic Otlyra browser workflows against loopback-only fixtures."""

import argparse
import contextlib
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
}

# Reuse the standard-library BiDi transport, as module-smoke.py does.
_spec = importlib.util.spec_from_file_location("bidi_smoke", TOOLS / "bidi-smoke.py")
bidi = importlib.util.module_from_spec(_spec)
_spec.loader.exec_module(bidi)


class WorkflowFailure(Exception):
    """The browser responded, but a workflow did not produce the expected result."""


class BrowserExit(Exception):
    """The browser exited before the runner asked it to."""


class DocumentLoading(Exception):
    """Otlyra has not committed a document that can be inspected yet."""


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
            raise TimeoutError(f"{label}: expected {expected!r}, last result {actual!r}")
        time.sleep(0.05)


class FixtureHandler(http.server.BaseHTTPRequestHandler):
    def log_message(self, *_):
        pass

    def do_GET(self):
        parsed = urllib.parse.urlsplit(self.path)
        name = parsed.path.removeprefix("/")
        if parsed.scheme or parsed.netloc or not re.fullmatch(r"[a-z][a-z0-9.-]*", name):
            self.send_error(404)
            return
        file = FIXTURES / name
        content_type = CONTENT_TYPES.get(file.suffix)
        if content_type is None or file.is_symlink() or not file.is_file():
            self.send_error(404)
            return
        body = file.read_bytes()
        self.send_response(200)
        self.send_header("Content-Type", content_type)
        self.send_header("Content-Length", str(len(body)))
        self.send_header("Cache-Control", "no-store")
        self.end_headers()
        self.wfile.write(body)


@contextlib.contextmanager
def serve_fixtures():
    with http.server.ThreadingHTTPServer((LOOPBACK, 0), FixtureHandler) as server:
        thread = threading.Thread(target=server.serve_forever, daemon=True)
        thread.start()
        try:
            yield f"http://{LOOPBACK}:{server.server_port}"
        finally:
            server.shutdown()
            thread.join()


def local_bidi_url(line):
    match = re.fullmatch(r"ws://127\.0\.0\.1:([1-9][0-9]{0,4})/session", line)
    if match is None or int(match[1]) > 65535:
        raise RuntimeError(f"expected a loopback BiDi endpoint, got {line!r}")
    return line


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


def browser_env(profile):
    proxies = {"http_proxy", "https_proxy", "all_proxy", "no_proxy"}
    env = {key: value for key, value in os.environ.items() if key.lower() not in proxies}
    env.update(OTLYRA_CONFIG_DIR=profile, OTLYRA_NO_KEYCHAIN="1", OTLYRA_LOG="error")
    return env


class Browser:
    def __init__(self, client, origin):
        self.client = client
        self.origin = origin
        context, = self.contexts()
        self.context = context["context"]

    def call(self, method, **params):
        return self.client.call(method, params)

    def contexts(self):
        return self.call("browsingContext.getTree")["contexts"]

    def navigate(self, path, context=None):
        # All paths are relative to the fixture server, never user-provided URLs.
        return self.call(
            "browsingContext.navigate", context=context or self.context,
            url=f"{self.origin}/{path}", wait="complete",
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


def navigation_and_back(browser):
    browser.navigate("index.html")
    expect("index content", browser.text("h1"), "Reading list")
    browser.click("#article")
    wait_for("article content", lambda: browser.text("h1"), "A short article")
    browser.call("browsingContext.traverseHistory", context=browser.context, delta=-1)
    expect("index after going back", browser.text("h1"), "Reading list")


def form_validation(browser):
    browser.navigate("form.html")
    browser.click("#continue")
    expect("empty form feedback", browser.text("#feedback"), "Enter a display name.")
    browser.click("#display-name")
    browser.type_text("otlyra")
    expect("field value", browser.value("document.querySelector('#display-name').value"), "otlyra")
    browser.click("#continue")
    wait_for("submitted name", lambda: browser.text("#confirmation"), "Saved: otlyra")


def modules_and_fetch(browser):
    browser.navigate("modules.html")
    wait_for("imported module rendered fetched data", lambda: browser.text("#result"), "2 notes: pear, plum")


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


WORKFLOWS = {
    "navigation-and-back": navigation_and_back,
    "sign-in-and-reopen": None,
    "form-validation": form_validation,
    "embedded-frame-keyboard": None,
    "modules-and-fetch": modules_and_fetch,
    "long-page": None,
    "file-download": None,
    "20-tabs": many_tabs,
    "crash-recovery": None,
    "windowed-headless-parity": None,
}


def drive(binary, origin, workflow):
    with tempfile.TemporaryDirectory(prefix="otlyra-journey-") as profile:
        with subprocess.Popen(
            [str(binary), "--no-secrets", "--bidi", "0"],
            stdout=subprocess.PIPE,
            env=browser_env(profile),
        ) as process:
            client = None
            closing = False
            try:
                client = bidi.Client(read_bidi_url(process.stdout))
                client.sock.settimeout(TIMEOUT)
                client.call("session.new", {"capabilities": {}})
                workflow(Browser(client, origin))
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


def collect(workflows, execute):
    results = []
    for name, workflow in workflows.items():
        start = time.monotonic()
        detail = None
        if workflow is None:
            status = "not_implemented"
        else:
            try:
                execute(workflow)
                status = "pass"
            except WorkflowFailure as error:
                status, detail = "workflow_failure", str(error)
            except (TimeoutError, subprocess.TimeoutExpired) as error:
                status, detail = "timeout", str(error)
            except BrowserExit as error:
                status, detail = "browser_exit", str(error)
            except (DocumentLoading, RuntimeError, ValueError, OSError, LookupError, TypeError) as error:
                status, detail = "harness_error", str(error)
        results.append({
            "name": name, "status": status, "detail": detail,
            "elapsed_ms": round((time.monotonic() - start) * 1000),
        })
    return results


def exit_status(results, record):
    attempted = [entry["status"] for entry in results if entry["status"] != "not_implemented"]
    allowed = {"pass", "workflow_failure"} if record else {"pass"}
    return int(not attempted or any(status not in allowed for status in attempted))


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
    mode.add_argument("--check", action="store_true", help="require every implemented workflow to pass")
    parser.add_argument("--output", type=pathlib.Path, help=f"write JSON; --record defaults to {DEFAULT_REPORT}")
    args = parser.parse_args(argv)
    binary = args.binary.resolve()
    if not binary.is_file() or not os.access(binary, os.X_OK):
        parser.error(f"not an executable file: {binary}")

    output = args.output or (DEFAULT_REPORT if args.record else None)
    try:
        with serve_fixtures() as origin:
            results = collect(WORKFLOWS, lambda workflow: drive(binary, origin, workflow))
        for result in results:
            detail = f": {result['detail']}" if result["detail"] else ""
            print(f"{result['status']:>16}  {result['name']}{detail}")
        if output is not None:
            report = {
                "schema_version": 1,
                "mode": "record" if args.record else "check",
                "browser_mode": "headless-bidi",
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
    return exit_status(results, args.record)


if __name__ == "__main__":
    sys.exit(main())
