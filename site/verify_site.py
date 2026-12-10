#!/usr/bin/env python3
"""Verify a built Fret Pages site using only the Python standard library."""

from __future__ import annotations

import argparse
import gzip
import json
import posixpath
import re
import sys
from html.parser import HTMLParser
from pathlib import Path
from urllib.parse import unquote, urlsplit

README = Path(__file__).resolve().parent.parent / "README.md"
CORE_DOCS = (
    "docs/architecture.md",
    "docs/contracts.md",
    "docs/fret-language-spec.md",
    "docs/fret-pkg-abi-spec.md",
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
    "demos/phantom-hud/index.html",
    "demos/three-kingdoms/index.html",
    "demos/studio/index.html",
    "assets/style.css",
    "assets/fret-icon.svg",
    "assets/fret-mono.svg",
    "assets/favicon.svg",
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
    "demos/phantom-hud/phantom_hud.fret",
    "demos/three-kingdoms/three_kingdoms_menu.fret",
    "demos/three-kingdoms/fonts/NotoSansSC-Menu.ttf",
    "demos/three-kingdoms/fonts/OFL.txt",
    *CORE_DOCS,
    "llms.txt",
    "llms-full.txt",
)

# Gzip byte ceilings for the optimized release binaries, allowing roughly 10%
# growth over the measured Phase 2 baseline. Sandbox, Playground and the game
# demos include the source compiler. Playground also serves the Gallery.
WASM_BUNDLES = {
    "demos/sandbox/pkg/embedded_3d_sandbox": 5_800_000,
    "demos/playground/pkg/fret_web_player": 4_650_000,
    "demos/phantom-hud/pkg/phantom_hud_web": 3_750_000,
    "demos/three-kingdoms/pkg/three_kingdoms_web": 3_800_000,
    "demos/studio/pkg/studio_web": 430_000,
}
BUILD_FLAG = {b"export const hasWasm = false;\n": False, b"export const hasWasm = true;\n": True}
WASM_HEADER = b"\0asm\x01\x00\x00\x00"
INDEX_LINK = re.compile(r"^\s*[-+*]\s+\[[^\]]+\]\(\s*(?:<([^>]+)>|([^()\s]+))\s*\)")
FRET_EXAMPLE = re.compile(r"^```fret[ \t]*\n(.*?)^```[ \t]*$", re.MULTILINE | re.DOTALL)


class Page(HTMLParser):
    def __init__(self) -> None:
        super().__init__()
        self.anchors: set[str] = set()
        self.links: list[tuple[int, str]] = []
        self.fret_snippets: list[tuple[str, list[str]]] = []
        self.in_fret_snippet = False

    def handle_starttag(self, tag: str, attrs: list[tuple[str, str | None]]) -> None:
        line, _ = self.getpos()
        for attr, value in attrs:
            if value is None:
                continue
            if attr == "id" or (tag == "a" and attr == "name"):
                self.anchors.add(value)
                if attr == "id" and value == "fret-snippet":
                    self.fret_snippets.append((tag, []))
                    if tag == "code":
                        self.in_fret_snippet = True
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

    def handle_endtag(self, tag: str) -> None:
        if tag == "code":
            self.in_fret_snippet = False

    def handle_data(self, data: str) -> None:
        if self.in_fret_snippet and self.fret_snippets:
            self.fret_snippets[-1][1].append(data)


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
        for bundle, max_gzip in WASM_BUNDLES.items():
            glue_name, wasm_name = f"{bundle}.js", f"{bundle}_bg.wasm"
            bundle_files.update((glue_name, wasm_name))
            if glue_name not in files:
                errors.append(f"missing WASM glue {glue_name}")
            elif posixpath.basename(wasm_name) not in files[glue_name].read_text(encoding="utf-8"):
                errors.append(f"{glue_name} must load {posixpath.basename(wasm_name)}")
            if wasm_name not in files:
                errors.append(f"missing WASM binary {wasm_name}")
            else:
                binary = files[wasm_name].read_bytes()
                if not binary.startswith(WASM_HEADER) or len(binary) == len(WASM_HEADER):
                    errors.append(f"invalid WASM binary {wasm_name}")
                else:
                    size = len(gzip.compress(binary, mtime=0))
                    if size > max_gzip:
                        errors.append(f"{wasm_name} exceeds its gzip budget ({size:,} B > {max_gzip:,} B)")

    for name in files:
        if (name.lower().endswith(".wasm") or "pkg" in name.split("/")) and name not in bundle_files:
            errors.append(f"unexpected WASM package file {name}")
    if require_wasm or has_wasm:
        verify_sprites(files, errors)


def verify_sprites(files: dict[str, Path], errors: list[str]) -> None:
    directory = "demos/three-kingdoms/sprites/"
    name = directory + "index.json"
    if name not in files:
        errors.append(f"missing sprite manifest {name}")
        return
    manifest = json.loads(files[name].read_text(encoding="utf-8"))
    if not isinstance(manifest, dict) or not manifest:
        errors.append(f"invalid sprite manifest {name}")
        return
    listed = set()
    for key, value in manifest.items():
        if not re.fullmatch(r"[0-9]+", key) or not isinstance(value, str) or not re.fullmatch(r"[a-z0-9_]+\.webp", value):
            errors.append(f"invalid texture entry {key!r} in {name}")
            continue
        path = directory + value
        if path in listed:
            errors.append(f"multiple texture IDs reference {path}")
        listed.add(path)
        if path not in files:
            errors.append(f"missing WebP sprite {path}")
            continue
        with files[path].open("rb") as sprite:
            header = sprite.read(12)
        if header[:4] != b"RIFF" or header[8:12] != b"WEBP":
            errors.append(f"invalid WebP sprite {path}")
    for path in files:
        if path.startswith(directory) and path != name and path not in listed:
            errors.append(f"unexpected sprite asset {path}")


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

    if landing := pages.get("index.html"):
        if len(landing.fret_snippets) != 1 or landing.fret_snippets[0][0] != "code":
            errors.append("index.html must contain exactly one <code id=\"fret-snippet\"> element")
        else:
            snippet = "".join(landing.fret_snippets[0][1]).rstrip("\n")
            examples = FRET_EXAMPLE.findall(README.read_text(encoding="utf-8"))
            if not snippet or not any(snippet == example.rstrip("\n") for example in examples):
                errors.append("index.html #fret-snippet must match a fenced Fret example in README.md")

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
    parser.add_argument("--require-wasm", action="store_true", help="Require the WASM demo bundles and their assets")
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
