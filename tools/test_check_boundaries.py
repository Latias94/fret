"""Regression checks for per-crate dependency diagnostics."""

import json
import sys
import unittest
from contextlib import redirect_stderr, redirect_stdout
from io import StringIO
from pathlib import Path
from unittest.mock import patch

sys.path.insert(0, str(Path(__file__).resolve().parent))
import check_boundaries


class BoundaryReportTests(unittest.TestCase):
    def test_only_violating_crates_report_failed(self):
        dependencies = {
            "fret-core": ["fret-widgets"],
            "fret-data": ["winit"],
        }
        packages = [
            {
                "name": name,
                "dependencies": [
                    {"name": dependency, "kind": None}
                    for dependency in dependencies.get(name, [])
                ],
            }
            for name in check_boundaries.ALLOWED_INTERNAL_DEPS
        ]
        stdout, stderr = StringIO(), StringIO()
        with patch.object(
            check_boundaries.subprocess,
            "check_output",
            return_value=json.dumps({"packages": packages}),
        ):
            with redirect_stdout(stdout), redirect_stderr(stderr):
                self.assertEqual(check_boundaries.main(), 1)
        statuses = dict(
            line.split()
            for line in stdout.getvalue().splitlines()
            if line.endswith(("[OK]", "[FAILED]"))
        )
        self.assertEqual(
            statuses,
            {
                name: "[FAILED]" if name in dependencies else "[OK]"
                for name in check_boundaries.ALLOWED_INTERNAL_DEPS
            },
        )
        self.assertIn("disallowed internal dependencies ['fret-widgets']", stderr.getvalue())
        self.assertIn("forbidden external dependencies ['winit']", stderr.getvalue())
