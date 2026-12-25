"""Offline regression checks for the strict source-line quality gate."""
import contextlib
import importlib.util
import io
import json
import tempfile
import unittest
from pathlib import Path

spec = importlib.util.spec_from_file_location(
    "gate", Path(__file__).with_name("check-coverage.py")
)
gate = importlib.util.module_from_spec(spec)
spec.loader.exec_module(gate)


class CoverageGateTest(unittest.TestCase):
    def evaluate(self, count, covered, files=None):
        with tempfile.TemporaryDirectory() as folder:
            path = Path(folder) / "coverage.json"
            path.write_text(
                json.dumps({"data": [{"totals": {"lines": {"count": count, "covered": covered}}, "files": files or []}]}),
                encoding="utf-8",
            )
            with contextlib.redirect_stdout(io.StringIO()) as report:
                passed = gate.check(path)
            return passed, report.getvalue()

    def test_equality_is_not_enough(self):
        self.assertFalse(self.evaluate(100, 70)[0])
        self.assertFalse(self.evaluate(100, 69)[0])
        self.assertTrue(self.evaluate(10000, 7001)[0])

    def test_invalid_data_cannot_pass(self):
        for count, covered in [(0, 0), (10, 11), (10, -1), (True, 1)]:
            with self.subTest(count=count, covered=covered):
                with self.assertRaises(ValueError):
                    self.evaluate(count, covered)

    def test_ranked_output_does_not_change_aggregate(self):
        passed, report = self.evaluate(100, 71, [
            {"filename": r"D:\a\src\a.rs", "summary": {"lines": {"count": 5, "covered": 1}}},
            {"filename": "/workspace/src/b.rs", "summary": {"lines": {"count": 30, "covered": 30}}},
        ])
        self.assertTrue(passed)
        self.assertIn("src/a.rs", report)
        self.assertNotIn("src/b.rs", report)


if __name__ == "__main__":
    unittest.main()
