#!/usr/bin/env python3
"""Run the isolated workload matrix and write JSON and Markdown from the same samples."""

import argparse
import json
import os
from pathlib import Path
import platform
import shutil
import subprocess
import tempfile
import time
import tomllib

ROOT = Path(__file__).resolve().parent
FRAMEWORKS = ("fret", "egui", "slint", "gpui")
WORKLOADS = tuple(f"B{i}" for i in range(1, 8))


def build(source, target, framework, jobs, incremental):
    env = os.environ | {
        "CARGO_TARGET_DIR": str(target),
        "CARGO_INCREMENTAL": "1" if incremental else "0",
        "RUSTC_WRAPPER": "",
        "RUSTC_WORKSPACE_WRAPPER": "",
    }
    start = time.perf_counter()
    subprocess.run(
        ["cargo", "build", "--locked", "--release", "--features", framework,
         "--bin", framework, "--jobs", str(jobs)], cwd=source, env=env, check=True,
    )
    seconds = time.perf_counter() - start
    binary = target / "release" / (framework + (".exe" if os.name == "nt" else ""))
    return binary, seconds


def workloads(binary, framework, args):
    reports = []
    for case in WORKLOADS:
        output = subprocess.check_output(
            [str(binary)], cwd=ROOT, text=True,
            env=os.environ | {"FRET_BENCH_WORKLOAD": case, "FRET_BENCH_SAMPLES": str(args.samples),
                              "FRET_BENCH_WARMUP": str(args.warmup)},
        )
        report = json.loads(output.strip().splitlines()[-1])
        if report["framework"].lower() != framework or report["build_revision"] != 0:
            raise ValueError(f"{framework} {case}: unexpected benchmark executable or build revision")
        [result] = report["workloads"]
        if result["id"] != case or ("reason" not in result and result["samples"] != args.samples):
            raise ValueError(f"{framework} {case}: unexpected workload or sample count")
        reports.append(result)
    return reports


def run(framework, args):
    if args.reuse:
        target = Path(os.environ.get("CARGO_TARGET_DIR", ROOT / "target")).resolve()
        binary, _ = build(ROOT, target, framework, args.jobs, incremental=False)
        return {"build": None, "workloads": workloads(binary, framework, args)}
    with tempfile.TemporaryDirectory(prefix=f"fret-bench-{framework}-") as directory:
        scratch = Path(directory)
        source = shutil.copytree(ROOT, scratch / "source", ignore=shutil.ignore_patterns(
            "target", "RESULTS.md", "RESULTS.json", "__pycache__",
        ))
        manifest = source / "Cargo.toml"
        crates = ROOT.parents[1] / "crates"
        manifest.write_text(manifest.read_text().replace('"../../crates/', f'"{crates.as_posix()}/'))
        binary, cold = build(source, scratch / "target", framework, args.jobs, incremental=False)
        size = binary.stat().st_size
        reports = workloads(binary, framework, args)
        build(source, scratch / "target", framework, args.jobs, incremental=True)
        entry = source / "src/lib.rs"
        contents = entry.read_text()
        before = "pub const BUILD_REVISION: u32 = 0;"
        assert contents.count(before) == 1
        entry.write_text(contents.replace(before, "pub const BUILD_REVISION: u32 = 1;"))
        _, incremental = build(source, scratch / "target", framework, args.jobs, incremental=True)
        return {
            "build": {"cold_seconds": cold, "edit_seconds": incremental, "stripped_bytes": size},
            "workloads": reports,
        }


def markdown(data):
    metadata = data["environment"]
    lines = [
        "# Fret cross-framework workload results", "",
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
            if reason := result.get("reason"):
                lines.append(f"| {name} | {case} | Skip | — | — | — | — | — | — |")
                scopes.append(f"{scope}. {reason}")
                continue
            gpu = result["gpu_max"] or {}
            rss = result["rss_bytes"]
            memory = f"{rss / (1024 ** 2):.1f}" if rss is not None else "—"
            lines.append(
                f"| {name} | {case} | {result['median_ms']:.4f} | {result['p95_ms']:.4f} | "
                f"{result['p99_ms']:.4f} | {result['median_allocations']:,} / {result['max_allocations']:,} | "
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


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    mode = parser.add_mutually_exclusive_group()
    mode.add_argument("--replay", type=Path, metavar="RESULTS.json",
                      help="regenerate both reports from saved measurements")
    mode.add_argument("--reuse", action="store_true", help="use the existing release target and omit build timings")
    parser.add_argument("--framework", action="append", choices=FRAMEWORKS)
    parser.add_argument("--samples", default=128, type=int)
    parser.add_argument("--warmup", default=16, type=int)
    parser.add_argument("--jobs", default=4, type=int)
    parser.add_argument("--output", type=Path, default=ROOT / "RESULTS", help="output filename before its extension")
    args = parser.parse_args()
    if args.replay is not None:
        write_reports(args.output, json.loads(args.replay.read_text(encoding="utf-8")))
        return
    if args.samples < 1 or args.warmup < 2 or args.jobs < 1:
        parser.error("provide positive samples/jobs and at least two warmup frames")
    cpu = platform.processor()
    if platform.system() == "Darwin":
        cpu = subprocess.check_output(["sysctl", "-n", "machdep.cpu.brand_string"], text=True).strip()
    packages = tomllib.loads((ROOT / "Cargo.lock").read_text())["package"]
    versions = {p["name"]: p["version"] for p in packages if p["name"] in FRAMEWORKS[1:]}
    versions["fret"] = next(p["version"] for p in packages if p["name"] == "fret-core")
    data = {
        "environment": {"platform": platform.platform(), "cpu": cpu, "samples": args.samples,
                        "warmup": args.warmup, "jobs": args.jobs,
                        "rustc": subprocess.check_output(["rustc", "-V"], text=True).strip()},
        "versions": versions,
        "frameworks": {framework: run(framework, args) for framework in args.framework or FRAMEWORKS},
    }
    write_reports(args.output, data)


def write_reports(output, data):
    output.parent.mkdir(parents=True, exist_ok=True)
    output.with_suffix(".json").write_text(json.dumps(data, indent=2) + "\n", encoding="utf-8", newline="\n")
    output.with_suffix(".md").write_text(markdown(data), encoding="utf-8", newline="\n")


if __name__ == "__main__":
    main()
