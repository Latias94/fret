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
    "fret-syntax": set(),
    "fret-render": set(),
    "fret-core": {"fret-render"},
    "fret-cpu": {"fret-render"},
    "fret-data": {"fret-core", "fret-render", "fret-syntax"},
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
        "fret-dockspace",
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
    "fret-datetime": {"fret-base", "fret-core", "fret-data", "fret-render"},
    "fret-derive": set(),
    "fret-dockspace": {"fret-base", "fret-core", "fret-data", "fret-render"},
    "fret-fluent": {"fret-core", "fret-data"},
    "fret-game": {"fret-base", "fret-canvas", "fret-core", "fret-data", "fret-render"},
    "fret-graph": {"fret-base", "fret-canvas", "fret-core", "fret-data", "fret-render"},
    "fret-grid": {"fret-base", "fret-core", "fret-data", "fret-render"},
    "fret-lsp": {
        "fret-base", "fret-bindgen", "fret-data", "fret-devtools", "fret-grid",
        "fret-inspector", "fret-syntax", "fret-table", "fret-tooling", "fret-ui-assets",
    },
    "fret-table": {"fret-base", "fret-core", "fret-data"},
    "fret-test": {
        "fret-a11y", "fret-base", "fret-core", "fret-cpu", "fret-data", "fret-render", "fret-tooling", "fret-wgpu",
    },
    "fret-timeline": {"fret-base", "fret-canvas", "fret-core", "fret-data", "fret-render"},
    "fret-tooling": {
        "fret-base", "fret-core", "fret-data", "fret-datetime", "fret-devtools", "fret-grid",
        "fret-inspector", "fret-render", "fret-syntax", "fret-table",
    },
    "fret-ui-assets": {"fret-base", "fret-data", "fret-syntax"},
}

PROC_MACRO_DEPS = {"syn", "quote", "proc-macro2"}
HOST_DEPS = {
    "winit", "wgpu", "accesskit", "accesskit_winit", "accesskit_xplat", "notify", "arboard", "zbus",
    "x11rb", "objc2", "objc2-app-kit", "windows", "windows-sys", "windows-registry",
    "wl-clipboard-rs", "clipboard-win", "wasm-bindgen", "web-sys", "softbuffer",
}

HOSTLESS = {
    "fret-syntax",
    "fret-render", "fret-core", "fret-cpu", "fret-data", "fret-dockspace", "fret-base", "fret-canvas",
    "fret-inspector", "fret-devtools", "fret-datetime", "fret-fluent", "fret-game", "fret-graph",
    "fret-grid", "fret-table", "fret-timeline", "fret-tooling", "fret-ui-assets", "fret-lsp",
}

FORBIDDEN_EXTERNAL_DEPS: dict[str, set[str]] = {
    "fret-render": {"wgpu", "winit", "accesskit", "taffy", "parley"} | PROC_MACRO_DEPS,
    "fret-core": {"wgpu", "winit", "accesskit"} | PROC_MACRO_DEPS,
    "fret-cpu": {"wgpu", "winit", "accesskit", "taffy", "parley"} | PROC_MACRO_DEPS,
    "fret-data": {"wgpu", "winit", "accesskit"} | PROC_MACRO_DEPS,
    "fret-base": {"wgpu", "winit", "accesskit"} | PROC_MACRO_DEPS,
    "fret-canvas": {"wgpu", "winit", "accesskit", "taffy", "parley"} | PROC_MACRO_DEPS,
    "fret-inspector": {"wgpu", "winit", "accesskit"} | PROC_MACRO_DEPS,
    "fret-devtools": {"wgpu", "winit", "accesskit"} | PROC_MACRO_DEPS,
    "fret-tooling": {"png", "tower-lsp", "tower-lsp-server"},
    "fret-wgpu": {"winit", "accesskit", "taffy", "parley"} | PROC_MACRO_DEPS,
    "fret-a11y": {"wgpu", "winit", "notify", "taffy", "parley"} | PROC_MACRO_DEPS,
    "fret-host": set(PROC_MACRO_DEPS),
}

ALLOWED_EXTERNAL_DEPS = {
    "fret-syntax": set(),
    "fret-a11y": {"accesskit"},
    "fret-base": {"bitflags", "rustc-hash", "slotmap", "smallvec", "smol_str", "unicode-segmentation"},
    "fret-bindgen": {"syn", "quote", "thiserror"},
    "fret-canvas": set(),
    "fret-cpu": {"rustc-hash", "smallvec", "swash"},
    "fret-dockspace": {"dockspace"},
    "fret-lsp": {"dunce", "serde_json", "tempfile", "tokio", "tower-lsp-server"},
    "fret-tooling": {"serde", "serde_json", "sha2", "thiserror"},
    "fret-wgpu": {"bytemuck", "etagere", "rustc-hash", "swash", "thiserror", "vello_gpu", "wgpu"},
}

DOCKSPACE_OWNERS = {Path("crates/fret-host/Cargo.toml"), Path("kits/fret-dockspace/Cargo.toml")}
BANNED_PACKAGES = {"chrono", "fret-dock"}
MINIMAL_ROOTS = {
    "fret-syntax", "fret-core", "fret-data", "fret-base", "fret-render", "fret-cpu",
    "fret-dockspace", "fret-datetime", "fret-game", "fret-graph", "fret-timeline",
}
CI_TARGETS = (
    "x86_64-unknown-linux-gnu", "x86_64-pc-windows-msvc", "aarch64-apple-darwin", "wasm32-unknown-unknown",
)
ENGINE_FAMILIES = {"bevy", "godot", "gdnative"}
LSP_FORBIDDEN = {"winit", "fret-host", "fret-wgpu", "fret-cpu", "fret-a11y"}
LSP_FORBIDDEN_FAMILIES = {"wgpu", "accesskit"}
MINIMAL_FORBIDDEN = {
    "fret-host", "fret-wgpu", "fret-a11y", "softbuffer", "raw-window-handle",
    "naga", "ash", "metal", "objc2-app-kit", "objc2-ui-kit", "objc2-metal", "glow",
    "arboard", "clipboard-win", "wl-clipboard-rs", "notify", "zbus",
}
MINIMAL_FORBIDDEN_FAMILIES = ENGINE_FAMILIES | LSP_FORBIDDEN_FAMILIES | {
    "winit", "vello", "glutin", "sdl2", "sdl3", "x11", "x11rb", "wayland", "smithay-client-toolkit",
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


def in_families(name: str, families: set[str]) -> bool:
    name = name.replace("_", "-")
    return any(name == family or name.startswith(f"{family}-") for family in families)


def declared_package_names(dependencies: dict) -> set[str]:
    return {
        spec.get("package", alias) if isinstance(spec, dict) else alias
        for alias, spec in dependencies.items()
    }


def check_dependency_policy(
    path: Path, dependencies: set[str], errors: list[str], *, workspace_member: bool = True,
) -> None:
    if path.is_relative_to(ROOT):
        path = path.relative_to(ROOT)
    if workspace_member and "chrono" in dependencies:
        errors.append(f"{path}: chrono is forbidden in Fret workspace dependencies")
    if "fret-dock" in dependencies:
        errors.append(f"{path}: fret-dock is a retired package")
    if "dockspace" in dependencies and path not in DOCKSPACE_OWNERS:
        errors.append(f"{path}: dockspace may only be declared by fret-host and fret-dockspace")


def check_patches(path: Path, manifest: dict, errors: list[str]) -> None:
    patches = declared_package_names(manifest.get("patch", {}).get("crates-io", {}))
    for name in sorted(patches & BANNED_PACKAGES):
        errors.append(f"{path}: {name} is forbidden in [patch.crates-io]")


def check_workspace(manifest: str, allowed: dict[str, set[str]], errors: list[str]) -> None:
    root_path = ROOT / manifest
    root = read_manifest(root_path)
    workspace = root["workspace"]
    workspace_lints = workspace.get("lints", {})
    check_dependency_policy(Path(manifest), declared_package_names(workspace.get("dependencies", {})), errors)
    check_patches(Path(manifest), root, errors)

    lockfile = Path(manifest).with_name("Cargo.lock")
    lock = read_manifest(ROOT / lockfile)
    locked_names = {pkg["name"] for pkg in lock.get("package", []) + lock.get("patch", {}).get("unused", [])}
    for name in sorted(locked_names & BANNED_PACKAGES):
        errors.append(f"{lockfile}: {name} is forbidden in the workspace lockfile")

    # Metadata declarations include inactive dependencies and use the actual package name.
    # All features expose additional optional packages whose own declarations must be checked.
    meta = json.loads(subprocess.check_output([
        "cargo", "metadata", "--locked", "--all-features", "--format-version", "1", "--manifest-path", manifest,
    ], cwd=ROOT, text=True))
    members = set(meta["workspace_members"])
    packages = {pkg["name"]: pkg for pkg in meta["packages"] if pkg["id"] in members}
    for pkg in meta["packages"]:
        if pkg["id"] not in members:
            # Product lockfiles catch chrono when they enter resolution.
            check_dependency_policy(
                Path(pkg["manifest_path"]), {dep["name"] for dep in pkg["dependencies"]}, errors,
                workspace_member=False,
            )

    unknown = sorted(set(packages) - set(allowed))
    if unknown:
        errors.append(
            f"{manifest}: unregistered workspace crate(s) {unknown}. "
            "Register their dependency boundaries in tools/check_boundaries.py."
        )

    missing = sorted(set(allowed) - set(packages))
    if missing:
        errors.append(f"{manifest}: registered crate(s) missing from workspace {missing}")

    for name, pkg in sorted(packages.items()):
        error_count = len(errors)
        path = Path(pkg["manifest_path"])
        check_dependency_policy(path, {dep["name"] for dep in pkg["dependencies"]}, errors)
        dependencies = {
            dep["name"]
            for dep in pkg["dependencies"]
            if dep.get("kind") != "dev" or name == "fret-syntax"
        }
        internal_deps = {dep for dep in dependencies if dep.startswith("fret-")}
        disallowed_internal = sorted(internal_deps - allowed.get(name, set()))
        if disallowed_internal:
            errors.append(
                f"{name}: disallowed internal dependencies {disallowed_internal}"
            )

        external = dependencies - internal_deps
        disallowed_external = external & FORBIDDEN_EXTERNAL_DEPS.get(name, set())
        if name in HOSTLESS:
            disallowed_external |= external & (HOST_DEPS | PROC_MACRO_DEPS)
            disallowed_external |= {dep for dep in external if in_families(dep, {"winit"})}
        if name in ALLOWED_EXTERNAL_DEPS:
            disallowed_external |= external - ALLOWED_EXTERNAL_DEPS[name]
        disallowed_external |= {
            dep for dep in external
            if in_families(dep, ENGINE_FAMILIES)
        }
        if disallowed_external:
            errors.append(
                f"{name}: forbidden external dependencies {sorted(disallowed_external)}"
            )

        package_manifest = root if path == root_path else read_manifest(path)
        if path != root_path:
            check_patches(path.relative_to(ROOT), package_manifest, errors)
        lints = package_manifest.get("lints", {})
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

    check_dependency_closures(manifest, set(packages), errors)


def first_dependency_chain(
    manifest: str, root: str, target: str, forbidden: set[str], families: set[str],
) -> str | None:
    output = subprocess.check_output([
        "cargo", "tree", "--locked", "--manifest-path", manifest, "--package", root,
        "--edges", "normal,build", "--target", target, "--color", "never", "--prefix", "depth", "--format", " {p}",
    ], cwd=ROOT, text=True)
    chain: list[str] = []
    for line in output.splitlines():
        depth, name, _ = line.split(maxsplit=2)
        del chain[int(depth):]
        chain.append(name)
        if name in forbidden or in_families(name, families):
            return " -> ".join(chain)
    return None


def check_dependency_closures(manifest: str, packages: set[str], errors: list[str]) -> None:
    for label, roots, forbidden, families in (
        ("minimal embedding", MINIMAL_ROOTS, MINIMAL_FORBIDDEN, MINIMAL_FORBIDDEN_FAMILIES),
        ("datetime civil-only", {"fret-datetime"}, {"jiff-tzdb", "jiff-static", "jiff-tzdb-platform"}, set()),
        ("game default features", {"fret-game"}, {"fret-canvas"}, set()),
        ("LSP", {"fret-lsp"}, LSP_FORBIDDEN, LSP_FORBIDDEN_FAMILIES),
        ("headless tooling", {"fret-tooling"}, LSP_FORBIDDEN | {"png"}, LSP_FORBIDDEN_FAMILIES),
    ):
        for root in sorted(roots & packages):
            # The all-target tree is a fast precheck, since it can combine edges
            # from incompatible platforms. Concrete trees keep Cargo's host/target
            # distinction for build dependencies and proc macros.
            if first_dependency_chain(manifest, root, "all", forbidden, families) is None:
                continue
            targets = subprocess.check_output(["rustc", "--print", "target-list"], cwd=ROOT, text=True)
            for target in dict.fromkeys((*CI_TARGETS, *targets.split())):
                chain = first_dependency_chain(manifest, root, target, forbidden, families)
                if chain:
                    errors.append(f"{manifest}: forbidden {label} dependency chain for {target}: {chain}")
                    break


def resolved_dependency_chain(meta: dict, root: str, forbidden: set[str], families: set[str]) -> str | None:
    packages = {pkg["id"]: pkg["name"] for pkg in meta["packages"]}
    nodes = {node["id"]: node for node in meta["resolve"]["nodes"]}
    member, = (pkg for pkg in meta["workspace_members"] if packages[pkg] == root)
    pending = [(member, [root])]
    seen = set()
    while pending:
        package, chain = pending.pop()
        if package in seen:
            continue
        seen.add(package)
        if packages[package] in forbidden or in_families(packages[package], families):
            return " -> ".join(chain)
        for dep in sorted(nodes[package]["deps"], key=lambda dep: dep["pkg"], reverse=True):
            if any(kind["kind"] != "dev" for kind in dep["dep_kinds"]):
                pending.append((dep["pkg"], chain + [packages[dep["pkg"]]]))
    return None


def check_cpu_host(errors: list[str]) -> None:
    for manifest, root in (
        ("crates/fret-host/Cargo.toml", "fret-host"),
        ("examples/settings-starter/Cargo.toml", "fret-settings-starter"),
    ):
        for target in CI_TARGETS:
            try:
                meta = json.loads(subprocess.check_output([
                    "cargo", "metadata", "--locked", "--format-version", "1",
                    "--no-default-features", "--features", "backend-cpu",
                    "--filter-platform", target, "--manifest-path", manifest,
                ], cwd=ROOT, text=True))
                chain = resolved_dependency_chain(meta, root, {"fret-wgpu"}, {"wgpu", "naga"})
                if chain:
                    errors.append(f"{manifest}: forbidden CPU-only dependency for {target}: {chain}")
            except (OSError, ValueError, KeyError, subprocess.CalledProcessError) as error:
                errors.append(f"{manifest}: could not check CPU-only dependency closure for {target}: {error}")


def main() -> int:
    errors: list[str] = []
    print("Fret Layering & Boundary Report:")
    for manifest, allowed in (
        ("Cargo.toml", ALLOWED_INTERNAL_DEPS),
        ("kits/Cargo.toml", KIT_DEPS),
        ("fuzz/Cargo.toml", {"fret-fuzz": {"fret-core", "fret-data", "fret-test"}}),
    ):
        try:
            check_workspace(manifest, allowed, errors)
        except (OSError, ValueError, subprocess.CalledProcessError) as error:
            errors.append(f"{manifest}: could not check workspace dependencies: {error}")

    check_cpu_host(errors)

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
        for err in dict.fromkeys(errors):
            print(f"  - {err}", file=sys.stderr)
        return 1

    print("\nAll Fret layering and boundary checks passed.")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
