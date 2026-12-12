#!/usr/bin/env python3
"""Verify the workspace crate archives and optionally the embedded UI asset kit."""

from __future__ import annotations

import argparse
import gzip
import json
import os
from pathlib import Path, PurePosixPath
import subprocess
import sys
import tarfile
import zlib

ROOT = Path(__file__).resolve().parent.parent
LICENSES = ("LICENSE-APACHE", "LICENSE-MIT")
TEST_DIRECTORIES = {"tests", "fixtures", "test-fixtures", "testdata", "goldens", "snapshots"}
REGISTRIES = (
    ("fret-ui-app", "fret-ui-app"),
    ("fret-ui-studio", "fret-ui-studio"),
    ("fret-ui-icons", "fret-ui-icons"),
    ("fret-ui-game", "fret-ui-game"),
    ("stories", "fret-ui-stories"),
    ("recipes/hud", "fret-ui-hud"),
)
ENTRY_FILES = {"Cargo.toml", "src/lib.rs"}
KIT_PACKAGES = (
    "fret-bindgen",
    "fret-cli",
    "fret-datetime",
    "fret-derive",
    "fret-dockspace",
    "fret-fluent",
    "fret-game",
    "fret-graph",
    "fret-grid",
    "fret-lsp",
    "fret-table",
    "fret-test",
    "fret-timeline",
    "fret-tooling",
    "fret-ui-assets",
)
LICENSED_KITS = {
    "fret-datetime", "fret-dockspace", "fret-fluent", "fret-game", "fret-graph", "fret-lsp",
    "fret-timeline", "fret-tooling",
}


def check_archive(
    path: Path,
    expected: dict[str, bytes],
    *,
    check_assets: bool = False,
    executable: bool = False,
) -> None:
    root = PurePosixPath(path.stem)
    required = ENTRY_FILES | expected.keys()
    if check_assets:
        required.add("build.rs")
    if executable:
        required.add("src/main.rs")
    found: set[str] = set()
    try:
        with gzip.open(path, "rb") as compressed:
            with tarfile.open(fileobj=compressed, mode="r|") as archive:
                for member in archive:
                    member_path = PurePosixPath(member.name)
                    if not member_path.is_relative_to(root) or ".." in member_path.parts:
                        raise ValueError(f"{path.name}: invalid archive path: {member.name}")
                    relative = member_path.relative_to(root)
                    if relative.name == "tests.rs" or not TEST_DIRECTORIES.isdisjoint(relative.parts):
                        raise ValueError(f"{path.name}: test path included: {relative}")
                    name = relative.as_posix()
                    if name not in required:
                        if check_assets and relative.parts[:1] == ("assets",) and not member.isdir():
                            raise ValueError(f"{path.name}: unexpected asset: {relative}")
                        continue
                    if name in found or not member.isfile():
                        raise ValueError(f"{path.name}: expected one regular {name} file")
                    if name in expected:
                        with archive.extractfile(member) as payload:
                            if payload.read() != expected[name]:
                                raise ValueError(f"{path.name}: {name} does not match the source bytes")
                    found.add(name)
            # Tar's end marker precedes the gzip trailer. Read through it to validate CRC and size.
            while compressed.read(64 * 1024):
                pass
    except (EOFError, OSError, tarfile.TarError, zlib.error) as error:
        raise ValueError(f"{path.name}: invalid archive: {error}") from error
    missing = sorted(required - found)
    if missing:
        raise ValueError(f"{path.name}: missing {', '.join(missing)}")


def workspace_members(manifest: str) -> list[dict]:
    metadata = json.loads(subprocess.check_output(
        ["cargo", "metadata", "--offline", "--no-deps", "--format-version", "1", "--locked",
         "--manifest-path", manifest],
        cwd=ROOT,
        text=True,
    ))
    members = set(metadata["workspace_members"])
    return [package for package in metadata["packages"] if package["id"] in members]


def release_files(package: dict) -> dict[str, bytes]:
    crate_dir = Path(package["manifest_path"]).parent
    local_readme = crate_dir / "README.md"
    readme = package["readme"]
    if readme is None or crate_dir / readme != local_readme:
        raise ValueError(f"{package['name']}: readme must point to the crate's README.md")
    return {"README.md": local_readme.read_bytes(), **{name: (ROOT / name).read_bytes() for name in LICENSES}}


def check_workspace(archive_dir: Path) -> list[str]:
    packages = workspace_members("Cargo.toml")
    if not packages:
        raise ValueError("expected at least one workspace package")

    errors = []
    for package in sorted(packages, key=lambda package: package["name"]):
        path = archive_dir / f"{package['name']}-{package['version']}.crate"
        try:
            check_archive(path, release_files(package))
        except (OSError, ValueError) as error:
            errors.append(str(error))
        else:
            print(f"Verified {path.name}")
    return errors


def check_kit_archive(archive_dir: Path, package: dict) -> None:
    name = package["name"]
    path = archive_dir / f"{name}-{package['version']}.crate"
    if not path.exists() and name not in LICENSED_KITS and name != "fret-derive":
        return
    expected = release_files(package) if name in LICENSED_KITS else {}
    if name in {"fret-cli", "fret-derive"}:
        readme = Path(package["manifest_path"]).with_name("README.md")
        expected["README.md"] = readme.read_bytes()
    check_archive(path, expected, executable=name in {"fret-cli", "fret-lsp"})
    print(f"Verified {path.name}")


def check_kits(archive_dir: Path) -> None:
    packages = {package["name"]: package for package in workspace_members("kits/Cargo.toml")}
    package = packages["fret-ui-assets"]
    expected = release_files(package)
    for source_rel, embedded_dir in REGISTRIES:
        source = ROOT / "registries" / source_rel
        assets = [asset for asset in source.rglob("*") if asset.is_file()]
        if not assets:
            raise ValueError(f"missing source assets for {source_rel}")
        expected.update((f"assets/{embedded_dir}/{asset.relative_to(source).as_posix()}", asset.read_bytes())
                        for asset in assets)
    path = archive_dir / f"{package['name']}-{package['version']}.crate"
    check_archive(path, expected, check_assets=True)
    print(f"Verified {path.name}")
    for name in KIT_PACKAGES:
        if name != "fret-ui-assets":
            check_kit_archive(archive_dir, packages[name])


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    target_dir = ROOT / os.environ.get("CARGO_TARGET_DIR", "target")
    parser.add_argument("archive_dir", nargs="?", type=Path, default=target_dir / "package",
                        help="Cargo's package archive directory (defaults to the current Cargo target directory's package subdirectory)")
    parser.add_argument("--kits-archive-dir", type=Path, help="Cargo's archive directory for the companion kits")
    args = parser.parse_args()
    errors = []
    try:
        errors.extend(check_workspace(args.archive_dir))
        if args.kits_archive_dir is not None:
            check_kits(args.kits_archive_dir)
    except (OSError, ValueError, tarfile.TarError, subprocess.CalledProcessError) as error:
        errors.append(str(error))
    for error in errors:
        print(error, file=sys.stderr)
    return int(bool(errors))


if __name__ == "__main__":
    sys.exit(main())
