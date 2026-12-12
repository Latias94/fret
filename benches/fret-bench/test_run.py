import contextlib
import io
import json
import sys
from pathlib import Path
from types import SimpleNamespace
import unittest
from unittest.mock import patch

sys.path.insert(0, str(Path(__file__).resolve().parent))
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

    def invoke_replay(self, data, *options):
        argv = ["run.py", "--replay", "samples.json", *options]
        errors = io.StringIO()
        with patch.object(Path, "read_text", return_value=json.dumps(data)), \
                patch("sys.argv", argv), patch.object(run, "write_reports") as write, \
                contextlib.redirect_stderr(errors):
            try:
                run.main()
            except SystemExit as error:
                status = error.code
            else:
                status = 0
        return status, errors.getvalue(), write.call_args.args[1] if write.called else None

    def replay(self, data, *options):
        status, errors, written = self.invoke_replay(data, *options)
        self.assertEqual(status, 0, errors)
        self.assertIsNotNone(written)
        return written

    def assert_replay_rejected(self, data, message, *options):
        status, errors, written = self.invoke_replay(data, *options)
        self.assertEqual(status, 2, errors)
        self.assertIn(message, errors)
        self.assertIsNone(written)

    def assert_budget_failed(self, data, *messages, allow_skips=False):
        options = ("--allow-skips",) if allow_skips else ()
        status, errors, written = self.invoke_replay(data, "--check-budgets", *options)
        self.assertEqual(status, 1, errors)
        for message in messages:
            self.assertIn(message, errors)
        self.assertEqual(written["frameworks"], data["frameworks"])
        return written

    def archive(self, framework="fret", *, samples=128, warmup=16):
        return {"environment": {"samples": samples, "warmup": warmup},
                "frameworks": {framework: {"workloads": self.results}}}

    def wave6_archive(self, framework, *results, samples=None):
        return {
            "receipt_version": 2,
            "environment": dict(samples=samples, warmup=16, captured_utc="test", machine="test",
                                cpu="test", platform="test", os_build="test", rustc="test",
                                host="test", base_head="test"),
            "versions": {framework: "0.2.0"},
            "frameworks": {framework: dict(cases=[result["id"] for result in results],
                                           workloads=list(results), stripped_bytes=1,
                                           sha256="test", build=None)},
        }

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
        self.assert_budget_failed(data, "fret B4 is missing required GPU metrics", allow_skips=True)

    def test_collects_over_budget_b1(self):
        result = self.results[0]
        result["max_allocations"] = 1
        result["gpu_max"].update(draw_calls=3, instance_upload_bytes=736_145, uploaded_bytes=736_145)
        report = dict(framework="Fret", build_revision=0, workloads=[result])
        args = SimpleNamespace(samples=128, warmup=16, gui_backend="wgpu", scratch=Path("scratch"),
                               allow_skips=False)
        with patch.object(run.subprocess, "Popen") as popen, contextlib.redirect_stderr(io.StringIO()):
            process = popen.return_value.__enter__.return_value
            process.stdout = io.StringIO(json.dumps(report))
            process.wait.return_value = 0
            collected, = run.workloads(Path("fret"), "fret", ("B1",), args)
        del collected["process_window_utc"]
        self.assertEqual(collected, result)

    def test_reports_b1_budget_failures_only_in_check_mode(self):
        data = self.archive()
        self.replay(data, "--check-budgets")
        self.results[0]["max_allocations"] = 1
        self.results[0]["gpu_max"].update(draw_calls=3, instance_upload_bytes=736_145, uploaded_bytes=736_145)
        self.assertEqual(self.replay(data), data)
        self.assert_budget_failed(data, "fret B1 exceeded max_allocations (1 > 0)",
                                  "fret B1 exceeded draw_calls (3 > 2)",
                                  "fret B1 exceeded instance_upload_bytes (736145 > 736144)")

    def test_checks_b1_upload_budget_with_legacy_fallback(self):
        gpu = self.results[0]["gpu_max"]
        del gpu["instance_upload_bytes"]
        data = self.archive()
        self.replay(data, "--check-budgets")
        gpu["uploaded_bytes"] = 736_145
        self.assertEqual(self.replay(data), data)
        self.assert_budget_failed(data, "fret B1 exceeded uploaded_bytes (736145 > 736144)")
        gpu["instance_upload_bytes"] = 736_144
        self.replay(data, "--check-budgets")
        gpu["instance_upload_bytes"] = None
        self.assert_budget_failed(data, "fret B1 is missing instance_upload_bytes")

    def test_b1_replay_can_write_reports_when_both_upload_counters_are_missing(self):
        result = dict(id="B1", samples=128, p999_ms=1.0, scope="measured", window_seconds=1.0,
                      median_ms=1.0, p95_ms=1.0, p99_ms=1.0, max_ms=1.0, median_allocated_bytes=0,
                      median_allocations=0, max_allocations=0, rss_bytes=None, gpu_max={"draw_calls": 2})
        data = self.wave6_archive("fret", result, samples=128)
        written = self.assert_budget_failed(data, "fret B1 is missing instance_upload_bytes")
        self.assertIn("2 / —", run.markdown(written))

    def test_checks_b3_allocation_cap_in_replay(self):
        self.results[2]["max_allocations"] = 1
        data = self.archive()
        self.assertEqual(self.replay(data), data)
        self.assert_budget_failed(data, "fret B3 exceeded max_allocations (1 > 0)")

    def test_cli_requires_opt_in_before_writing_reports_with_skips(self):
        self.results[0] = dict(id="B1", reason="wgpu adapter unavailable", scope="skipped")
        data = self.archive()
        self.assert_replay_rejected(data, "wgpu adapter unavailable")
        self.assertIs(self.replay(data, "--allow-skips")["environment"]["allow_skips"], True)
        self.assert_budget_failed(data, "fret B1 skipped (wgpu adapter unavailable)", allow_skips=True)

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

    def test_checks_hud_budgets_and_preserves_audited_failures(self):
        telemetry = dict(id="HudTelemetry", samples=14_400, p999_ms=1.4535, max_allocated_bytes=0)
        reload = dict(id="HudReload5000", samples=1_024, p999_ms=4.0,
                      details=dict(publication_p99_ms=0.5, publication_max_ms=0.5))
        data = self.wave6_archive("fret-hud-bench", telemetry, reload)
        self.replay(data, "--check-budgets")

        telemetry["max_allocated_bytes"] = 46_039
        reload["p999_ms"] = 16.7175
        reload["details"].update(publication_p99_ms=18.7885, publication_max_ms=18.7885)
        self.assertEqual(self.replay(data), data)
        self.assert_budget_failed(data, "HudTelemetry exceeded max_allocated_bytes (46039 > 0)",
                                  "HudReload5000 exceeded p999_ms",
                                  "HudReload5000 exceeded publication_p99_ms (18.7885 > 0.5)",
                                  "HudReload5000 exceeded publication_max_ms (18.7885 > 0.5)")

    def test_checks_hud_scene_heap_budget(self):
        scene = dict(id="HudScene10k", samples=1_024, p999_ms=4.0, gpu_max={"draw_calls": 1},
                     details=dict(render_target={"adapter": "test"}, tree_heap_bytes=8_600_000))
        data = self.wave6_archive("fret-hud-bench", scene)
        self.replay(data, "--check-budgets")
        scene["details"].update(tree_heap_bytes=8_600_001, tree_heap_budget_bytes=9_000_000)
        self.assert_budget_failed(data, "HudScene10k exceeded tree_heap_bytes (8600001 > 8600000)")

    def test_hud_budget_check_reports_skips_and_missing_metrics(self):
        telemetry = dict(id="HudTelemetry", samples=14_400, p999_ms=1.0, scope="measured",
                         window_seconds=60.0, median_ms=1.0, p95_ms=1.0, p99_ms=1.0, max_ms=1.0,
                         median_allocated_bytes=0, median_allocations=0, max_allocations=0,
                         rss_bytes=None, gpu_max=None)
        scene = dict(id="HudScene10k", reason="wgpu adapter unavailable", scope="skipped")
        data = self.wave6_archive("fret-hud-bench", telemetry, scene)
        self.assertIn("0 / —", run.markdown(self.replay(data, "--allow-skips")))
        written = self.assert_budget_failed(data, "HudTelemetry is missing max_allocated_bytes",
                                           "HudScene10k skipped (wgpu adapter unavailable)", allow_skips=True)
        self.assertIn("0 / —", run.markdown(written))

    def test_hud_budget_check_rejects_invalid_and_missing_publication_metrics(self):
        reload = dict(id="HudReload5000", samples=1_024, p999_ms=4.0,
                      details=dict(publication_p99_ms=False))
        data = self.wave6_archive("fret-hud-bench", reload)
        self.assert_budget_failed(data, "HudReload5000 has invalid publication_p99_ms (False)",
                                  "HudReload5000 is missing publication_max_ms")

    def test_budget_check_needs_an_applicable_workload(self):
        self.assert_budget_failed(self.archive("slint"), "The receipt has no workloads with budget checks")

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
