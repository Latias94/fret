#!/usr/bin/env python3
"""Assemble the static GitHub Pages output directory (and optional WASM bundles).

Usage:
  python3 site/build_site.py --out dist
  python3 site/build_site.py --out dist --with-wasm
"""

from __future__ import annotations

import argparse
import json
import os
import re
import shutil
import subprocess
import sys
import tempfile
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
SITE = ROOT / "site"
WASM_TARGET = "wasm32-unknown-unknown"

SANDBOX_ASSETS = (
    "embedded_3d_sandbox_gamepad.mjs",
    "sandbox_hud.fret",
    "hud_glow.wgsl",
    "hud_particles.wgsl",
    "NotoSansHebrew.ttf",
    "NotoSansHebrew-OFL.txt",
)
FONT_FILES = (
    "InterVariable.ttf",
    "JetBrainsMonoVariable.ttf",
    "LICENSE-Inter.txt",
    "LICENSE-JetBrainsMono.txt",
)

DOC_SECTIONS = (
    ("Overview", (("Why Fret?", "why-fret.md"),)),
    ("Authoring", (
        ("Frozen `@fret(1)` EBNF quick reference", "ebnf-quickref.md"),
        ("Layout & DSL best practices", "best-practices.md"),
        ("The `.fret` language specification", "fret-language-spec.md"),
        ("Package and binary ABI specification", "fret-pkg-abi-spec.md"),
        ("Authoring recipes", "recipes.md"),
        ("Design system", "design-system.md"),
        ("Component craft standards", "component-craft-standards.md"),
        ("Custom controls cookbook", "custom-controls-cookbook.md"),
    )),
    ("Runtime and integration", (
        ("Architecture", "architecture.md"),
        ("Core contracts and budgets", "contracts.md"),
        ("Engine integration guide", "engine-integration.md"),
        ("UI semantics and layer boundaries", "ui-semantics-matrix.md"),
        ("Architecture decision records", "adr/README.md"),
    )),
    ("Verification and roadmap", (
        ("Testing `.fret` contracts", "testing.md"),
        ("Implementation plans", "plans/README.md"),
        ("Fret v1 cutover plan", "plans/23-fret-v1-cutover.md"),
        ("Future roadmap", "roadmap.md"),
    )),
)
DEMOS = (
    ("Live WASM demos", "demos/"),
    ("Hot-reload playground", "demos/playground/"),
    ("App and Studio component gallery", "demos/gallery/"),
    ("3D embedded sandbox", "demos/sandbox/"),
    ("Phantom HUD", "demos/phantom-hud/"),
    ("Three Kingdoms party menu", "demos/three-kingdoms/"),
    ("Studio workbench", "demos/studio/"),
)
PLAYER_BUNDLES = (
    ("playground", "fret_web_player"),
    ("phantom-hud", "phantom_hud_web"),
    ("three-kingdoms", "three_kingdoms_web"),
    ("studio", "studio_web"),
)

IGNORE_SITE_FILES = shutil.ignore_patterns(
    "build_site.py", "verify_site.py", "wasm-demos", "__pycache__", ".DS_Store", "target", "target-*"
)


def ignore_site_files(directory: str, names: list[str]) -> set[str]:
    for name in names:
        if name == "pkg" or Path(name).suffix.lower() == ".wasm":
            path = Path(directory, name).relative_to(ROOT)
            raise ValueError(f"Generated WASM artifact in site source: {path}")
    return IGNORE_SITE_FILES(directory, names)


def copy_file(src: Path, dst: Path) -> None:
    dst.parent.mkdir(parents=True, exist_ok=True)
    shutil.copy2(src, dst)


def copy_assets(out_dir: Path) -> None:
    for name in ("LICENSE-MIT", "LICENSE-APACHE"):
        copy_file(ROOT / name, out_dir / name)
    for name in ("fret-icon.svg", "fret-mono.svg", "favicon.svg"):
        copy_file(ROOT / "assets" / name, out_dir / "assets" / name)
    for source in sorted((ROOT / "docs/media").iterdir()):
        if source.is_file() and not source.name.startswith("."):
            copy_file(source, out_dir / "media" / source.name)
    copy_file(ROOT / "kits/fret-test/tests/goldens/dual-dark.png", out_dir / "media/dual-dark.png")

    fonts = ROOT / "kits/fret-ui-assets/assets/fret-ui-app/fonts"
    for name in FONT_FILES:
        copy_file(fonts / name, out_dir / "assets/fonts" / name)
    for name in SANDBOX_ASSETS:
        copy_file(ROOT / "examples" / name, out_dir / "demos/sandbox" / name)
    for demo, name in (("phantom-hud", "phantom_hud.fret"), ("three-kingdoms", "three_kingdoms_menu.fret")):
        copy_file(ROOT / "examples" / name, out_dir / "demos" / demo / name)


def build_kingdoms_sprites(out_dir: Path) -> None:
    cwebp = shutil.which("cwebp")
    if cwebp is None:
        raise ValueError("Install cwebp to build the Three Kingdoms sprite assets")

    # Keep runtime texture IDs and PNG inputs tied to the desktop art loader.
    art = (ROOT / "crates/fret-host/examples/three_kingdoms_menu/art.rs").read_text(encoding="utf-8")
    ids = dict(re.findall(r"pub const (TEX_\w+): TextureId = TextureId\((\d+)\);", art))
    entries = re.findall(r'(TEX_\w+),\s+include_bytes!\("[^\"]*/three_kingdoms_assets/([^\"]+\.png)"\)', art)
    source = ROOT / "examples/three_kingdoms_assets"
    if not entries or {name for _, name in entries} != {path.name for path in source.glob("*.png")}:
        raise ValueError("Three Kingdoms sprite manifest differs from the native art loader")
    sprites = out_dir / "demos/three-kingdoms/sprites"
    sprites.mkdir()
    manifest = {ids[key]: Path(name).with_suffix(".webp").name for key, name in entries}
    if len(manifest) != len(entries):
        raise ValueError("Duplicate texture ID in the Three Kingdoms sprite manifest")

    def encode(entry: tuple[str, str]) -> None:
        key, name = entry
        subprocess.run([
            cwebp, "-quiet", "-q", "84", "-alpha_q", "100", str(source / name),
            "-o", str(sprites / manifest[ids[key]]),
        ], check=True)

    with ThreadPoolExecutor(max_workers=4) as workers:
        list(workers.map(encode, entries))
    (sprites / "index.json").write_text(json.dumps(manifest, indent=2) + "\n", encoding="utf-8")


def build_docs(out_dir: Path) -> None:
    docs = out_dir / "docs"
    for source in sorted((ROOT / "docs").rglob("*.md")):
        copy_file(source, docs / source.relative_to(ROOT / "docs"))
    references = ROOT / ".agents/skills/fret-authoring/references"
    for name in ("ebnf-quickref.md", "best-practices.md", "recipes.md"):
        copy_file(references / name, docs / name)

    index = [
        "# Fret",
        "",
        "> Fret is a retained UI runtime and typed `.fret` language for Rust engines and tools.",
    ]
    full = ["# Fret documentation"]
    for section, entries in DOC_SECTIONS:
        index.extend(("", f"## {section}", ""))
        for title, name in entries:
            index.append(f"- [{title}](docs/{name})")
            full.append((docs / name).read_text(encoding="utf-8").rstrip("\n"))

    index.extend(("", "## Live demos", ""))
    index.extend(f"- [{title}]({link})" for title, link in DEMOS)
    index.extend(("", "## Optional", "", "- [Documentation in one file](llms-full.txt)"))
    (out_dir / "llms.txt").write_text("\n".join(index) + "\n", encoding="utf-8")
    (out_dir / "llms-full.txt").write_text("\n\n---\n\n".join(full) + "\n", encoding="utf-8")


def build_wasm(out_dir: Path, target_dir: Path) -> None:
    wasm_bindgen = shutil.which("wasm-bindgen")
    if wasm_bindgen is None:
        raise ValueError("Install the wasm-bindgen-cli version pinned in Cargo.lock to build WASM demos")
    wasm_opt = shutil.which("wasm-opt")
    if wasm_opt is None:
        raise ValueError("Install wasm-opt to optimize the Pages WASM bundles")

    env = os.environ.copy()
    env["CARGO_TARGET_DIR"] = str(target_dir)
    env["CARGO_INCREMENTAL"] = "0"
    release = target_dir / WASM_TARGET / "release"
    cargo = ["cargo", "build", "--locked", "--release", "--target", WASM_TARGET]
    for args in (
        ("-p", "fret-wgpu", "--example", "embedded_3d_sandbox"),
        ("--manifest-path", "site/wasm-demos/Cargo.toml", "--lib", "--bins"),
    ):
        subprocess.run([*cargo, *args], cwd=ROOT, env=env, check=True)
    bundles = [("sandbox", "embedded_3d_sandbox", release / "examples")]
    bundles.extend((demo, name, release) for demo, name in PLAYER_BUNDLES)
    for demo, name, artifacts in bundles:
        pkg = out_dir / "demos" / demo / "pkg"
        pkg.mkdir(parents=True)
        subprocess.run([
            wasm_bindgen, "--target", "web", "--no-typescript", "--out-dir", str(pkg),
            str(artifacts / f"{name}.wasm"),
        ], cwd=ROOT, check=True)
        bg_wasm = pkg / f"{name}_bg.wasm"
        if not (pkg / f"{name}.js").is_file() or not bg_wasm.is_file():
            raise ValueError(f"wasm-bindgen did not produce both files for {name}")
        subprocess.run([
            wasm_opt,
            "-Oz",
            "--enable-bulk-memory",
            "--enable-nontrapping-float-to-int",
            "--enable-sign-ext",
            "--enable-mutable-globals",
            str(bg_wasm),
            "-o",
            str(bg_wasm),
        ], check=True)


def assemble(out_dir: Path, with_wasm: bool, target_dir: Path) -> None:
    if ROOT.is_relative_to(out_dir) or out_dir.is_relative_to(SITE):
        raise ValueError("The output directory must be outside the site source and must not contain the checkout")
    if out_dir.exists() and (
        not out_dir.is_dir() or (any(out_dir.iterdir()) and not (out_dir / ".nojekyll").is_file())
    ):
        raise ValueError(f"Output is not an empty directory or an assembled Pages site: {out_dir}")
    if with_wasm and (target_dir.is_relative_to(out_dir) or out_dir.is_relative_to(target_dir)):
        raise ValueError("Cargo's target directory and the site output directory must be separate")

    out_dir.parent.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(prefix=f".{out_dir.name}-", dir=out_dir.parent) as staging:
        dist = Path(staging) / "dist"
        shutil.copytree(SITE, dist, ignore=ignore_site_files)
        copy_assets(dist)
        build_docs(dist)
        if with_wasm:
            build_kingdoms_sprites(dist)
            build_wasm(dist, target_dir)

        state = "true" if with_wasm else "false"
        (dist / "assets/site-build.js").write_bytes(f"export const hasWasm = {state};\n".encode("ascii"))
        (dist / ".nojekyll").touch()
        if out_dir.exists():
            shutil.rmtree(out_dir)
        dist.rename(out_dir)


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument("--out", required=True, type=Path, help="Output directory for GitHub Pages artifact")
    parser.add_argument("--with-wasm", action="store_true", help="Compile wasm32 demos and run wasm-bindgen")
    parser.add_argument("--target-dir", type=Path, default=None, help="Optional CARGO_TARGET_DIR override")
    args = parser.parse_args()

    out_dir = args.out.resolve()
    target_dir = args.target_dir or Path(os.environ.get("CARGO_TARGET_DIR") or ROOT / "target")
    try:
        assemble(out_dir, args.with_wasm, target_dir.resolve())
    except (OSError, ValueError, subprocess.CalledProcessError) as error:
        print(f"Site build failed: {error}", file=sys.stderr)
        return 1

    print(f"Assembled Fret site at {out_dir}")
    return 0


if __name__ == "__main__":
    sys.exit(main())
