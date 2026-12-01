#!/usr/bin/env python3
"""Verify the seven workspace archives against their local release files."""

from __future__ import annotations

import argparse
import json
from pathlib import Path, PurePosixPath
import subprocess
import sys
import tarfile

ROOT = Path(__file__).resolve().parent.parent
LICENSES = ("LICENSE-APACHE", "LICENSE-MIT")
TEST_DIRECTORIES = {"tests", "fixtures", "test-fixtures", "testdata", "goldens", "snapshots"}


def check_archive(path: Path, expected: dict[str, bytes]) -> None:
    root = PurePosixPath(path.stem)
    found: set[str] = set()
    with tarfile.open(path, "r:gz") as archive:
        for member in archive:
            relative = PurePosixPath(member.name).relative_to(root)
            if relative.name == "tests.rs" or not TEST_DIRECTORIES.isdisjoint(relative.parts):
                raise ValueError(f"{path.name}: test path included: {relative}")
            if len(relative.parts) != 1 or relative.name not in expected:
                continue
            name = relative.name
            if name in found or not member.isfile():
                raise ValueError(f"{path.name}: expected one regular {name} file")
            with archive.extractfile(member) as payload:
                if payload.read() != expected[name]:
                    raise ValueError(f"{path.name}: {name} does not match the source bytes")
            found.add(name)
    missing = sorted(expected.keys() - found)
    if missing:
        raise ValueError(f"{path.name}: missing {', '.join(missing)}")


def check_workspace(archive_dir: Path) -> None:
    metadata = json.loads(subprocess.check_output(
        ["cargo", "metadata", "--no-deps", "--format-version", "1", "--locked"],
        cwd=ROOT,
        text=True,
    ))
    members = set(metadata["workspace_members"])
    packages = [package for package in metadata["packages"] if package["id"] in members]
    if len(packages) != 7:
        raise ValueError(f"expected 7 workspace packages, found {len(packages)}")

    licenses = {name: (ROOT / name).read_bytes() for name in LICENSES}
    for package in sorted(packages, key=lambda package: package["name"]):
        crate_dir = Path(package["manifest_path"]).parent
        local_readme = crate_dir / "README.md"
        readme = package["readme"]
        if readme is None or crate_dir / readme != local_readme:
            raise ValueError(f"{package['name']}: readme must point to the crate's README.md")
        path = archive_dir / f"{package['name']}-{package['version']}.crate"
        check_archive(path, {**licenses, "README.md": local_readme.read_bytes()})
        print(f"Verified {path.name}")


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("archive_dir", type=Path, help="Cargo's package archive directory")
    args = parser.parse_args()
    try:
        check_workspace(args.archive_dir)
    except (OSError, ValueError, tarfile.TarError, subprocess.CalledProcessError) as error:
        print(error, file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main())
