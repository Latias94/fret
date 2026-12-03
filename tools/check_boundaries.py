#!/usr/bin/env python3
"""Enforce Fret crate layering, hostless dependency boundaries, and WGSL shader cap.

New workspace crates are welcome whenever a subsystem justifies clean isolation:
register each new crate's allowed internal dependencies and forbidden external
dependencies below so hostless layering stays strictly unidirectional.
"""

from __future__ import annotations

import json
import subprocess
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent

ALLOWED_INTERNAL_DEPS: dict[str, set[str]] = {
    "fret-render": set(),
    "fret-core": {"fret-render"},
    "fret-data": {"fret-core", "fret-render"},
    "fret-dock": set(),
    "fret-base": {"fret-core", "fret-data", "fret-render"},
    "fret-canvas": {"fret-render", "fret-core"},
    "fret-inspector": {"fret-base", "fret-canvas", "fret-core", "fret-data", "fret-render"},
    "fret-devtools": {"fret-base", "fret-canvas", "fret-core", "fret-data", "fret-render"},
    "fret-wgpu": {"fret-render"},
    "fret-widgets": {"fret-core", "fret-data", "fret-render"},
    "fret-a11y": {"fret-core", "fret-render"},
    "fret-host": {
        "fret-a11y",
        "fret-core",
        "fret-data",
        "fret-dock",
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
    "fret-dock": {"wgpu", "winit", "accesskit", "taffy", "parley", "kdl"} | PROC_MACRO_DEPS,
    "fret-base": {"wgpu", "winit", "accesskit"} | PROC_MACRO_DEPS,
    "fret-canvas": {"wgpu", "winit", "accesskit", "kdl", "taffy", "parley"} | PROC_MACRO_DEPS,
    "fret-inspector": {"wgpu", "winit", "accesskit"} | PROC_MACRO_DEPS,
    "fret-devtools": {"wgpu", "winit", "accesskit"} | PROC_MACRO_DEPS,
    "fret-wgpu": {"winit", "accesskit", "taffy", "parley", "kdl"} | PROC_MACRO_DEPS,
    "fret-widgets": {"wgpu", "winit", "accesskit"} | PROC_MACRO_DEPS,
    "fret-a11y": {"wgpu", "winit", "notify", "dockspace", "kdl", "taffy", "parley"} | PROC_MACRO_DEPS,
    "fret-host": set(PROC_MACRO_DEPS),
}

ALLOWED_EXTERNAL_DEPS = {
    "fret-a11y": {"accesskit"},
    "fret-base": {"bitflags", "rustc-hash", "slotmap", "smallvec", "smol_str", "unicode-segmentation"},
    "fret-canvas": set(),
    "fret-dock": {"serde", "thiserror"},
}

MAX_WGSL_FILES = 5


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
        errors.append(
            f"Unregistered workspace crate(s): {unknown}. "
            "Register each new crate in ALLOWED_INTERNAL_DEPS and FORBIDDEN_EXTERNAL_DEPS "
            "in tools/check_boundaries.py."
        )

    missing = sorted(set(ALLOWED_INTERNAL_DEPS) - set(packages))
    if missing:
        errors.append(f"Registered crate(s) missing from workspace: {missing}")

    print("Fret Layering & Boundary Report:")
    for name in sorted(ALLOWED_INTERNAL_DEPS):
        pkg = packages.get(name)
        if not pkg:
            continue

        error_count = len(errors)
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

        status = "OK" if len(errors) == error_count else "FAILED"
        print(f"  {name:16s}  [{status}]")

    # Enforce built-in WGSL file cap in fret-wgpu
    wgsl_files = list((ROOT / "crates" / "fret-wgpu").rglob("*.wgsl"))
    print(f"  {'WGSL shaders':16s}  {len(wgsl_files):2d} / {MAX_WGSL_FILES} files")
    if len(wgsl_files) > MAX_WGSL_FILES:
        errors.append(
            f"fret-wgpu has {len(wgsl_files)} .wgsl files (cap is {MAX_WGSL_FILES})"
        )

    if errors:
        print("\nBoundary checks FAILED:", file=sys.stderr)
        for err in errors:
            print(f"  - {err}", file=sys.stderr)
        return 1

    print("\nAll Fret layering and boundary checks passed.")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
