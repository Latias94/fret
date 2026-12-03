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
            "fret-core": ["fret-base"],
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
            (line.split()[0], line.split()[-1])
            for line in stdout.getvalue().splitlines()
            if line.endswith(("[OK]", "[FAILED]")) and not line.strip().startswith("WGSL manifest")
        )
        self.assertEqual(
            statuses,
            {
                name: "[FAILED]" if name in dependencies else "[OK]"
                for packages in workspaces.values()
                for name in packages
            },
        )
        self.assertIn("disallowed internal dependencies ['fret-base']", stderr.getvalue())
        self.assertIn("forbidden external dependencies ['winit']", stderr.getvalue())

    def test_unregistered_wgsl_file_is_rejected(self):
        with patch.object(
            check_boundaries,
            "BUILTIN_WGSL_MANIFEST",
            check_boundaries.BUILTIN_WGSL_MANIFEST - {"src/shaders/glyph.wgsl"},
        ):
            stdout, stderr = StringIO(), StringIO()
            with redirect_stdout(stdout), redirect_stderr(stderr):
                self.assertEqual(check_boundaries.main(), 1)
        self.assertIn("WGSL manifest", stdout.getvalue())
        self.assertIn("[FAILED]", stdout.getvalue())
        self.assertIn("unregistered .wgsl files ['src/shaders/glyph.wgsl']", stderr.getvalue())
