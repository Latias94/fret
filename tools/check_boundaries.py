#!/usr/bin/env python3
"""Enforce Fret crate layering, dependency boundaries, and WGSL shader cap.

Per-crate LOC targets and ADR counts are reported as advisory growth indicators so
correctness and readability are never sacrificed to arbitrary line-count golf.
"""

from __future__ import annotations

import json
import os
import subprocess
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent

ALLOWED_INTERNAL_DEPS: dict[str, set[str]] = {
    "fret-render": set(),
    "fret-core": {"fret-render"},
    "fret-data": {"fret-core", "fret-render"},
    "fret-wgpu": {"fret-render"},
    "fret-widgets": {"fret-core", "fret-data", "fret-render"},
    "fret-a11y": {"fret-core", "fret-render"},
    "fret-host": {
        "fret-a11y",
        "fret-core",
        "fret-data",
        "fret-render",
        "fret-wgpu",
        "fret-widgets",
    },
}

PROC_MACRO_DEPS = {"syn", "quote", "proc-macro2"}

FORBIDDEN_EXTERNAL_DEPS: dict[str, set[str]] = {
    "fret-render": {"wgpu", "winit", "accesskit", "taffy", "parley", "kdl"} | PROC_MACRO_DEPS,
    "fret-core": {"wgpu", "winit", "accesskit", "kdl"} | PROC_MACRO_DEPS,
    "fret-data": {"wgpu", "winit", "accesskit"} | PROC_MACRO_DEPS,
    "fret-wgpu": {"winit", "accesskit", "taffy", "parley", "kdl"} | PROC_MACRO_DEPS,
    "fret-widgets": {"wgpu", "winit", "accesskit"} | PROC_MACRO_DEPS,
    "fret-a11y": {"wgpu", "winit", "notify", "dockspace", "kdl", "taffy", "parley"} | PROC_MACRO_DEPS,
    "fret-host": set(PROC_MACRO_DEPS),
}

ALLOWED_EXTERNAL_DEPS = {"fret-a11y": {"accesskit"}}

LOC_BUDGETS: dict[str, int] = {
    "fret-render": 2_000,
    "fret-core": 6_000,
    "fret-data": 5_000,
    "fret-wgpu": 6_000,
    "fret-widgets": 5_000,
    "fret-a11y": 2_000,
    "fret-host": 3_500,
}

MAX_WGSL_FILES = 5
MAX_ADR_FILES = 12


def count_rust_loc(crate_dir: Path) -> int:
    total = 0
    src_dir = crate_dir / "src"
    if not src_dir.exists():
        return 0
    for root, _, files in os.walk(src_dir):
        for name in files:
            if name.endswith(".rs"):
                with open(Path(root) / name, "rb") as fp:
                    total += sum(1 for _ in fp)
    return total


def main() -> int:
    meta_raw = subprocess.check_output(
        ["cargo", "metadata", "--no-deps", "--format-version", "1"],
        cwd=ROOT,
        text=True,
    )
    meta = json.loads(meta_raw)
    packages = {pkg["name"]: pkg for pkg in meta["packages"]}

    errors: list[str] = []

    unknown = sorted(set(packages) - set(ALLOWED_INTERNAL_DEPS))
    if unknown:
        errors.append(f"Unexpected workspace crates outside 7-crate topology: {unknown}")

    missing = sorted(set(ALLOWED_INTERNAL_DEPS) - set(packages))
    if missing:
        errors.append(f"Missing core crates: {missing}")

    total_loc = 0
    print("Fret Boundary & Budget Report:")
    for name in sorted(ALLOWED_INTERNAL_DEPS):
        pkg = packages.get(name)
        if not pkg:
            continue

        normal_deps = {
            dep["name"]
            for dep in pkg["dependencies"]
            if dep.get("kind") in (None, "normal")
        }
        internal_deps = normal_deps & set(ALLOWED_INTERNAL_DEPS)
        disallowed_internal = sorted(internal_deps - ALLOWED_INTERNAL_DEPS[name])
        if disallowed_internal:
            errors.append(
                f"{name}: disallowed internal dependencies {disallowed_internal}"
            )

        disallowed_external = normal_deps & FORBIDDEN_EXTERNAL_DEPS[name]
        if name in ALLOWED_EXTERNAL_DEPS:
            disallowed_external |= normal_deps - internal_deps - ALLOWED_EXTERNAL_DEPS[name]
        if disallowed_external:
            errors.append(
                f"{name}: forbidden external dependencies {sorted(disallowed_external)}"
            )

        crate_dir = Path(pkg["manifest_path"]).parent
        loc = count_rust_loc(crate_dir)
        total_loc += loc
        budget = LOC_BUDGETS[name]
        if loc > budget:
            status = "OVER TARGET (ADVISORY)"
        else:
            status = "NEAR TARGET" if loc * 10 > budget * 9 else "OK"
        print(f"  {name:14s}  {loc:5d} / {budget:5d} LOC  [{status}]")

    print(f"  {'TOTAL':14s}  {total_loc:5d} / {sum(LOC_BUDGETS.values()):5d} LOC")

    # Enforce built-in WGSL file cap in fret-wgpu
    wgsl_files = list((ROOT / "crates" / "fret-wgpu").rglob("*.wgsl"))
    print(f"  {'WGSL shaders':14s}  {len(wgsl_files):5d} / {MAX_WGSL_FILES:5d} files")
    if len(wgsl_files) > MAX_WGSL_FILES:
        errors.append(
            f"fret-wgpu has {len(wgsl_files)} .wgsl files (cap is {MAX_WGSL_FILES})"
        )

    # Report ADR count (advisory only so independent decisions are never crammed together)
    adr_dir = ROOT / "docs" / "adr"
    adr_files = (
        [p for p in adr_dir.glob("*.md") if p.name.lower() != "readme.md"]
        if adr_dir.exists()
        else []
    )
    adr_status = "NOTE: CONSIDER CONSOLIDATING" if len(adr_files) > MAX_ADR_FILES else "OK"
    print(f"  {'ADRs':14s}  {len(adr_files):5d} / {MAX_ADR_FILES:5d} files  [{adr_status}]")

    if errors:
        print("\nBoundary checks FAILED:", file=sys.stderr)
        for err in errors:
            print(f"  - {err}", file=sys.stderr)
        return 1

    print("\nAll Fret layering and budget checks passed.")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
