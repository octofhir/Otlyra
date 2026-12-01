#!/usr/bin/env python3
"""Record a small set of pinned WPT Window variants in disposable Otlyra sessions."""

import argparse
from collections import Counter
import contextlib
from functools import partial
import hashlib
import html
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import importlib.util
import json
import os
import pathlib
import subprocess
import threading
import time
from types import SimpleNamespace
from urllib.parse import urlsplit


REVISION = "62499105bf7640eb75359b43fa4c19324941f158"
SOURCES = {
    "css/css-display/parsing/display-valid.html": "9a23175f6eb0b92727166e8cf9d6acbe990e78e49b4dee2d35240a148a93706b",
    "css/support/parsing-testcommon.js": "ac482e1e1908e9b98f8f1c4b2c457ec77ae5ad2baa074205c4b0f7812f4024b5",
    "fetch/api/basic/scheme-data.any.js": "373f502edad02da75f3f2051178a35d140a324aca407c2b4a52cf4c5f5bdcb87",
    "fetch/api/resources/utils.js": "b0471d45399909b060f9d36caca1346477c47852c280ac5a2fb4c3d7d85077aa",
    "html/semantics/forms/constraints/form-validation-checkValidity.html": "811ff87e0471c3167b8d3a92ac2af595290a13d2624cdd76ed84322e548b089d",
    "html/semantics/forms/constraints/support/validator.js": "38e7f8f9a32ea5fa9294fc0e7e8b827ae1905aef90dccd8d928e53f2c60956c4",
    "resources/testharness.js": "d2399236c2a09c429804ff2299ad6629e17e2b53f17a74dd341e936adb11ae3e",
    "resources/testharnessreport.js": "3777176fc736b0a78cf7617b9613b220f635daae7536ec7ebb99c61dbb525aae",
    "url/urlsearchparams-size.any.js": "cc17292db2bc179bd2629be9867ded0b413de399a6ce1fbf8943d012894cac94",
    "webstorage/storage_getitem.window.js": "a3001c874ea1bc3fd921787f8c998ab07b7c2f83dbafedf18f43f3d7007b10df",
}

# For these script tests only, supply the Window wrapper and the script imports
# named in each upstream META comment. The assertions and harness are unmodified.
WINDOW_WRAPPERS = {
    "fetch/api/basic/scheme-data.any.html": ["../resources/utils.js", "scheme-data.any.js"],
    "url/urlsearchparams-size.any.html": ["urlsearchparams-size.any.js"],
    "webstorage/storage_getitem.window.html": ["storage_getitem.window.js"],
}
TESTS = [
    "html/semantics/forms/constraints/form-validation-checkValidity.html",
    "url/urlsearchparams-size.any.html",
    "fetch/api/basic/scheme-data.any.html",
    "webstorage/storage_getitem.window.html",
    "css/css-display/parsing/display-valid.html",
]

# The upstream report script is the supported extension point for a runner.
# Keep testharness's assertion implementation and append only result reporting.
REPORTER = b"""
setup({output: false});
add_completion_callback((tests, harness) => {
    globalThis.otlyraWpt = JSON.stringify({
        status: harness.status,
        message: harness.message,
        tests: tests.map(test => ({name: test.name, status: test.status, message: test.message})),
    });
});
"""
STATUSES = {0: "pass", 1: "fail", 2: "timeout", 3: "not_run", 4: "precondition_failed"}
HARNESS_STATUSES = {2: "timeout", 3: "precondition_failed"}
TIMEOUT = 15


def verified_sources(root):
    assets = {}
    for path, digest in SOURCES.items():
        body = (root / path).read_bytes()
        if hashlib.sha256(body).hexdigest() != digest:
            raise ValueError(f"{path} does not match pinned WPT revision {REVISION}")
        assets[path] = body
    return assets


def served_assets(assets):
    assets = dict(assets)
    assets["resources/testharnessreport.js"] += REPORTER
    for path, scripts in WINDOW_WRAPPERS.items():
        includes = ["/resources/testharness.js", "/resources/testharnessreport.js", *scripts]
        assets[path] = (
            '<!doctype html><meta charset="utf-8"><title>WPT Window variant</title>'
            + "".join(f'<script src="{html.escape(source, quote=True)}"></script>' for source in includes)
        ).encode()
    return assets


class FixtureHandler(BaseHTTPRequestHandler):
    def __init__(self, *args, assets, **kwargs):
        self.assets = assets
        super().__init__(*args, **kwargs)

    def log_message(self, *_):
        pass

    def do_GET(self):
        request = urlsplit(self.path)
        path = request.path.removeprefix("/")
        if request.scheme or request.netloc or request.query or path not in self.assets:
            self.send_error(404)
            return
        body = self.assets[path]
        content_type = "text/javascript" if path.endswith(".js") else "text/html"
        self.send_response(200)
        self.send_header("Content-Type", content_type + "; charset=utf-8")
        self.send_header("Content-Length", str(len(body)))
        self.send_header("Cache-Control", "no-store")
        self.end_headers()
        self.wfile.write(body)


@contextlib.contextmanager
def serve(assets):
    with ThreadingHTTPServer(("127.0.0.1", 0), partial(FixtureHandler, assets=assets)) as server:
        thread = threading.Thread(target=server.serve_forever, daemon=True)
        thread.start()
        try:
            yield SimpleNamespace(origin=f"http://127.0.0.1:{server.server_port}")
        finally:
            server.shutdown()
            thread.join()


def read_result(path, report):
    result = json.loads(report)
    if result["status"] != 0:
        return {
            "path": path,
            "status": HARNESS_STATUSES.get(result["status"], "harness_error"),
            "detail": f"WPT harness status {result['status']}: {result.get('message')}",
        }
    tests = result["tests"]
    if not tests:
        raise ValueError("the WPT harness reported no tests")
    counts = dict(Counter(STATUSES[test["status"]] for test in tests))
    return {
        "path": path,
        "status": "pass" if counts.get("pass") == len(tests) else "test_failure",
        "counts": counts,
        "tests": tests,
    }


def run_test(browser, path):
    browser.navigate(path)
    deadline = time.monotonic() + TIMEOUT
    while True:
        report = browser.value("globalThis.otlyraWpt || null")
        if report is not None:
            return read_result(path, report)
        if time.monotonic() >= deadline:
            raise TimeoutError("no WPT completion callback")
        time.sleep(0.05)


def exit_status(results, record):
    allowed = {"pass", "test_failure"} if record else {"pass"}
    return int(not results or any(result["status"] not in allowed for result in results))


def load_journeys():
    spec = importlib.util.spec_from_file_location(
        "browser_journeys", pathlib.Path(__file__).with_name("browser-journeys.py"),
    )
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", type=pathlib.Path)
    parser.add_argument("--wpt", type=pathlib.Path, help="directory with the pinned WPT files")
    parser.add_argument("--output", type=pathlib.Path, help="write JSON with individual subtest results")
    mode = parser.add_mutually_exclusive_group(required=True)
    mode.add_argument("--list-sources", action="store_true", help="print the SHA-256 and path of each required file")
    mode.add_argument("--record", action="store_true", help="record subtest failures without failing the run")
    mode.add_argument("--check", action="store_true", help="require every subtest to pass")
    args = parser.parse_args(argv)
    if args.list_sources:
        for path, digest in SOURCES.items():
            print(f"{digest}  {path}")
        return 0
    if args.binary is None or args.wpt is None:
        parser.error("--binary and --wpt are required to run tests")
    binary = args.binary.resolve()
    if not binary.is_file() or not os.access(binary, os.X_OK):
        parser.error(f"not an executable file: {binary}")
    try:
        assets = served_assets(verified_sources(args.wpt))
        journeys = load_journeys()
    except (OSError, ValueError) as error:
        parser.exit(2, f"browser-wpt: {error}\n")

    results = []
    with serve(assets) as fixtures:
        for path in TESTS:
            try:
                result = journeys.drive(binary, fixtures, partial(run_test, path=path))
            except (TimeoutError, subprocess.TimeoutExpired) as error:
                result = {"path": path, "status": "timeout", "detail": str(error)}
            except journeys.BrowserExit as error:
                result = {"path": path, "status": "browser_exit", "detail": str(error)}
            except (OSError, RuntimeError, LookupError, TypeError, ValueError,
                    journeys.DocumentLoading, journeys.WorkflowFailure) as error:
                result = {"path": path, "status": "harness_error", "detail": str(error)}
            results.append(result)
            detail = result.get("detail") or ", ".join(
                f"{status}={count}" for status, count in sorted(result["counts"].items())
            )
            print(f'{result["status"]:>14}  {path}: {detail}')
    if args.output is not None:
        report = {"revision": REVISION, "binary_sha256": journeys.binary_hash(binary), "results": results}
        args.output.parent.mkdir(parents=True, exist_ok=True)
        args.output.write_text(json.dumps(report, indent=2) + "\n", encoding="utf-8")
    return exit_status(results, args.record)


if __name__ == "__main__":
    raise SystemExit(main())
