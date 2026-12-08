#!/usr/bin/env python3
"""Verify a built Fret Pages site using only the Python standard library."""

from __future__ import annotations

import argparse
import posixpath
import re
import sys
from html.parser import HTMLParser
from pathlib import Path
from urllib.parse import unquote, urlsplit

CORE_DOCS = (
    "docs/architecture.md",
    "docs/contracts.md",
    "docs/fret-language-spec.md",
    "docs/ebnf-quickref.md",
)
REQUIRED_FILES = (
    "index.html",
    "LICENSE-MIT",
    "LICENSE-APACHE",
    "demos/index.html",
    "demos/sandbox/index.html",
    "demos/playground/index.html",
    "demos/gallery/index.html",
    "assets/style.css",
    "assets/fret-icon.svg",
    "assets/site-build.js",
    "assets/fonts/InterVariable.ttf",
    "assets/fonts/JetBrainsMonoVariable.ttf",
    "assets/fonts/LICENSE-Inter.txt",
    "assets/fonts/LICENSE-JetBrainsMono.txt",
    "media/dual-dark.png",
    "media/phantom_hud_showcase.gif",
    "media/studio_workbench_showcase.gif",
    "media/three_kingdoms_showcase.gif",
    "demos/sandbox/embedded_3d_sandbox_gamepad.mjs",
    "demos/sandbox/sandbox_hud.fret",
    "demos/sandbox/hud_glow.wgsl",
    "demos/sandbox/hud_particles.wgsl",
    "demos/sandbox/NotoSansHebrew.ttf",
    "demos/sandbox/NotoSansHebrew-OFL.txt",
    "demos/playground/presets/game-hud.fret",
    "demos/playground/presets/focus-draft.fret",
    "demos/playground/presets/backdrop-blur.fret",
    "demos/playground/presets/dual-skin.fret",
    "demos/playground/presets/virtual-list.fret",
    "demos/gallery/stories/app.fret",
    "demos/gallery/stories/studio.fret",
    *CORE_DOCS,
    "llms.txt",
    "llms-full.txt",
)

WASM_BUNDLES = (
    "demos/sandbox/pkg/embedded_3d_sandbox",
    "demos/playground/pkg/fret_web_player",
)
BUILD_FLAG = {b"export const hasWasm = false;\n": False, b"export const hasWasm = true;\n": True}
WASM_HEADER = b"\0asm\x01\x00\x00\x00"
INDEX_LINK = re.compile(r"^\s*[-+*]\s+\[[^\]]+\]\(\s*(?:<([^>]+)>|([^()\s]+))\s*\)")


class Page(HTMLParser):
    def __init__(self) -> None:
        super().__init__()
        self.anchors: set[str] = set()
        self.links: list[tuple[int, str]] = []

    def handle_starttag(self, tag: str, attrs: list[tuple[str, str | None]]) -> None:
        line, _ = self.getpos()
        for attr, value in attrs:
            if value is None:
                continue
            if attr == "id" or (tag == "a" and attr == "name"):
                self.anchors.add(value)
            elif attr in {"href", "src", "poster"}:
                self.links.append((line, value))
            elif attr == "srcset":
                # A URL token may contain commas, as in a data URL.
                remaining = value
                while remaining := remaining.lstrip(" ,\t\r\n\f"):
                    url, *tail = remaining.split(None, 1)
                    self.links.append((line, url.rstrip(",")))
                    remaining = tail[0] if tail else ""
                    if not url.endswith(","):
                        remaining = remaining.partition(",")[2]


def link_error(
    source: str, value: str, files: dict[str, Path], pages: dict[str, Page]
) -> str | None:
    try:
        url = urlsplit(value.strip())
    except ValueError:
        return f"invalid URL {value!r}"
    if url.scheme or url.netloc:
        return None
    path = unquote(url.path)
    if path.startswith("/"):
        return f"root-relative URL {value!r} breaks Pages project paths"
    if "\\" in path:
        return f"invalid path separator in {value!r}"

    target = posixpath.normpath(posixpath.join(posixpath.dirname(source), path)) if path else source
    if target == ".." or target.startswith("../"):
        return f"URL {value!r} escapes the site directory"
    if path.endswith("/") or target not in files:
        target = posixpath.normpath(posixpath.join(target, "index.html"))
    if target not in files:
        return f"missing target for {value!r}"

    fragment = unquote(url.fragment.split(":~:", 1)[0])
    if target in pages and fragment and fragment.lower() != "top":
        if fragment not in pages[target].anchors:
            return f"missing anchor #{fragment} in {target} (from {value!r})"
    return None


def verify_wasm(files: dict[str, Path], require_wasm: bool, errors: list[str]) -> None:
    flag = files.get("assets/site-build.js")
    has_wasm = BUILD_FLAG.get(flag.read_bytes()) if flag else None
    if flag and has_wasm is None:
        errors.append("assets/site-build.js must export hasWasm as true or false")
    if require_wasm and has_wasm is not True:
        errors.append("assets/site-build.js must export hasWasm = true for a WASM release")

    bundle_files = set()
    if require_wasm or has_wasm:
        for bundle in WASM_BUNDLES:
            glue_name, wasm_name = f"{bundle}.js", f"{bundle}_bg.wasm"
            bundle_files.update((glue_name, wasm_name))
            if glue_name not in files:
                errors.append(f"missing WASM glue {glue_name}")
            elif posixpath.basename(wasm_name) not in files[glue_name].read_text(encoding="utf-8"):
                errors.append(f"{glue_name} must load {posixpath.basename(wasm_name)}")
            if wasm_name not in files:
                errors.append(f"missing WASM binary {wasm_name}")
            else:
                with files[wasm_name].open("rb") as binary:
                    if binary.read(8) != WASM_HEADER or not binary.read(1):
                        errors.append(f"invalid WASM binary {wasm_name}")

    for name in files:
        if (name.lower().endswith(".wasm") or "pkg" in name.split("/")) and name not in bundle_files:
            errors.append(f"unexpected WASM package file {name}")


def verify(dist: Path, require_wasm: bool) -> list[str]:
    if not dist.is_dir():
        return [f"site directory does not exist: {dist}"]

    files: dict[str, Path] = {}
    pages: dict[str, Page] = {}
    errors: list[str] = []
    for path in sorted(dist.rglob("*")):
        name = path.relative_to(dist).as_posix()
        if path.is_symlink():
            errors.append(f"symlink in Pages output: {name}")
        elif path.is_file():
            files[name] = path
            if path.suffix.lower() in {".html", ".htm"}:
                page = Page()
                page.feed(path.read_text(encoding="utf-8"))
                page.close()
                pages[name] = page

    if ".nojekyll" not in files:
        errors.append("missing .nojekyll")
    for name in REQUIRED_FILES:
        if name not in files or files[name].stat().st_size == 0:
            errors.append(f"missing or empty required file {name}")

    links = [(source, line, target) for source, page in pages.items() for line, target in page.links]
    if "llms.txt" in files:
        index = files["llms.txt"].read_text(encoding="utf-8")
        index_links = []
        for line, text in enumerate(index.splitlines(), 1):
            match = INDEX_LINK.match(text)
            if match:
                index_links.append(("llms.txt", line, match[1] or match[2]))
        if not index_links:
            errors.append("llms.txt contains no Markdown links")
        links.extend(index_links)
    if "llms-full.txt" in files:
        full = files["llms-full.txt"].read_text(encoding="utf-8")
        for name in CORE_DOCS:
            if name in files and files[name].read_text(encoding="utf-8").rstrip("\n") not in full:
                errors.append(f"llms-full.txt is missing {name}")

    for source, line, target in links:
        error = link_error(source, target, files, pages)
        if error:
            errors.append(f"{source}:{line}: {error}")
    verify_wasm(files, require_wasm, errors)
    return errors


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--dist", required=True, type=Path, help="Path to the assembled site")
    parser.add_argument("--require-wasm", action="store_true", help="Require both WASM demo bundles")
    args = parser.parse_args()

    try:
        errors = verify(args.dist.resolve(), args.require_wasm)
    except (OSError, ValueError) as error:
        errors = [str(error)]
    if errors:
        print("Site verification failed:", file=sys.stderr)
        for error in errors:
            print(f"  {error}", file=sys.stderr)
        return 1

    print(f"Verified Fret site at {args.dist}")
    return 0


if __name__ == "__main__":
    sys.exit(main())
