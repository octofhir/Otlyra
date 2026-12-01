#!/usr/bin/env python3
"""Protocol-free tests for the first-visible-frame report and permission gate."""

import contextlib
import importlib.util
import io
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest
from unittest import mock


SOURCE = Path(__file__).with_name("first-visible-frame.py")
SPEC = importlib.util.spec_from_file_location("first_visible_frame", SOURCE)
benchmark = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(benchmark)


class FirstVisibleFrame(unittest.TestCase):
    def test_pixel_is_relative_to_server_request(self):
        records = [
            {"event": "final-css", "ns": 3_000_000_000},
            {"event": "request:page.html", "ns": 1_000_000_000},
            {"event": "initial-css", "ns": 1_700_000_000, "previous_frame_ns": 1_685_000_000},
        ]
        report = benchmark.summarize(records, None)
        self.assertEqual(report["first_css_pixel_ms"], 700)
        self.assertEqual(report["first_css_marker"], "initial-css")
        self.assertEqual(report["events"][1]["previous_frame_ms_from_page_request"], 685)
        self.assertIn("ns", records[0])

    def test_final_state_can_be_the_first_captured_css(self):
        report = benchmark.summarize([
            {"event": "request:page.html", "ns": 10_000_000},
            {"event": "final-css", "ns": 100_000_000},
        ], None)
        self.assertEqual(report["first_css_marker"], "final-css")
        self.assertEqual(report["first_css_pixel_ms"], 90)

    def test_no_pixel_claim_without_capture_or_clock_origin(self):
        cases = [
            ([{"event": "request:page.html", "ns": 1}, {"event": "page-events-received", "ns": 2}], None),
            ([{"event": "final-css", "ns": 1}], None),
            ([{"event": "initial-css", "ns": 1}, {"event": "request:page.html", "ns": 2}], None),
            ([{"event": "request:page.html", "ns": 1}, {"event": "initial-css", "ns": 2}], "partial capture"),
            ([{"event": "request:page.html", "ns": 1}, {"event": "capture-ready", "ns": 2},
              {"event": "initial-css", "ns": 3}], None),
        ]
        for records, error in cases:
            with self.subTest(records=records, error=error):
                report = benchmark.summarize(records, error)
                self.assertIsNone(report["first_css_pixel_ms"])
                self.assertIsNone(report["first_css_marker"])

    def test_permission_denial_does_not_launch_browser(self):
        results = [subprocess.CompletedProcess([], 0), subprocess.CompletedProcess([], 2, "capture denied", "")]
        with tempfile.TemporaryDirectory() as temp:
            browser = Path(temp) / "browser"
            browser.touch()
            with (mock.patch.object(benchmark.platform, "system", return_value="Darwin"),
                  mock.patch.object(sys, "argv", [str(SOURCE), "otlyra", "--binary", str(browser)]),
                  mock.patch.object(benchmark.subprocess, "run", side_effect=results),
                  mock.patch.object(benchmark, "run") as run_browser,
                  contextlib.redirect_stdout(io.StringIO()),
                  contextlib.redirect_stderr(io.StringIO()) as stderr):
                self.assertEqual(benchmark.main(), 2)
                run_browser.assert_not_called()
                self.assertIn("capture denied", stderr.getvalue())


if __name__ == "__main__":
    unittest.main()
