"""Tests for the runner's reporting and loopback boundary, without a browser."""

import contextlib
import importlib.util
import io
import json
import os
import pathlib
import sys
import tempfile
import unittest
from unittest import mock

_spec = importlib.util.spec_from_file_location(
    "browser_journeys", pathlib.Path(__file__).with_name("browser-journeys.py"),
)
journeys = importlib.util.module_from_spec(_spec)
_spec.loader.exec_module(journeys)


class BrowserJourneysTests(unittest.TestCase):
    def test_only_the_local_websocket_endpoint_is_accepted(self):
        local = "ws://127.0.0.1:41234/session"
        self.assertEqual(journeys.local_bidi_url(local), local)
        for invalid in (
            "ws://127.0.0.1:0/session",
            "ws://127.0.0.1:65536/session",
            "ws://127.0.0.1:80@other.invalid/session",
            "ws://192.0.2.1:41234/session",
            "ws://127.0.0.1:41234/other",
            local + "?unexpected",
        ):
            with self.subTest(invalid=invalid), self.assertRaises(RuntimeError):
                journeys.local_bidi_url(invalid)

    def test_a_partial_startup_line_times_out(self):
        read_fd, write_fd = os.pipe()
        try:
            os.write(write_fd, b"ws://127.0.0.1:41234")
            with os.fdopen(read_fd, "rb") as output:
                with mock.patch.object(journeys, "TIMEOUT", 0.01):
                    with self.assertRaisesRegex(TimeoutError, "did not announce"):
                        journeys.read_bidi_url(output)
        finally:
            os.close(write_fd)

    def test_browser_environment_uses_the_supplied_profile_without_proxies(self):
        with mock.patch.dict(os.environ, {
            "OTLYRA_CONFIG_DIR": "/personal",
            "OTLYRA_NO_KEYCHAIN": "0",
            "HTTPS_PROXY": "unused",
            "http_proxy": "unused",
        }, clear=True):
            env = journeys.browser_env("/disposable")
        self.assertEqual(env["OTLYRA_CONFIG_DIR"], "/disposable")
        self.assertEqual(env["OTLYRA_NO_KEYCHAIN"], "1")
        self.assertNotIn("HTTPS_PROXY", env)
        self.assertNotIn("http_proxy", env)

    def test_poll_retries_loading_but_not_protocol_errors(self):
        read = mock.Mock(side_effect=[journeys.DocumentLoading(), "old", "new"])
        with mock.patch.object(journeys.time, "sleep"):
            journeys.wait_for("loaded", read, "new")
        self.assertEqual(read.call_count, 3)
        with self.assertRaisesRegex(RuntimeError, "bad response"):
            journeys.wait_for("loaded", mock.Mock(side_effect=RuntimeError("bad response")), "new")

    def test_results_distinguish_mismatches_timeouts_exits_and_unimplemented_work(self):
        marker = lambda: None
        workflows = dict.fromkeys(("success", "wrong", "slow", "exited", "tool"), marker)
        workflows["future"] = None
        execute = mock.Mock(side_effect=[
            None,
            journeys.WorkflowFailure("wrong text"),
            TimeoutError("no response"),
            journeys.BrowserExit("browser exited"),
            RuntimeError("protocol error"),
        ])
        results = journeys.collect(workflows, execute)
        self.assertEqual(execute.call_count, 5)
        self.assertEqual([result["status"] for result in results], [
            "pass", "workflow_failure", "timeout", "browser_exit", "harness_error", "not_implemented",
        ])
        self.assertEqual(results[1]["detail"], "wrong text")
        self.assertEqual(journeys.exit_status(results, record=True), 1)
        self.assertEqual(journeys.exit_status(results[-1:], record=False), 1)

    def test_record_writes_mismatches_without_accepting_them_in_check(self):
        with tempfile.TemporaryDirectory() as directory:
            output = pathlib.Path(directory) / "baseline.json"
            args = ["--binary", sys.executable, "--output", str(output)]
            with (
                mock.patch.object(journeys, "serve_fixtures", return_value=contextlib.nullcontext("origin")),
                mock.patch.object(journeys, "drive", side_effect=journeys.WorkflowFailure("wrong text")),
                mock.patch.object(journeys, "binary_hash", return_value="known-hash"),
                contextlib.redirect_stdout(io.StringIO()),
            ):
                self.assertEqual(journeys.main([*args, "--record"]), 0)
                self.assertEqual(journeys.main([*args, "--check"]), 1)
            report = json.loads(output.read_text())
            self.assertEqual(report["mode"], "check")
            self.assertEqual(report["binary_sha256"], "known-hash")
            self.assertIn("workflow_failure", [row["status"] for row in report["results"]])


if __name__ == "__main__":
    unittest.main()
