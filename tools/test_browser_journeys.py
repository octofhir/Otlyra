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

    def test_bad_fixture_urls_cannot_reach_the_bidi_client(self):
        client = mock.Mock()
        client.call.return_value = {"contexts": [{"context": "tab"}]}
        fixtures = mock.Mock(origin="http://127.0.0.1:41234")
        browser = journeys.Browser(client, fixtures, downloads=None)
        client.reset_mock()
        for origin, path in (
            (fixtures.origin, "https://outside.invalid/path"),
            (fixtures.origin, "//outside.invalid/path"),
            (fixtures.origin, "http://127.0.0.1:80/"),
            (fixtures.origin, "\\outside.invalid"),
            (fixtures.origin, "\nindex.html"),
            ("http://127.0.0.1:41234@outside.invalid", "index.html"),
            ("http://outside.invalid:41234", "index.html"),
        ):
            browser.origin = origin
            with self.subTest(origin=origin, path=path), self.assertRaises(ValueError):
                browser.navigate(path)
        client.call.assert_not_called()
        browser.origin = fixtures.origin
        browser.navigate("test/path.html?n=10")
        client.call.assert_called_once_with("browsingContext.navigate", {
            "context": "tab", "url": f"{fixtures.origin}/test/path.html?n=10", "wait": "complete",
        })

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

    def test_browser_environment_uses_supplied_profile_and_download_directories_without_proxies(self):
        with mock.patch.dict(os.environ, {
            "OTLYRA_CONFIG_DIR": "/personal",
            "OTLYRA_DOWNLOAD_DIR": "/personal-downloads",
            "OTLYRA_NO_KEYCHAIN": "0",
            "HTTPS_PROXY": "unused",
            "http_proxy": "unused",
        }, clear=True):
            env = journeys.browser_env("/disposable", "/downloads")
        self.assertEqual(env["OTLYRA_CONFIG_DIR"], "/disposable")
        self.assertEqual(env["OTLYRA_DOWNLOAD_DIR"], "/downloads")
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
        workflows = dict.fromkeys(("success", "wrong", "slow", "exited", "tool", "gap"), marker)
        workflows["future"] = None
        execute = mock.Mock(side_effect=[
            None,
            journeys.WorkflowFailure("wrong text"),
            TimeoutError("no response"),
            journeys.BrowserExit("browser exited"),
            RuntimeError("protocol error"),
            journeys.CapabilityGap("stable-key", "known gap"),
        ])
        results = journeys.collect(workflows, execute)
        self.assertEqual(execute.call_count, 6)
        self.assertEqual([result["status"] for result in results], [
            "pass", "workflow_failure", "timeout", "browser_exit", "harness_error", "capability_gap",
            "not_implemented",
        ])
        self.assertEqual(results[1]["detail"], "wrong text")
        self.assertEqual(results[5]["gap_key"], "stable-key")
        self.assertEqual(journeys.exit_status(results, record=True), 1)
        self.assertEqual(journeys.exit_status(results[-1:], record=False), 1)

    def test_only_a_gap_with_the_exact_name_status_and_key_is_accepted(self):
        gap = {"name": "sample-probe", "status": "capability_gap", "gap_key": "sample-gap"}
        passing = {"name": "long-page", "status": "pass"}
        with mock.patch.dict(journeys.EXPECTED_GAPS, {"sample-probe": ("capability_gap", "sample-gap")}):
            self.assertEqual(journeys.exit_status([gap], record=True), 0)
            self.assertEqual(journeys.exit_status([gap], record=False), 1)
            self.assertEqual(journeys.check_problems([passing, gap]), [])
            for changed in (
                dict(gap, name="new-journey"),
                dict(gap, status="not_implemented"),
                dict(gap, gap_key="different-key"),
                dict(gap, gap_key=None),
            ):
                with self.subTest(changed=changed):
                    self.assertIn("unexpected gap", journeys.check_problems([passing, changed])[0])

    def test_an_unexpected_pass_reports_the_stale_gap(self):
        result = {"name": "sample-probe", "status": "pass"}
        with mock.patch.dict(journeys.EXPECTED_GAPS, {"sample-probe": ("capability_gap", "sample-gap")}):
            self.assertEqual(journeys.exit_status([result], record=True), 0)
            self.assertEqual(journeys.check_problems([result]), [
                "sample-probe: passed; remove stale expected gap 'sample-gap'",
            ])

    def test_the_download_journey_requires_a_pass(self):
        self.assertEqual(journeys.check_problems([{"name": "file-download", "status": "pass"}]), [])
        failed = {"name": "file-download", "status": "capability_gap", "gap_key": "download-behavior-unimplemented"}
        self.assertIn("unexpected gap", journeys.check_problems([failed])[0])

    def test_opt_in_skip_is_accepted_only_when_windowed_mode_was_not_requested(self):
        rows = [
            {"name": "long-page", "status": "pass"},
            {"name": "windowed-headless-parity", "status": "opt_in_required", "gap_key": journeys.OFFSCREEN_OPT_IN},
        ]
        self.assertEqual(journeys.check_problems(rows), [])
        self.assertIn("unexpected opt-in skip", journeys.check_problems(rows, windowed_requested=True)[0])

    def test_successful_isolation_trace_is_written_in_the_report(self):
        with tempfile.TemporaryDirectory() as directory:
            output = pathlib.Path(directory) / "trace.json"
            args = ["--binary", sys.executable, "--check", "--isolation-only", "--output", str(output)]
            observations = {"startup_requests_per_session": [0, 0]}
            with (
                mock.patch.object(journeys, "serve_fixtures", return_value=contextlib.nullcontext(
                    mock.Mock(origin="http://127.0.0.1:41234"),
                )),
                mock.patch.object(journeys, "runner_isolation", return_value=observations) as trace,
                mock.patch.object(journeys, "binary_hash", return_value="known-hash"),
                contextlib.redirect_stdout(io.StringIO()),
            ):
                self.assertEqual(journeys.main(args), 0)
            trace.assert_called_once_with(mock.ANY, origin="http://127.0.0.1:41234")
            rows = json.loads(output.read_text())["results"]
            self.assertEqual(len(rows), 1)
            self.assertEqual(rows[0]["name"], "runner-isolation")
            self.assertEqual(rows[0]["observations"], observations)

    def test_sign_in_runs_before_the_check_in_another_process(self):
        launch = mock.Mock()
        journeys.sign_in_and_reopen(launch)
        self.assertEqual(launch.call_args_list, [
            mock.call(journeys.sign_in),
            mock.call(journeys.signed_out),
        ])

    def test_windowed_parity_is_not_run_without_opt_in(self):
        workflows = {"windowed-headless-parity": journeys.windowed_headless_parity}
        execute = mock.Mock()
        self.assertEqual(journeys.collect(workflows, execute)[0]["status"], "opt_in_required")
        execute.assert_not_called()
        self.assertEqual(
            journeys.collect(workflows, execute, enable_windowed=True)[0]["status"], "pass",
        )
        execute.assert_called_once_with(journeys.windowed_headless_parity)

    def test_record_writes_mismatches_without_accepting_them_in_check(self):
        with tempfile.TemporaryDirectory() as directory:
            output = pathlib.Path(directory) / "baseline.json"
            args = ["--binary", sys.executable, "--output", str(output)]
            with (
                mock.patch.object(journeys, "serve_fixtures", return_value=contextlib.nullcontext("origin")),
                mock.patch.object(journeys, "drive", side_effect=journeys.WorkflowFailure("wrong text")),
                mock.patch.object(journeys, "binary_hash", return_value="known-hash"),
                contextlib.redirect_stdout(io.StringIO()),
                contextlib.redirect_stderr(io.StringIO()),
            ):
                self.assertEqual(journeys.main([*args, "--record"]), 0)
                self.assertEqual(journeys.main([*args, "--check"]), 1)
            report = json.loads(output.read_text())
            self.assertEqual(report["mode"], "check")
            self.assertEqual(report["binary_sha256"], "known-hash")
            self.assertIn("workflow_failure", [row["status"] for row in report["results"]])


if __name__ == "__main__":
    unittest.main()
