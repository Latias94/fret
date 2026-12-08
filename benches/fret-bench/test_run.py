import contextlib
import io
import json
from pathlib import Path
import unittest
from unittest.mock import patch

import run


class ReleaseBenchmarks(unittest.TestCase):
    def setUp(self):
        self.results = [dict(id=case, samples=128, max_allocations=0) for case in run.WORKLOADS]
        for index in (0, 1, 3):
            self.results[index]["gpu_max"] = {
                "draw_calls": 2, "uploaded_bytes": 736_144, "instance_upload_bytes": 736_144,
            }

    def validate(self, **options):
        run.validate_workloads("fret", self.results, 128, **options)

    def replay(self, data, *options):
        argv = ["run.py", "--replay", "samples.json", *options]
        with patch.object(Path, "read_text", return_value=json.dumps(data)), \
                patch("sys.argv", argv), patch.object(run, "write_reports") as write:
            try:
                run.main()
            except SystemExit:
                write.assert_not_called()
                raise
            return write.call_args.args[1]

    def assert_replay_rejected(self, data, message, *options):
        errors = io.StringIO()
        with contextlib.redirect_stderr(errors), self.assertRaises(SystemExit) as error:
            self.replay(data, *options)
        self.assertEqual(error.exception.code, 2)
        self.assertIn(message, errors.getvalue())

    def archive(self, framework="fret", *, samples=128, warmup=16):
        return {"environment": {"samples": samples, "warmup": warmup},
                "frameworks": {framework: {"workloads": self.results}}}

    def test_accepts_complete_samples(self):
        self.validate()

    def test_rejects_skips_unless_explicitly_allowed(self):
        for index in (0, 1, 3):
            with self.subTest(case=run.WORKLOADS[index]):
                original = self.results[index]
                self.results[index] = dict(id=original["id"], reason="wgpu adapter unavailable")
                with self.assertRaisesRegex(ValueError, "wgpu adapter unavailable"):
                    self.validate()
                self.validate(allow_skips=True)
                self.results[index] = original

    def test_requires_every_workload(self):
        complete = self.results
        for index, case in enumerate(run.WORKLOADS):
            with self.subTest(case=case):
                self.results = complete[:index] + complete[index + 1:]
                with self.assertRaisesRegex(ValueError, f"missing.*{case}"):
                    self.validate()
                with self.assertRaises(ValueError):
                    self.validate(allow_skips=True)

    def test_rejects_wrong_sample_count(self):
        self.results[6]["samples"] = 127
        with self.assertRaisesRegex(ValueError, "B7.*128 samples"):
            self.validate(allow_skips=True)

    def test_requires_gpu_metrics_for_fret_gpu_workloads(self):
        for index in (0, 1, 3):
            result = self.results[index]
            valid = result["gpu_max"]
            for gpu in (None, {}, {"draw_calls": 0}):
                with self.subTest(case=result["id"], gpu=gpu):
                    result["gpu_max"] = gpu
                    with self.assertRaisesRegex(ValueError, f"{result['id']}.*GPU"):
                        self.validate()
            with self.subTest(case=result["id"], gpu="missing"):
                del result["gpu_max"]
                with self.assertRaisesRegex(ValueError, f"{result['id']}.*GPU"):
                    self.validate()
            result["gpu_max"] = valid

    def test_b4_cpu_only_requires_explicit_cli_opt_in(self):
        self.results[3] = {
            "id": "B4",
            "scope": "CPU window planning, NodePool, layout and draw extraction for a "
                     "100,000-row list and a dual-axis grid. No wgpu adapter available",
            "samples": 128, "median_ms": 1.2, "p95_ms": 1.3, "p99_ms": 1.4,
            "median_allocations": 0, "max_allocations": 0, "gpu_max": None, "rss_bytes": None,
        }
        data = self.archive()
        data["environment"]["allow_skips"] = True
        self.assert_replay_rejected(data, "fret B4")
        self.assertIs(self.replay(data, "--allow-skips")["environment"]["allow_skips"], True)

    def test_enforces_b1_draw_cap(self):
        for draws in (0, 3):
            with self.subTest(draws=draws):
                self.results[0]["gpu_max"]["draw_calls"] = draws
                with self.assertRaisesRegex(ValueError, "B1.*draw"):
                    self.validate()

    def test_enforces_b1_upload_budget_with_legacy_fallback(self):
        gpu = self.results[0]["gpu_max"]
        del gpu["instance_upload_bytes"]
        with self.assertRaisesRegex(ValueError, "B1.*instance_upload_bytes"):
            self.validate()
        self.validate(replay=True)
        gpu["uploaded_bytes"] = 1_000_000_000
        with self.assertRaisesRegex(ValueError, "B1.*736144"):
            self.validate(replay=True)
        gpu["instance_upload_bytes"] = 736_144
        self.validate()
        for value in (736_145, None):
            with self.subTest(instance_upload_bytes=value):
                gpu["instance_upload_bytes"] = value
                with self.assertRaisesRegex(ValueError, "B1.*instance_upload_bytes"):
                    self.validate()

    def test_enforces_b1_and_b3_allocation_caps(self):
        for index in (0, 2):
            with self.subTest(case=run.WORKLOADS[index]):
                self.results[index]["max_allocations"] = 1
                with self.assertRaisesRegex(ValueError, f"{run.WORKLOADS[index]}.*0 allocations"):
                    self.validate()
                self.results[index]["max_allocations"] = 0

    def test_cli_requires_opt_in_before_writing_reports_with_skips(self):
        self.results[0] = dict(id="B1", reason="wgpu adapter unavailable", scope="skipped")
        data = self.archive()
        self.assert_replay_rejected(data, "wgpu adapter unavailable")
        self.assertIs(self.replay(data, "--allow-skips")["environment"]["allow_skips"], True)

    def test_replay_requires_every_requested_framework(self):
        data = self.archive("slint")
        self.assert_replay_rejected(data, "fret", "--framework", "fret")
        self.assert_replay_rejected(data, "fret", "--framework", "slint", "--framework", "fret")

    def test_replay_validates_archive_warmup_and_sample_counts(self):
        for result in self.results:
            result["samples"] = 1
        self.assert_replay_rejected(self.archive(samples=1, warmup=0), "warmup")
        self.assert_replay_rejected(self.archive(samples=0), "samples")
        self.assert_replay_rejected(self.archive(samples=2), "expected 2 samples")
        self.assert_replay_rejected(self.archive(samples=2), "recorded 2 samples", "--samples", "1")

    def test_replay_markdown_uses_archive_counts(self):
        for result in self.results:
            result.update(samples=3, scope="measured", median_ms=1.0, p95_ms=1.0, p99_ms=1.0,
                          median_allocations=0, rss_bytes=None)
            result.setdefault("gpu_max", None)
        data = self.archive(samples=3, warmup=5)
        data["environment"].update(platform="test", cpu="test", rustc="test", jobs=4)
        data["versions"] = {"fret": "0.2.0"}
        data["frameworks"]["fret"]["build"] = None
        self.assertIn("3 samples and 5 warmup frames", run.markdown(self.replay(data)))

    def test_wave6_uses_case_specific_sample_counts(self):
        self.assertEqual(run.case_samples("GuiStartup", 16), 1)
        self.assertEqual(run.case_samples("HudTelemetry", None), 14_400)
        self.assertEqual(run.case_samples("HudTelemetry", 16), 16)
        self.assertEqual(run.case_samples("A11yIdleOn", None), 1024)

    def test_offscreen_receipt_requires_adapter_and_draw_metrics(self):
        result = {"id": "GuiStartup", "samples": 1, "gpu_max": {"draw_calls": 1}}
        with self.assertRaisesRegex(ValueError, "adapter metadata"):
            run.validate_workloads("gui-bench", [result], 16, expected=("GuiStartup",))
        result["details"] = {"render_target": {"adapter": "test"}}
        run.validate_workloads("gui-bench", [result], 16, expected=("GuiStartup",))

    def test_software_receipt_requires_explicit_backend_and_raster_work(self):
        target = {"backend": "fret-cpu", "commands_drawn_last_frame": 1,
                  "pixels_touched_last_frame": 1}
        result = {"id": "GuiStartup", "samples": 1, "gpu_max": None,
                  "details": {"render_target": target}}
        with self.assertRaisesRegex(ValueError, "GPU work"):
            run.validate_workloads("gui-bench", [result], 16, expected=("GuiStartup",))
        run.validate_workloads("gui-bench", [result], 16, expected=("GuiStartup",), gui_backend="cpu")
        target["pixels_touched_last_frame"] = 0
        with self.assertRaisesRegex(ValueError, "CPU raster work"):
            run.validate_workloads("gui-bench", [result], 16, expected=("GuiStartup",), gui_backend="cpu")

    def test_fretb_width_counts_shared_transitive_and_ignores_dev_deps(self):
        packages = ("consumer", *run.DIRECT_FRETB, "fret-syntax", "winit", "icu_properties")

        def edge(name, kind=None):
            return {"pkg": name, "dep_kinds": [{"kind": kind}]}

        deps = {
            "consumer": [edge(name) for name in run.DIRECT_FRETB],
            "fret-data": [edge("fret-core"), edge("fret-syntax")],
            "fret-core": [edge("icu_properties"), edge("winit", "dev")],
        }
        receipt = run.fretb_width({
            "packages": [{"id": name, "name": name} for name in packages],
            "resolve": {"root": "consumer", "nodes": [
                {"id": name, "deps": deps.get(name, [])} for name in packages
            ]},
        })
        self.assertEqual(receipt["dependencies"], 5)
        self.assertEqual(receipt["transitive_beyond_direct"], 2)
        self.assertEqual(receipt["fret_syntax_parents"], ["fret-data"])
        self.assertEqual(receipt["icu_packages"], ["icu_properties"])
        self.assertFalse(receipt["has_winit"])


if __name__ == "__main__":
    unittest.main()
