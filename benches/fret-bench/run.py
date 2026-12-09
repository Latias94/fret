#!/usr/bin/env python3
"""Run the isolated workload matrix and write JSON and Markdown from the same samples."""

import argparse
from datetime import datetime, timezone
import hashlib
import json
import math
import os
from pathlib import Path
import platform
import shutil
import subprocess
import sys
import tempfile
import time
import tomllib

ROOT = Path(__file__).resolve().parent
FRAMEWORKS = ("fret", "egui", "slint", "gpui")
WORKLOADS = tuple(f"B{i}" for i in range(1, 8))
MATCHED = ("PageSwitchCold", "Retained10k", "List10k", "Wires1000")
A11Y = ("A11yIdleOff", "A11yIdleOn", "A11yScroll100kOff", "A11yScroll100kOn")
MATRIX = {
    "fret": MATCHED + A11Y + ("FixedFoldCold", "ScalarDirect", "Scalar2PC"),
    "egui": MATCHED + A11Y,
    "bevy_ui": MATCHED,
}
GUI = {"gui-bench": ("GuiStartup", "GuiApp30", "GuiApp300", "GuiApp3000", "GuiList10k", "GuiList1m", "GuiResize")}
HUD = {"fret-hud-bench": ("HudTelemetry", "HudScene10k", "HudReload5000", "HudRejectFretb")}
SUITES = {"legacy": dict.fromkeys(FRAMEWORKS, WORKLOADS), "matrix": MATRIX, "gui": GUI, "hud": HUD,
          "wave6": MATRIX | GUI | HUD}
FRET_GPU_WORKLOADS = ("B1", "B2", "B4")
B1_BUDGET = json.loads((ROOT / "b1.json").read_text(encoding="utf-8"))["budget"]
HUD_FRAME_BUDGET_MS = 1000 / 240
DIRECT_FRETB = ("fret-core", "fret-data", "fret-render")
EXE = ".exe" if os.name == "nt" else ""


def utc_now():
    return datetime.now(timezone.utc).isoformat(timespec="milliseconds")


def load_average():
    try:
        return [round(value, 2) for value in os.getloadavg()]
    except (AttributeError, OSError):
        return None


def cargo_env(args, target, *, recache=False):
    wrapper = os.environ.get("RUSTC_WRAPPER") or shutil.which("sccache")
    if not wrapper:
        raise ValueError("Cargo builds require sccache. Set RUSTC_WRAPPER to its executable")
    return os.environ | {
        "CARGO_TARGET_DIR": str(target),
        "CARGO_INCREMENTAL": "0", "RUSTC_WRAPPER": wrapper,
        "TMPDIR": str(args.scratch), "TMP": str(args.scratch), "TEMP": str(args.scratch),
    } | ({"SCCACHE_RECACHE": "1"} if recache else {})


def build(source, target, framework, args):
    env = cargo_env(args, target)
    if framework == "gui-bench" and args.gui_backend == "cpu":
        feature = "gui_cpu"
    else:
        feature = "fret" if framework in (*GUI, *HUD) else framework
    command = ["cargo", "build", "--locked", "--release", "--features", feature, "--bin", framework]
    if args.jobs is not None:
        command += ["--jobs", str(args.jobs)]
    start = time.perf_counter()
    subprocess.run(command, cwd=source, env=env, check=True)
    return target / "release" / (framework + EXE), time.perf_counter() - start


def case_samples(case, samples):
    if case == "GuiStartup":
        return 1
    if samples is not None:
        return samples
    if case == "HudTelemetry":
        return 14_400
    return 128 if case in WORKLOADS else 1_024


def binary_env(case, args):
    return os.environ | {
        "FRET_BENCH_WORKLOAD": case, "FRET_BENCH_SAMPLES": str(case_samples(case, args.samples)),
        "FRET_BENCH_WARMUP": str(args.warmup), "FRET_BENCH_STARTUP_MARKER": "1",
        "FRET_BENCH_GUI_BACKEND": args.gui_backend,
        "TMPDIR": str(args.scratch), "TMP": str(args.scratch), "TEMP": str(args.scratch),
    }


def validate_workloads(framework, results, samples, *, allow_skips=False,
                       expected=WORKLOADS, gui_backend="wgpu"):
    ids = {result.get("id") for result in results}
    if missing := set(expected) - ids:
        raise ValueError(f"{framework}: missing workloads {', '.join(sorted(missing))}")
    if len(results) != len(expected) or ids != set(expected):
        raise ValueError(f"{framework}: unexpected or duplicate workloads")
    for result in results:
        case = result["id"]
        if "reason" in result:
            if not allow_skips:
                raise ValueError(f"{framework} {case} skipped: {result['reason']}")
            continue
        actual_samples = result.get("samples")
        expected_samples = case_samples(case, samples)
        if type(actual_samples) is not int or actual_samples != expected_samples:
            raise ValueError(f"{framework} {case}: expected {expected_samples} samples, got {actual_samples}")
        if framework in GUI and gui_backend == "cpu":
            target = result.get("details", {}).get("render_target", {})
            if (target.get("backend") != "fret-cpu" or target.get("commands_drawn_last_frame", 0) < 1
                    or target.get("pixels_touched_last_frame", 0) < 1 or result.get("gpu_max") is not None):
                raise ValueError(f"{framework} {case}: missing evaluated CPU raster work or incorrect backend")
        elif framework in GUI or case == "HudScene10k":
            gpu = result.get("gpu_max") or {}
            if gpu.get("draw_calls", 0) < 1 or not result.get("details", {}).get("render_target", {}).get("adapter"):
                raise ValueError(f"{framework} {case}: missing evaluated GPU work or adapter metadata")
        if framework != "fret" or case not in FRET_GPU_WORKLOADS:
            continue
        gpu = result.get("gpu_max")
        if gpu is None and allow_skips:
            continue
        draws = gpu.get("draw_calls") if isinstance(gpu, dict) else None
        if type(draws) is not int or draws < 1:
            raise ValueError(f"{framework} {case}: missing or invalid GPU draw metrics (got {draws} draw calls)")


def budget_metrics(framework, result, *, replay):
    case = result["id"]
    if framework == "fret":
        if case == "B1":
            gpu = result["gpu_max"]
            upload = "instance_upload_bytes"
            if replay and upload not in gpu and "uploaded_bytes" in gpu:
                upload = "uploaded_bytes"
            return [
                ("max_allocations", result.get("max_allocations"), B1_BUDGET["max_allocations"]),
                ("draw_calls", gpu.get("draw_calls"), B1_BUDGET["draw_calls"]),
                (upload, gpu.get(upload), B1_BUDGET["instance_upload_bytes"]),
            ]
        if case == "B3":
            return [("max_allocations", result.get("max_allocations"), 0)]
        return []

    metrics = [("p999_ms", result.get("p999_ms"), HUD_FRAME_BUDGET_MS)]
    details = result.get("details")
    if not isinstance(details, dict):
        details = {}
    if case == "HudTelemetry":
        metrics.append(("max_allocated_bytes", result.get("max_allocated_bytes"), 0))
    elif case == "HudScene10k":
        metrics.append(("tree_heap_bytes", details.get("tree_heap_bytes"), 8_600_000))
    elif case == "HudReload5000":
        metrics += [(metric, details.get(metric), 0.5) for metric in ("publication_p99_ms", "publication_max_ms")]
    return metrics


def budget_failures(data, *, replay):
    checked = False
    failures = []
    for framework, suite in data["frameworks"].items():
        for result in suite["workloads"]:
            case = result["id"]
            requires_gpu = framework == "fret" and case in FRET_GPU_WORKLOADS
            if not (requires_gpu or (framework == "fret" and case == "B3") or framework in HUD):
                continue
            checked = True
            label = f"{framework} {case}"
            if "reason" in result:
                failures.append(f"{label} skipped ({result['reason']})")
                continue
            if requires_gpu and result.get("gpu_max") is None:
                failures.append(f"{label} is missing required GPU metrics")
                continue
            for metric, value, limit in budget_metrics(framework, result, replay=replay):
                valid = type(value) is int or (
                    type(limit) is float and type(value) is float and math.isfinite(value)
                )
                if value is None:
                    failures.append(f"{label} is missing {metric}")
                elif not valid or value < 0:
                    failures.append(f"{label} has invalid {metric} ({value})")
                elif value > limit:
                    failures.append(f"{label} exceeded {metric} ({value} > {limit})")
    if not checked:
        failures.append("The receipt has no workloads with budget checks")
    return failures


def workloads(binary, framework, cases, args):
    reports = []
    for case in cases:
        print(f"{framework} {case}", file=sys.stderr, flush=True)
        report = None
        startup_ms = None
        started_utc = utc_now()
        start = time.perf_counter()
        with subprocess.Popen([str(binary)], cwd=ROOT, env=binary_env(case, args), text=True,
                              stdout=subprocess.PIPE) as process:
            for line in process.stdout:
                if line.strip() == "FIRST_FRAME":
                    startup_ms = (time.perf_counter() - start) * 1000
                elif line.strip():
                    report = json.loads(line)
            if process.wait() != 0:
                raise ValueError(f"{framework} {case} exited with status {process.returncode}")
        completed_utc = utc_now()
        if report is None or report["framework"].lower() != framework or report["build_revision"] != 0 or report.get("debug_assertions", False):
            raise ValueError(f"{framework} {case}: unexpected benchmark executable or build revision")
        results = report.get("workloads", [])
        validate_workloads(framework, results, args.samples, allow_skips=args.allow_skips,
                           expected=(case,), gui_backend=args.gui_backend)
        results[0]["process_window_utc"] = [started_utc, completed_utc]
        if startup_ms is not None:
            results[0]["details"]["process_to_first_frame_ms"] = startup_ms
        elif case == "GuiStartup" and "reason" not in results[0]:
            raise ValueError("GuiStartup: missing first-frame marker")
        reports.extend(results)
    return reports


def run(framework, cases, args):
    if args.binaries:
        binary = args.binaries / (framework + EXE)
        return binary_report(binary, framework, cases, args)
    if args.reuse:
        target = reuse_target(args)
        binary, _ = build(ROOT, target, framework, args)
        return binary_report(binary, framework, cases, args)
    with tempfile.TemporaryDirectory(prefix=f"fret-bench-{framework}-", dir=args.scratch) as directory:
        scratch = Path(directory)
        source = shutil.copytree(ROOT, scratch / "source", ignore=shutil.ignore_patterns(
            "target", "RESULTS.md", "RESULTS.json", "__pycache__",
        ))
        manifest = source / "Cargo.toml"
        contents = manifest.read_text()
        for directory in ("crates", "kits"):
            contents = contents.replace(f'"../../{directory}/', f'"{(ROOT.parents[1] / directory).as_posix()}/')
        manifest.write_text(contents)
        binary, cold = build(source, scratch / "target", framework, args)
        suite = binary_report(binary, framework, cases, args)
        entry = source / "src/lib.rs"
        contents = entry.read_text()
        before = "pub const BUILD_REVISION: u32 = 0;"
        assert contents.count(before) == 1
        entry.write_text(contents.replace(before, "pub const BUILD_REVISION: u32 = 1;"))
        _, edit = build(source, scratch / "target", framework, args)
        suite["build"] = {"cold_seconds": cold, "edit_seconds": edit, "stripped_bytes": suite["stripped_bytes"]}
        return suite


def binary_report(binary, framework, cases, args):
    with binary.open("rb") as source:
        checksum = hashlib.file_digest(source, "sha256").hexdigest()
    return {"build": None, "stripped_bytes": binary.stat().st_size, "sha256": checksum,
            "cases": cases, "workloads": workloads(binary, framework, cases, args)}


def reuse_target(args):
    if not os.environ.get("CARGO_TARGET_DIR"):
        raise ValueError("--reuse requires a private CARGO_TARGET_DIR under --scratch")
    target = Path(os.environ["CARGO_TARGET_DIR"]).resolve()
    if not target.is_relative_to(args.scratch):
        raise ValueError("CARGO_TARGET_DIR must be under --scratch")
    return target


def fretb_width(metadata):
    names = {package["id"]: package["name"] for package in metadata["packages"]}
    nodes = {node["id"]: node for node in metadata["resolve"]["nodes"]}
    root = metadata["resolve"]["root"]
    seen = {root}
    pending = [root]
    while pending:
        for dependency in nodes[pending.pop()]["deps"]:
            if dependency["pkg"] not in seen and any(kind["kind"] != "dev" for kind in dependency["dep_kinds"]):
                seen.add(dependency["pkg"])
                pending.append(dependency["pkg"])
    direct = {names[dependency["pkg"]] for dependency in nodes[root]["deps"]}
    if direct != set(DIRECT_FRETB):
        raise ValueError(f"FRETB consumer has unexpected direct dependencies {sorted(direct)}")
    packages = sorted(names[package] for package in seen - {root})
    parents = sorted({names[package] for package in seen for dependency in nodes[package]["deps"]
                      if dependency["pkg"] in seen and names[dependency["pkg"]] == "fret-syntax"})
    return {
        "direct_dependencies": sorted(direct), "dependencies": len(packages),
        "transitive_beyond_direct": len(packages) - len(direct), "resolved_package_names": packages,
        "has_fret_syntax": "fret-syntax" in packages, "has_winit": "winit" in packages,
        "fret_syntax_parents": parents, "has_chrono": "chrono" in packages,
        "icu_packages": [name for name in packages if name.startswith("icu_")],
    }


def compile_fretb(args, host):
    scratch = Path(tempfile.mkdtemp(prefix="fretb-consumer-", dir=args.scratch))
    source = scratch / "src"
    source.mkdir()
    target = scratch / "target"
    (scratch / "Cargo.toml").write_text("""[workspace]
resolver = "2"

[package]
name = "fretb-consumer"
version = "0.0.0"
edition = "2024"

[profile.release]
strip = "symbols"

[dependencies]
""" + "".join(f'{name} = {{ path = {json.dumps(str(ROOT.parents[1] / "crates" / name))}, default-features = false }}\n'
              for name in DIRECT_FRETB), encoding="utf-8")
    shutil.copyfile(ROOT / "fretb-smoke.rs", source / "main.rs")
    shutil.copyfile(ROOT / "Cargo.lock", scratch / "Cargo.lock")
    binary = args.binaries / ("fret" + EXE) if args.binaries else build(ROOT, reuse_target(args), "fret", args)[0]
    env = cargo_env(args, target, recache=True)
    subprocess.run([str(binary)], env=env | {"FRET_BENCH_EMIT_FRETB": str(scratch)}, check=True)
    metadata_command = ["cargo", "metadata", "--format-version", "1", "--filter-platform", host]
    metadata = json.loads(subprocess.check_output(metadata_command, cwd=scratch, env=env))
    result = fretb_width(metadata)
    command = ["cargo", "build", "--locked", "--release", "--timings"]
    if args.jobs is not None:
        command += ["--jobs", str(args.jobs)]
    started_utc = utc_now()
    start = time.perf_counter()
    subprocess.run(command, cwd=scratch, env=env, check=True)
    consumer = target / "release" / ("fretb-consumer" + EXE)
    result.update(clean_release_seconds=time.perf_counter() - start, stripped_bytes=consumer.stat().st_size,
                  command=command, build_window_utc=[started_utc, utc_now()],
                  sccache_recache=True, feature_defaults=False,
                  timings_file="cargo-timing.html", host=host,
                  smoke=json.loads(subprocess.check_output([str(consumer)], cwd=scratch, env=env)))
    timings = target / "cargo-timings" / result["timings_file"]
    if not timings.is_file():
        raise ValueError("Cargo did not produce a timings receipt")
    print(f"Cargo timings saved at {timings}", file=sys.stderr)
    return result


def format_metric(value, format_spec):
    return format(value, format_spec) if type(value) in (int, float) else "—"


def markdown(data):
    if data.get("receipt_version") == 2:
        return wave6_markdown(data)
    metadata = data["environment"]
    lines = ["# Fret cross-framework workload results", ""]
    if metadata.get("allow_skips"):
        lines += ["**Exploratory run (non-sign-off). Skipped workloads are allowed.**", ""]
    lines += [
        f"{metadata['platform']} · {metadata['cpu']} · {metadata['rustc']}", "",
        f"{metadata['samples']} samples and {metadata['warmup']} warmup frames per process. "
        f"Cargo build job limit {metadata['jobs']}. See [method and reproduction commands](README.md).",
        "",
        "Times are wall-clock durations for the reported phases. Rust allocations are counted on the sampling thread. "
        "GPU draws and instance and atlas uploads are available for Fret B1, B2, and B4 with an adapter. "
        "A dash denotes an unavailable measurement.",
        "", "| Framework | Workload | Median ms | p95 ms | p99 ms | Rust allocations median / max | GPU draws max | Instance + atlas upload B max | RSS MiB |",
        "| --- | --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |",
    ]
    scopes = []
    resize_probes = []
    for framework, suite in data["frameworks"].items():
        for result in suite["workloads"]:
            name, case = f"{framework} {data['versions'][framework]}", result["id"]
            scope = f"- {framework} {case} · {result['scope']}"
            if "reason" in result:
                lines.append(f"| {name} | {case} | Skip | — | — | — | — | — | — |")
                scopes.append(f"{scope}. {result['reason']}")
                continue
            gpu = result.get("gpu_max") or {}
            rss = result["rss_bytes"]
            memory = f"{rss / (1024 ** 2):.1f}" if rss is not None else "—"
            peak_allocations = format_metric(result.get("max_allocations"), ",")
            lines.append(
                f"| {name} | {case} | {result['median_ms']:.4f} | {result['p95_ms']:.4f} | "
                f"{result['p99_ms']:.4f} | {result['median_allocations']:,} / {peak_allocations} | "
                f"{gpu.get('draw_calls', '—')} | {gpu.get('uploaded_bytes', '—')} | {memory} |"
            )
            scopes.append(scope)
            resize_probes.extend(result.get("resize_probes", []))
    lines += ["", "## Build and edit costs", "",
              "| Framework | Cold release s | One-line Rust edit s | Stripped release bytes |",
              "| --- | ---: | ---: | ---: |"]
    for framework, suite in data["frameworks"].items():
        if measured := suite["build"]:
            lines.append(f"| {framework} | {measured['cold_seconds']:.2f} | {measured['edit_seconds']:.2f} | {measured['stripped_bytes']:,} |")
    lines += ["", "Binary sizes cover these benchmark executables and their selected backends. "
              "Fret includes native wgpu, egui stops at CPU tessellation, Slint includes the "
              "software renderer and runtime interpreter, and GPUI uses its headless test platform."]
    if resize_probes:
        lines += ["", "## Fret B5 cache probes", "",
                  "| Untimed probe | Text leaf measurements requested by layout | Positioned glyph cache hits |",
                  "| --- | ---: | ---: |"]
        for probe in resize_probes:
            hits, total = probe['glyph_cache_hits'], probe['glyph_cache_queries']
            lines.append(f"| {probe['phase']} | {probe['leaf_measurements']:,} | {hits:,} / {total:,} ({hits / total:.0%}) |")
    lines += ["", "## Measured phases", "", *scopes, ""]
    return "\n".join(lines)


def wave6_markdown(data):
    env = data["environment"]
    lines = ["# Fret benchmark receipts", "",
             f"{env['captured_utc']} · {env['machine']} · {env['cpu']} · {env['platform']} · {env['os_build']}", "",
             f"{env['rustc']} · `{env['host']}` · release with stripped symbols · worktree base `{env['base_head']}`.", "",
             "Times are wall-clock for the listed phases. Rust allocation counts cover the sampling thread. "
             "The elapsed sampling window also includes pacing and out-of-sample verification. "
             "GPU synchronization covers offscreen submission completion.", ""]
    if completed := env.get("completed_utc"):
        lines += [f"Run ended at {completed}. The 1/5/15 min load averages were "
                  f"`{env['load_before']}` at entry and `{env['load_after']}` at exit.", ""]
    if env.get("allow_skips"):
        lines += ["Reported skips are permitted for this run.", ""]
    if data["frameworks"]:
        lines += ["| Executable | Workload | Samples | Window s | Median ms | p95 ms | p99 ms | p99.9 ms | Max ms | Alloc B med / max | Alloc count med / max | RSS MiB | GPU draws / upload B max |",
                  "| --- | --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |"]
        details = []
        sizes = []
        for framework, suite in data["frameworks"].items():
            name = f"{framework} {data['versions'][framework]}"
            sizes.append(f"- {name} · {suite['stripped_bytes']:,} bytes · SHA-256 `{suite['sha256']}`")
            if build_metrics := suite["build"]:
                sizes.append(f"  Fresh target with sccache {build_metrics['cold_seconds']:.3f} s. "
                             f"Non-incremental one-line Rust rebuild {build_metrics['edit_seconds']:.3f} s.")
            for result in suite["workloads"]:
                case = result["id"]
                details.append(f"- **{framework} {case}** · {result['scope']}")
                if "reason" in result:
                    lines.append(f"| {name} | {case} | Skip | — | — | — | — | — | — | — | — | — | — |")
                    details.append(f"  {result['reason']}")
                    continue
                peak_allocations = format_metric(result.get("max_allocations"), ",")
                peak_allocated = format_metric(result.get("max_allocated_bytes"), ",")
                p999 = format_metric(result.get("p999_ms"), ".4f")
                counts = f"{result['median_allocations']:,} / {peak_allocations}"
                allocated = f"{result['median_allocated_bytes']:,} / {peak_allocated}"
                rss = result["rss_bytes"]
                memory = "—" if rss is None else f"{rss / (1024 ** 2):.2f}"
                draw = "—"
                if gpu := result.get("gpu_max"):
                    uploaded = format_metric(gpu.get("uploaded_bytes"), ",")
                    draw = f"{gpu['draw_calls']:,} / {uploaded}"
                lines.append(f"| {name} | {case} | {result['samples']:,} | {result['window_seconds']:.3f} | "
                             f"{result['median_ms']:.4f} | {result['p95_ms']:.4f} | {result['p99_ms']:.4f} | "
                             f"{p999} | {result['max_ms']:.4f} | {allocated} | {counts} | {memory} | {draw} |")
                if extra := result.get("details"):
                    details.append("  `" + json.dumps(extra, sort_keys=True) + "`")
        lines += ["", f"Warmup frames per process {env['warmup']}. GuiStartup uses zero warmup.", "",
                  "## Release Executables", "", *sizes, "", "## Measured Phases", "", *details, ""]
    if receipt := data.get("fretb"):
        lines += ["## FRETB Consumer", "",
                  f"Fresh target, sccache recache, `{' '.join(receipt['command'])}`. "
                  f"{receipt['clean_release_seconds']:.3f} s and {receipt['stripped_bytes']:,} bytes.", "",
                  f"Direct dependencies `{'`, `'.join(receipt['direct_dependencies'])}` with default features off. "
                  f"{receipt['dependencies']} resolved host dependency packages, {receipt['transitive_beyond_direct']} beyond direct.", "",
                  f"`winit` present `{receipt['has_winit']}`, `fret-syntax` present `{receipt['has_fret_syntax']}`, "
                  f"`chrono` present `{receipt['has_chrono']}`. ICU packages `{', '.join(receipt['icu_packages']) or 'none'}`.", "",
                  "Consumer smoke `" + json.dumps(receipt["smoke"], sort_keys=True) + "`.", ""]
    return "\n".join(lines)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    mode = parser.add_mutually_exclusive_group()
    mode.add_argument("--replay", type=Path, metavar="RESULTS.json",
                      help="regenerate both reports from saved measurements")
    mode.add_argument("--reuse", action="store_true", help="use the existing release target and omit build timings")
    mode.add_argument("--binaries", type=Path, help="run prebuilt release binaries from this directory without Cargo")
    parser.add_argument("--suite", choices=SUITES, default="legacy")
    parser.add_argument("--framework", action="append", choices=tuple(SUITES["legacy"] | SUITES["wave6"]))
    parser.add_argument("--workload", action="append", help="limit the chosen suite to the named workload (repeatable)")
    parser.add_argument("--fretb-only", action="store_true", help="measure only the standalone production asset consumer")
    parser.add_argument("--gui-backend", choices=("wgpu", "cpu"), default="wgpu",
                        help="renderer for GUI workloads (cpu requires the gui_cpu Cargo feature)")
    parser.add_argument("--check-budgets", action="store_true",
                        help="check the Fret legacy and HUD budgets after writing reports")
    parser.add_argument("--require-no-syntax", action="store_true", help="fail if a FRETB receipt still includes fret-syntax")
    parser.add_argument("--samples", type=int, help="override each workload's default sample count")
    parser.add_argument("--warmup", default=16, type=int, help="live warmup frames (default: 16)")
    parser.add_argument("--jobs", type=int, help="Cargo build jobs (default: Cargo's native parallelism)")
    parser.add_argument("--scratch", type=Path, help="private scratch directory under the agent scratch root")
    parser.add_argument("--machine", default=platform.machine(), help="machine label without hostname")
    parser.add_argument("--cpu", help="record the actual CPU when system queries are unavailable")
    parser.add_argument("--allow-skips", action="store_true", help="allow reported skips for exploratory runs")
    parser.add_argument("--output", type=Path, help="output filename before its extension")
    args = parser.parse_args()
    try:
        if args.replay is not None:
            data = json.loads(args.replay.read_text(encoding="utf-8"))
            validate_replay(data, args)
            args.output = args.output or args.replay.with_name(args.replay.stem + "-replay")
        else:
            if (args.samples is not None and args.samples < 1) or args.warmup < 2 or (args.jobs is not None and args.jobs < 1):
                raise ValueError("provide positive samples/jobs and at least two warmup frames")
            if args.require_no_syntax and not args.fretb_only:
                raise ValueError("--require-no-syntax needs --fretb-only or a replay with a FRETB receipt")
            if args.scratch is None and os.environ.get("AGENT_SCRATCH"):
                args.scratch = Path(os.environ["AGENT_SCRATCH"]) / "ephemeral" / "fret-bench"
            if args.scratch is None:
                raise ValueError("set --scratch or AGENT_SCRATCH for private build and temporary outputs")
            args.scratch = args.scratch.resolve()
            args.scratch.mkdir(parents=True, exist_ok=True)
            args.output = args.output or args.scratch / "fret-bench-results"
            data = measure_suite(args)
        if args.require_no_syntax and not data.get("fretb"):
            raise ValueError("this receipt has no FRETB consumer dependency data")
    except (OSError, ValueError, subprocess.CalledProcessError) as error:
        parser.error(str(error))
    if args.allow_skips:
        data["environment"]["allow_skips"] = True
    write_reports(args.output, data)
    if receipt := data.get("fretb"):
        if receipt["has_winit"]:
            parser.error("FRETB consumer must not depend on winit")
        if args.require_no_syntax and receipt["has_fret_syntax"]:
            parents = ", ".join(receipt["fret_syntax_parents"])
            parser.error(f"FRETB consumer includes fret-syntax via {parents}")
    if args.check_budgets:
        if failures := budget_failures(data, replay=args.replay is not None):
            parser.exit(1, "Benchmark budget check failed\n" + "\n".join(failures) + "\n")
        print("Benchmark budget check passed", file=sys.stderr)


def validate_replay(data, args):
    frameworks = data["frameworks"]
    if missing := set(args.framework or ()) - frameworks.keys():
        raise ValueError(f"replay is missing requested frameworks: {', '.join(sorted(missing))}")
    if not frameworks and not data.get("fretb"):
        raise ValueError("replay requires at least one framework or a FRETB receipt")
    samples = data["environment"].get("samples")
    warmup = data["environment"].get("warmup")
    version_two = data.get("receipt_version") == 2
    if (not version_two or samples is not None) and (type(samples) is not int or samples < 1):
        raise ValueError("replay requires a positive environment.samples count")
    if type(warmup) is not int or warmup < 2:
        raise ValueError("replay requires at least two environment.warmup frames")
    if args.samples is not None and args.samples != samples:
        raise ValueError(f"replay recorded {samples} samples, got --samples {args.samples}")
    for framework, suite in frameworks.items():
        expected = suite["cases"] if version_two else WORKLOADS
        valid = set(SUITES["wave6"].get(framework, ())) | set(SUITES["legacy"].get(framework, ()))
        if not expected or not set(expected) <= valid or len(expected) != len(set(expected)):
            raise ValueError(f"{framework}: invalid workload list in replay")
        validate_workloads(framework, suite.get("workloads", []), samples,
                           allow_skips=args.allow_skips, expected=expected,
                           gui_backend=data["environment"].get("gui_backend", "wgpu"))


def selected_workloads(args):
    suite = SUITES[args.suite]
    frameworks = list(dict.fromkeys(args.framework or suite))
    if missing := set(frameworks) - suite.keys():
        raise ValueError(f"{args.suite}: frameworks unavailable: {', '.join(sorted(missing))}")
    cases = set(args.workload or ())
    available = {case for framework in frameworks for case in suite[framework]}
    if missing := cases - available:
        raise ValueError(f"{args.suite}: workloads unavailable: {', '.join(sorted(missing))}")
    return {framework: selected for framework in frameworks
            if (selected := tuple(case for case in suite[framework] if not cases or case in cases))}


def local_cpu():
    if platform.system() == "Darwin":
        query = subprocess.run(["sysctl", "-n", "machdep.cpu.brand_string"],
                               capture_output=True, text=True)
        return query.stdout.strip() if query.returncode == 0 else "unknown (provide --cpu)"
    return platform.processor() or platform.machine()


def measure_suite(args):
    choices = {} if args.fretb_only else selected_workloads(args)
    packages = tomllib.loads((ROOT / "Cargo.lock").read_text())["package"]
    versions = {p["name"]: p["version"] for p in packages if p["name"] in (*FRAMEWORKS[1:], "bevy")}
    versions["fret"] = next(p["version"] for p in packages if p["name"] == "fret-core")
    versions["bevy_ui"] = versions["bevy"]
    for framework in (*GUI, *HUD):
        versions[framework] = versions["fret"]
    rustc = subprocess.check_output(["rustc", "-Vv"], text=True).splitlines()
    host = next(line.removeprefix("host: ") for line in rustc if line.startswith("host: "))
    os_build = (subprocess.check_output(["sw_vers", "-buildVersion"], text=True).strip()
                if platform.system() == "Darwin" else platform.release())
    head = subprocess.check_output(["git", "--no-optional-locks", "rev-parse", "HEAD"], cwd=ROOT, text=True).strip()
    dirty = bool(subprocess.check_output(["git", "--no-optional-locks", "status", "--porcelain"], cwd=ROOT, text=True))
    environment = {
        "captured_utc": utc_now(), "load_before": load_average(),
        "platform": platform.platform(), "os_build": os_build, "machine": args.machine,
        "cpu": args.cpu or local_cpu(), "samples": args.samples, "warmup": args.warmup, "jobs": args.jobs,
        "rustc": rustc[0], "host": host, "base_head": head, "dirty_worktree": dirty,
        "profile": "release (strip = symbols)",
        "suite": args.suite, "prebuilt": bool(args.binaries), "gui_backend": args.gui_backend,
    }
    data = {"receipt_version": 2, "environment": environment, "versions": versions,
            "frameworks": {framework: run(framework, cases, args) for framework, cases in choices.items()}}
    if args.fretb_only:
        data["fretb"] = compile_fretb(args, host)
    environment.update(completed_utc=utc_now(), load_after=load_average())
    return data


def write_reports(output, data):
    output.parent.mkdir(parents=True, exist_ok=True)
    output.with_suffix(".json").write_text(json.dumps(data, indent=2) + "\n", encoding="utf-8", newline="\n")
    output.with_suffix(".md").write_text(markdown(data), encoding="utf-8", newline="\n")


if __name__ == "__main__":
    main()
