#!/usr/bin/env python3
"""Assemble the static GitHub Pages output directory (and optional WASM bundles).

Usage:
  python3 site/build_site.py --out /tmp/fret-site
  python3 site/build_site.py --out /tmp/fret-site --with-wasm
"""

from __future__ import annotations

import argparse
import shutil
import subprocess
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent


def copy_tree_filtered(src: Path, dst: Path) -> None:
    if dst.exists():
        shutil.rmtree(dst)
    shutil.copytree(
        src,
        dst,
        ignore=shutil.ignore_patterns("build_site.py", "wasm-demos", "__pycache__", ".DS_Store"),
    )


def copy_file(src: Path, dst: Path) -> None:
    dst.parent.mkdir(parents=True, exist_ok=True)
    shutil.copy2(src, dst)


def build_sandbox_wasm(out_dir: Path, target_dir: Path | None) -> None:
    cmd = [
        "cargo",
        "build",
        "--release",
        "--target",
        "wasm32-unknown-unknown",
        "-p",
        "fret-wgpu",
        "--example",
        "embedded_3d_sandbox",
    ]
    env = None
    if target_dir is not None:
        import os

        env = os.environ.copy()
        env["CARGO_TARGET_DIR"] = str(target_dir)
    subprocess.run(cmd, cwd=ROOT, env=env, check=True)

    tdir = target_dir if target_dir is not None else ROOT / "target"
    wasm_path = tdir / "wasm32-unknown-unknown" / "release" / "examples" / "embedded_3d_sandbox.wasm"
    pkg_dir = out_dir / "demos" / "sandbox" / "pkg"
    pkg_dir.mkdir(parents=True, exist_ok=True)
    subprocess.run(
        ["wasm-bindgen", "--target", "web", "--out-dir", str(pkg_dir), str(wasm_path)],
        cwd=ROOT,
        check=True,
    )
    wasm_opt = shutil.which("wasm-opt")
    bg_wasm = pkg_dir / "embedded_3d_sandbox_bg.wasm"
    if wasm_opt and bg_wasm.exists():
        subprocess.run([wasm_opt, "-Oz", str(bg_wasm), "-o", str(bg_wasm)], check=True)


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument("--out", required=True, type=Path, help="Output directory for GitHub Pages artifact")
    parser.add_argument("--with-wasm", action="store_true", help="Compile wasm32 demos and run wasm-bindgen")
    parser.add_argument("--target-dir", type=Path, default=None, help="Optional CARGO_TARGET_DIR override")
    args = parser.parse_args()

    out_dir: Path = args.out.resolve()
    copy_tree_filtered(ROOT / "site", out_dir)

    # Brand icon & media (single source of truth in repo — zero duplicate copies in git)
    copy_file(ROOT / "assets" / "fret-icon.svg", out_dir / "assets" / "fret-icon.svg")
    media_src = ROOT / "docs" / "media"
    if media_src.exists():
        for f in sorted(media_src.iterdir()):
            if f.is_file():
                copy_file(f, out_dir / "media" / f.name)
    dual_golden = ROOT / "kits" / "fret-test" / "tests" / "goldens" / "dual-dark.png"
    if dual_golden.exists():
        copy_file(dual_golden, out_dir / "media" / "dual-dark.png")

    # Assets required by /demos/sandbox/
    sandbox_dst = out_dir / "demos" / "sandbox"
    for name in [
        "embedded_3d_sandbox_gamepad.mjs",
        "sandbox_hud.fret",
        "hud_glow.wgsl",
        "hud_particles.wgsl",
        "NotoSansHebrew.ttf",
    ]:
        src = ROOT / "examples" / name
        if src.exists():
            copy_file(src, sandbox_dst / name)

    # Prevent GitHub Pages Jekyll processing so relative ESM/pkg directories stay untouched
    (out_dir / ".nojekyll").write_text("", encoding="utf-8")

    if args.with_wasm:
        build_sandbox_wasm(out_dir, args.target_dir)

    print(f"Assembled Fret site at {out_dir}")
    return 0


if __name__ == "__main__":
    sys.exit(main())
