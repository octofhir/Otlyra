import hashlib
import importlib.util
import json
import pathlib
import tempfile
import unittest
from unittest.mock import patch


_spec = importlib.util.spec_from_file_location(
    "browser_wpt", pathlib.Path(__file__).with_name("browser-wpt.py"),
)
wpt = importlib.util.module_from_spec(_spec)
_spec.loader.exec_module(wpt)


class SourcesTest(unittest.TestCase):
    def test_pinned_input_is_read_verbatim_and_edits_are_rejected(self):
        body = b"upstream"
        with tempfile.TemporaryDirectory() as temp:
            path = pathlib.Path(temp) / "fixture.js"
            path.write_bytes(body)
            with patch.object(wpt, "SOURCES", {"fixture.js": hashlib.sha256(body).hexdigest()}):
                self.assertEqual(wpt.verified_sources(path.parent), {"fixture.js": body})
                path.write_bytes(b"edited")
                with self.assertRaisesRegex(ValueError, "pinned WPT revision"):
                    wpt.verified_sources(path.parent)

    def test_windows_include_metadata_scripts_without_modifying_test_sources(self):
        sources = {
            "resources/testharness.js": b"upstream harness",
            "resources/testharnessreport.js": b"upstream report",
            "fetch/api/basic/scheme-data.any.js": b"upstream test",
        }
        served = wpt.served_assets(sources)
        wrapper = served["fetch/api/basic/scheme-data.any.html"]
        self.assertIn(b'<script src="../resources/utils.js">', wrapper)
        self.assertIn(b'<script src="scheme-data.any.js">', wrapper)
        self.assertEqual(served["resources/testharness.js"], sources["resources/testharness.js"])
        self.assertEqual(served["fetch/api/basic/scheme-data.any.js"], b"upstream test")
        self.assertTrue(served["resources/testharnessreport.js"].endswith(wpt.REPORTER))
        self.assertEqual(sources["resources/testharnessreport.js"], b"upstream report")


class ResultsTest(unittest.TestCase):
    def test_record_accepts_assertion_failures_but_strict_check_does_not(self):
        data = {"status": 0, "tests": [{"status": 0}, {"status": 1}]}
        result = wpt.read_result("fixture.html", json.dumps(data))
        self.assertEqual(result["counts"], {"pass": 1, "fail": 1})
        self.assertEqual(result["status"], "test_failure")
        self.assertEqual(wpt.exit_status([result], record=True), 0)
        self.assertEqual(wpt.exit_status([result], record=False), 1)

    def test_empty_or_incomplete_completion_is_not_success(self):
        with self.assertRaisesRegex(ValueError, "no tests"):
            wpt.read_result("fixture.html", '{"status":0,"tests":[]}')
        result = wpt.read_result("fixture.html", '{"status":2,"message":"harness timeout"}')
        self.assertEqual(result["status"], "timeout")
        self.assertEqual(wpt.exit_status([result], record=True), 1)


if __name__ == "__main__":
    unittest.main()
