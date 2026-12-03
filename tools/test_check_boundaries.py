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
        workspaces = {
            "Cargo.toml": check_boundaries.ALLOWED_INTERNAL_DEPS,
            "kits/Cargo.toml": check_boundaries.KIT_DEPS,
            "fuzz/Cargo.toml": {"fret-fuzz": set()},
        }

        def metadata(command, **_kwargs):
            manifest = command[-1]
            return json.dumps({"packages": [
                {
                    "name": name,
                    "manifest_path": (
                        check_boundaries.ROOT / "crates" / name / "Cargo.toml"
                        if manifest == "Cargo.toml" else
                        check_boundaries.ROOT / "kits" / name / "Cargo.toml"
                        if manifest == "kits/Cargo.toml" else
                        check_boundaries.ROOT / manifest
                    ),
                    "targets": [],
                    "dependencies": [
                        {"name": dependency, "kind": None}
                        for dependency in dependencies.get(name, [])
                    ],
                }
                for name in workspaces[manifest]
            ]}, default=str)

        stdout, stderr = StringIO(), StringIO()
        with patch.object(
            check_boundaries.subprocess,
            "check_output",
            side_effect=metadata,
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
                for packages in workspaces.values()
                for name in packages
            },
        )
        self.assertIn("disallowed internal dependencies ['fret-widgets']", stderr.getvalue())
        self.assertIn("forbidden external dependencies ['winit']", stderr.getvalue())
