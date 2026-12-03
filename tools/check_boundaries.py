#!/usr/bin/env python3
"""Enforce Fret crate layering, hostless dependency boundaries, and the built-in WGSL manifest.

Following Goodhart's Law (ADR-0002 / ADR-0022), Fret enforces explicit responsibility boundaries
and allowlisted manifests rather than arbitrary numeric count caps on crates, controls, or shaders.
New workspace crates or universal renderer shader modules are welcome whenever responsibility and
measurable cost justify them — register their edges or manifest entries below.
"""

from __future__ import annotations

import json
import subprocess
import sys
import tomllib
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent

ALLOWED_INTERNAL_DEPS: dict[str, set[str]] = {
    "fret-render": set(),
    "fret-core": {"fret-render"},
    "fret-cpu": {"fret-render"},
    "fret-data": {"fret-core", "fret-render"},
    "fret-dock": set(),
    "fret-base": {"fret-core", "fret-data", "fret-render"},
    "fret-canvas": {"fret-render", "fret-core"},
    "fret-inspector": {"fret-base", "fret-canvas", "fret-core", "fret-data", "fret-render"},
    "fret-devtools": {"fret-base", "fret-canvas", "fret-core", "fret-data", "fret-render"},
    "fret-wgpu": {"fret-render"},
    "fret-a11y": {"fret-core", "fret-render"},
    "fret-host": {
        "fret-a11y",
        "fret-base",
        "fret-core",
        "fret-cpu",
        "fret-data",
        "fret-devtools",
        "fret-dock",
        "fret-render",
        "fret-wgpu",
    },
}

KIT_DEPS: dict[str, set[str]] = {
    "fret-bindgen": {"fret-data"},
    "fret-cli": {
        "fret-a11y", "fret-base", "fret-bindgen", "fret-core", "fret-cpu", "fret-data",
        "fret-render", "fret-tooling", "fret-ui-assets", "fret-wgpu",
    },
    "fret-derive": set(),
    "fret-fluent": {"fret-core", "fret-data"},
    "fret-grid": {"fret-base", "fret-core", "fret-data", "fret-render"},
    "fret-lsp": {
        "fret-base", "fret-bindgen", "fret-data", "fret-devtools", "fret-grid",
        "fret-inspector", "fret-table", "fret-tooling", "fret-ui-assets",
    },
    "fret-table": {"fret-base", "fret-core", "fret-data"},
    "fret-test": {"fret-a11y", "fret-base", "fret-core", "fret-cpu", "fret-data", "fret-render", "fret-wgpu"},
    "fret-tooling": {
        "fret-base", "fret-core", "fret-data", "fret-devtools", "fret-grid", "fret-inspector", "fret-table",
    },
    "fret-ui-assets": {"fret-data"},
}

PROC_MACRO_DEPS = {"syn", "quote", "proc-macro2"}
HOST_DEPS = {
    "winit", "wgpu", "accesskit", "accesskit_winit", "notify", "arboard", "zbus",
    "x11rb", "objc2", "objc2-app-kit", "windows", "windows-sys", "windows-registry",
    "wl-clipboard-rs", "clipboard-win", "wasm-bindgen", "web-sys", "softbuffer",
}

HOSTLESS = {
    "fret-render", "fret-core", "fret-cpu", "fret-data", "fret-dock", "fret-base", "fret-canvas",
    "fret-inspector", "fret-devtools", "fret-fluent", "fret-grid", "fret-table", "fret-tooling",
    "fret-ui-assets", "fret-lsp",
}

FORBIDDEN_EXTERNAL_DEPS: dict[str, set[str]] = {
    "fret-render": {"wgpu", "winit", "accesskit", "taffy", "parley", "kdl"} | PROC_MACRO_DEPS,
    "fret-core": {"wgpu", "winit", "accesskit", "kdl"} | PROC_MACRO_DEPS,
    "fret-cpu": {"wgpu", "winit", "accesskit", "taffy", "parley", "kdl"} | PROC_MACRO_DEPS,
    "fret-data": {"wgpu", "winit", "accesskit"} | PROC_MACRO_DEPS,
    "fret-dock": {"wgpu", "winit", "accesskit", "taffy", "parley", "kdl"} | PROC_MACRO_DEPS,
    "fret-base": {"wgpu", "winit", "accesskit"} | PROC_MACRO_DEPS,
    "fret-canvas": {"wgpu", "winit", "accesskit", "kdl", "taffy", "parley"} | PROC_MACRO_DEPS,
    "fret-inspector": {"wgpu", "winit", "accesskit"} | PROC_MACRO_DEPS,
    "fret-devtools": {"wgpu", "winit", "accesskit"} | PROC_MACRO_DEPS,
    "fret-tooling": {"png", "tower-lsp", "tower-lsp-server"},
    "fret-wgpu": {"winit", "accesskit", "taffy", "parley", "kdl"} | PROC_MACRO_DEPS,
    "fret-a11y": {"wgpu", "winit", "notify", "dockspace", "kdl", "taffy", "parley"} | PROC_MACRO_DEPS,
    "fret-host": set(PROC_MACRO_DEPS),
}

ALLOWED_EXTERNAL_DEPS = {
    "fret-a11y": {"accesskit"},
    "fret-base": {"bitflags", "rustc-hash", "slotmap", "smallvec", "smol_str", "unicode-segmentation"},
    "fret-bindgen": {"syn", "quote", "thiserror"},
    "fret-canvas": set(),
    "fret-cpu": {"rustc-hash", "smallvec", "swash"},
    "fret-dock": {"serde", "thiserror"},
    "fret-lsp": {"dunce", "serde", "serde_json", "tempfile", "tokio", "tower-lsp-server"},
    "fret-tooling": {"serde", "serde_json", "sha2", "thiserror"},
    "fret-wgpu": {"bytemuck", "etagere", "rustc-hash", "swash", "thiserror", "vello_gpu", "wgpu"},
}

# Explicit allowlisted built-in WGSL manifest for crates/fret-wgpu (ADR-0002 / ADR-0022).
# Every entry must be a static, universal renderer primitive with zero permutation explosion.
BUILTIN_WGSL_MANIFEST: set[str] = {
    "src/shaders/external_texture.wgsl",
    "src/shaders/glyph.wgsl",
    "src/shaders/sdf_quad.wgsl",
    "src/shaders/sprite.wgsl",
    "src/shaders/vello_resolve.wgsl",
}


def read_manifest(path: Path) -> dict:
    with path.open("rb") as file:
        return tomllib.load(file)


def check_workspace(manifest: str, allowed: dict[str, set[str]], errors: list[str]) -> None:
    root = read_manifest(ROOT / manifest)
    workspace_lints = root["workspace"].get("lints", {})
    meta_raw = subprocess.check_output(
        ["cargo", "metadata", "--no-deps", "--format-version", "1", "--manifest-path", manifest],
        cwd=ROOT,
        text=True,
    )
    meta = json.loads(meta_raw)
    packages = {pkg["name"]: pkg for pkg in meta["packages"]}

    unknown = sorted(set(packages) - set(allowed))
    if unknown:
        errors.append(
            f"{manifest}: unregistered workspace crate(s) {unknown}. "
            "Register their dependency boundaries in tools/check_boundaries.py."
        )

    missing = sorted(set(allowed) - set(packages))
    if missing:
        errors.append(f"{manifest}: registered crate(s) missing from workspace {missing}")

    for name in sorted(allowed):
        pkg = packages.get(name)
        if not pkg:
            continue

        error_count = len(errors)
        dependencies = {
            dep["name"]
            for dep in pkg["dependencies"]
            if dep.get("kind") != "dev"
        }
        internal_deps = {dep for dep in dependencies if dep.startswith("fret-")}
        disallowed_internal = sorted(internal_deps - allowed[name])
        if disallowed_internal:
            errors.append(
                f"{name}: disallowed internal dependencies {disallowed_internal}"
            )

        external = dependencies - internal_deps
        disallowed_external = external & FORBIDDEN_EXTERNAL_DEPS.get(name, set())
        if name in HOSTLESS:
            disallowed_external |= external & (HOST_DEPS | PROC_MACRO_DEPS)
        if name in ALLOWED_EXTERNAL_DEPS:
            disallowed_external |= external - ALLOWED_EXTERNAL_DEPS[name]
        disallowed_external |= {
            dep for dep in external
            if dep in {"bevy", "godot"} or dep.startswith(("bevy_", "bevy-"))
        }
        if disallowed_external:
            errors.append(
                f"{name}: forbidden external dependencies {sorted(disallowed_external)}"
            )

        lints = read_manifest(Path(pkg["manifest_path"])).get("lints", {})
        if lints.get("workspace"):
            lints = workspace_lints
        if lints.get("rust", {}).get("unsafe_code") != "forbid":
            errors.append(f'{name}: expected unsafe_code = "forbid"')
        if name in ALLOWED_INTERNAL_DEPS and any(
            "proc-macro" in target["kind"] for target in pkg["targets"]
        ):
            errors.append(f"{name}: runtime crates cannot expose proc-macros")

        status = "OK" if len(errors) == error_count else "FAILED"
        print(f"  {name:16s}  [{status}]")


def main() -> int:
    errors: list[str] = []
    print("Fret Layering & Boundary Report:")
    check_workspace("Cargo.toml", ALLOWED_INTERNAL_DEPS, errors)
    check_workspace("kits/Cargo.toml", KIT_DEPS, errors)
    check_workspace("fuzz/Cargo.toml", {"fret-fuzz": {"fret-core", "fret-data", "fret-test"}}, errors)

    # Enforce explicit allowlisted built-in WGSL manifest in fret-wgpu (ADR-0002 / ADR-0022)
    wgpu_root = ROOT / "crates" / "fret-wgpu"
    actual_wgsl = {
        path.relative_to(wgpu_root).as_posix()
        for path in wgpu_root.rglob("*.wgsl")
    }
    unregistered_wgsl = sorted(actual_wgsl - BUILTIN_WGSL_MANIFEST)
    missing_wgsl = sorted(BUILTIN_WGSL_MANIFEST - actual_wgsl)
    wgsl_status = "OK" if not unregistered_wgsl and not missing_wgsl else "FAILED"
    print(f"  {'WGSL manifest':16s}  {len(actual_wgsl):2d} files [{wgsl_status}]")
    if unregistered_wgsl:
        errors.append(
            f"fret-wgpu has unregistered .wgsl files {unregistered_wgsl}; "
            "register universal primitives in BUILTIN_WGSL_MANIFEST and ADR-0022, "
            "or use CustomMaterial / RenderSlot for stylized effects"
        )
    if missing_wgsl:
        errors.append(
            f"BUILTIN_WGSL_MANIFEST lists missing .wgsl files {missing_wgsl}"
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
