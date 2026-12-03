#!/usr/bin/env python3
"""Build and run independent consumers of the unpacked Fret .crate archives."""

from __future__ import annotations

import argparse
import json
import os
from pathlib import Path, PurePosixPath
import shutil
import subprocess
import sys
import tarfile
import tempfile

from check_package import workspace_members

KITS = {"fret-bindgen", "fret-cli", "fret-grid", "fret-table", "fret-test", "fret-ui-assets"}
DIRECT_DEPS = ("fret-base", "fret-core", "fret-data", "fret-grid", "fret-host", "fret-table", "fret-ui-assets", "fret-widgets")
ACTIONS = {
    "app": {
        "FretUiAppCommandExportJpeg", "FretUiAppCommandExportPng", "GalleryApply",
        "GalleryConfirmApply", "GalleryConfirmCancel", "GalleryConfirmOpen",
        "GalleryExport", "GalleryExportCancel", "GalleryExportConfirm", "GalleryMenuSelect",
        "GalleryMotionPlay", "GalleryMotionReverse", "GalleryMotionSample", "GalleryMotionStep",
        "GalleryPasswordSubmit", "GalleryToastPreview",
        "ShowcasePaletteDismiss", "ShowcasePaletteOpen", "ShowcasePalettePick",
    },
    "studio": {
        "FretUiStudioAssetChoose", "FretUiStudioAssetsSelect", "FretUiStudioColorEdit",
        "FretUiStudioConsoleClear", "FretUiStudioDockClose", "FretUiStudioOutlinerRename",
        "FretUiStudioPropertyCopy", "FretUiStudioPropertyKeyframe", "FretUiStudioPropertyReset",
        "FretUiStudioToolsActivate",
    },
}


def unpack(path: Path, destination: Path) -> Path:
    root = PurePosixPath(path.stem)
    package = destination / root
    with tarfile.open(path, "r:gz") as archive:
        for member in archive:
            name = PurePosixPath(member.name)
            if not name.is_relative_to(root) or ".." in name.parts or any(c in member.name for c in "\\:"):
                raise ValueError(f"{path.name}: unsafe member {member.name!r}")
            target = destination / name
            if member.isdir():
                target.mkdir(parents=True, exist_ok=True)
            elif member.isfile() and name != root:
                target.parent.mkdir(parents=True, exist_ok=True)
                with archive.extractfile(member) as source, target.open("xb") as output:
                    shutil.copyfileobj(source, output)
            else:
                raise ValueError(f"{path.name}: expected a regular file or directory: {member.name}")
    return package


def workspace(root: Path, core: Path, kits: Path) -> None:
    companion_packages = [
        package for package in workspace_members("kits/Cargo.toml") if package["name"] in KITS
    ]
    manifests = [(core, workspace_members("Cargo.toml")), (kits, companion_packages)]
    packages = {}
    for archive_dir, members in manifests:
        for pkg in members:
            name, version = pkg["name"], pkg["version"]
            path = unpack(archive_dir / f"{name}-{version}.crate", root / "unpacked")
            packages[name] = (version, path.relative_to(root).as_posix())

    members = [path for _, path in packages.values()]
    dependencies = []
    for name in DIRECT_DEPS:
        features = ', features = ["hot-reload"]' if name == "fret-host" else ""
        dependencies.append(f'{name} = {{ version = "={packages[name][0]}", default-features = false{features} }}')
    patches = [f'{name} = {{ path = {json.dumps(path)} }}' for name, (_, path) in sorted(packages.items())]
    (root / "Cargo.toml").write_text("\n".join([
        '[package]', 'name = "fret-packaged-smoke"', 'version = "0.0.0"', 'edition = "2024"',
        '[workspace]', 'resolver = "2"', f"members = {json.dumps(members)}",
        '[profile.dev]', 'debug = 0',
        '[dependencies]', *dependencies, '[patch.crates-io]', *patches, '',
    ]), encoding="utf-8")
    host_lock = root / packages["fret-host"][1] / "Cargo.lock"
    shutil.copyfile(host_lock, root / "Cargo.lock")
    shutil.copytree(Path(__file__).with_name("packaged_smoke"), root / "src" / "bin")


def smoke(root: Path, mode: str) -> None:
    target_dir = os.environ.get("CARGO_TARGET_DIR", str(root / "target"))

    def cargo(*args: str, capture: bool = False) -> str | None:
        command, *arguments = args
        result = subprocess.run(
            ["cargo", command, "--target-dir", target_dir, *arguments],
            cwd=root, check=True, text=True, stdout=subprocess.PIPE if capture else None,
        )
        return result.stdout

    assert not (root / "registries").exists()
    cargo("check", "-p", "fret-host")
    cargo("test", "-p", "fret-data", "-p", "fret-grid", "--lib")
    if mode != "fs-only":
        cargo("run", "--bin", "builtin")
        for registry, expected in ACTIONS.items():
            code = cargo("run", "--quiet", "-p", "fret-cli", "--bin", "fret", "--", "bindgen",
                         "--builtin", "--entry", "Gallery", f"@fret-ui/{registry}/gallery.fret", capture=True)
            _, marker, tail = code.partition("pub enum Action {\n")
            if not marker:
                raise ValueError(f"{registry} Gallery is missing its Action enum")
            variants = [line.strip().removesuffix(",") for line in tail.split("\n}", 1)[0].splitlines()]
            if sorted(variants) != sorted(expected):
                raise ValueError(f"{registry} Gallery Action enum: expected {sorted(expected)}, got {variants}")
            print(f"Verified {registry} Gallery action enum ({len(variants)} variants)", flush=True)
    if mode == "builtin-only":
        cargo("build", "--bin", "fs_overlay")
    else:
        cargo("run", "--bin", "fs_overlay")


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("archive_dir", type=lambda path: Path(path).resolve())
    parser.add_argument("kits_archive_dir", type=lambda path: Path(path).resolve())
    parser.add_argument("--scratch-dir", type=Path, default=Path(tempfile.gettempdir()))
    parser.add_argument("--mode", choices=("all", "builtin-only", "fs-only"), default="all")
    args = parser.parse_args()
    try:
        args.scratch_dir.mkdir(parents=True, exist_ok=True)
        with tempfile.TemporaryDirectory(prefix="fret-package-smoke-", dir=args.scratch_dir) as sandbox:
            root = Path(sandbox).resolve()
            workspace(root, args.archive_dir, args.kits_archive_dir)
            smoke(root, args.mode)
    except (OSError, ValueError, EOFError, tarfile.TarError, subprocess.CalledProcessError) as error:
        print(f"Packaged Fret smoke failed: {error}", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main())
