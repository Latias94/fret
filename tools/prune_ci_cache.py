#!/usr/bin/env python3
"""Prune bloated transient artifacts from Cargo target directories before saving CI caches.

Keeps third-party compiled `.rlib`/`.rmeta`/proc-macro/build-script artifacts AND warmed
workspace `.rlib`/`.rmeta` metadata while stripping large linked test/example executables,
debug symbol bundles (`.dSYM`/`.pdb`), incremental caches, and temporary packaging outputs.
This keeps GitHub Actions Tier-1 caches compact (~350-750 MB) and fast to restore (<15s)
without exceeding GitHub's 10 GB per-repository cache ceiling.
"""

from __future__ import annotations

import argparse
import os
import shutil
import sys
from pathlib import Path

REMOVE_DIR_NAMES = {"incremental", "examples", "ci-package", "ci-package-kits"}
REMOVE_SUFFIXES = (".pdb", ".dSYM", ".ilk", ".exp")


def dir_size(path: Path) -> int:
    total = 0
    for root, _, files in os.walk(path):
        for name in files:
            try:
                total += (Path(root) / name).stat().st_size
            except OSError:
                pass
    return total


def is_prunable_binary(path: Path) -> bool:
    if not path.is_file():
        return False
    name = path.name
    if any(name.endswith(sfx) for sfx in REMOVE_SUFFIXES):
        return True
    # Strip large linked test/example executables inside `deps/` while keeping all `.rlib`/`.rmeta`/`.so`/`.dylib`/`.dll`/`.d`
    keep_exts = (".rlib", ".rmeta", ".so", ".dylib", ".dll", ".d", ".a", ".lib", ".wasm")
    if name.endswith(keep_exts):
        return False
    # Linked integration test binaries in `<profile>/deps/` have no extension on Unix or `.exe` on Windows
    if path.parent.name == "deps":
        if name.endswith(".exe"):
            return True
        if "." not in name and os.access(path, os.X_OK):
            return True
    return False


def prune_target_dir(target_dir: Path) -> tuple[int, int]:
    if not target_dir.exists():
        return 0, 0
    before = dir_size(target_dir)

    for root, dirs, files in os.walk(target_dir, topdown=True):
        root_path = Path(root)
        # Drop known transient directories
        for d in list(dirs):
            d_path = root_path / d
            if d in REMOVE_DIR_NAMES or d.endswith(".dSYM"):
                shutil.rmtree(d_path, ignore_errors=True)
                dirs.remove(d)

        for name in files:
            f_path = root_path / name
            if is_prunable_binary(f_path):
                try:
                    f_path.unlink()
                except OSError:
                    pass

    after = dir_size(target_dir)
    return before, after


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument("dirs", nargs="+", type=Path, help="Cargo target directories to prune")
    args = parser.parse_args()

    total_before = 0
    total_after = 0
    for d in args.dirs:
        b, a = prune_target_dir(d)
        total_before += b
        total_after += a
        if b > 0:
            print(
                f"Pruned {d}: {b / (1024 * 1024):.1f} MiB -> {a / (1024 * 1024):.1f} MiB "
                f"(saved {(b - a) / (1024 * 1024):.1f} MiB)"
            )
    print(
        f"Total CI cache target size: {total_before / (1024 * 1024):.1f} MiB -> "
        f"{total_after / (1024 * 1024):.1f} MiB"
    )
    return 0


if __name__ == "__main__":
    sys.exit(main())
