#!/usr/bin/env python3
"""Check relative Markdown links throughout the repository and within skill packages."""

from __future__ import annotations

import os
import re
import sys
from collections.abc import Iterator
from functools import cache
from html import unescape
from pathlib import Path
from urllib.parse import unquote

ROOT = Path(__file__).resolve().parent.parent
QUOTE_PREFIX_RE = re.compile(r"(?:[ ]{0,3}>[ \t]?)+")
LIST_MARKER = r"(?:[-+*]|[0-9]{1,9}[.)])[ \t]+"
LIST_PREFIX_RE = re.compile(rf"[ \t]*{LIST_MARKER}")
FENCE_RE = re.compile(r"[ \t]*(`{3,}|~{3,})(.*)")
CODE_SPAN_RE = re.compile(r"(`+)(?!`)(?:(?!\n[ \t]*\n)[\s\S])*?(?<!`)\1(?!`)")
LINK_MARK_RE = re.compile(
    rf"(?P<reference>^[ ]{{0,3}}(?:{LIST_MARKER})?\[(?!\^)(?:\\.|[^\]\\\n])+\]:[ \t]*(?:\n[ \t]*)?)"
    r"|(?P<paragraph_end>\n[ \t]*\n)|<!--(?s:.*?)-->|\\[\\\[\]`]|`+|\[|\]",
    re.MULTILINE,
)
INLINE_START_RE = re.compile(r"\([ \t\n]*")
ANGLE_DEST_RE = re.compile(r"<((?:\\.|[^<>\\\n])*)>")
DEST_TOKEN_RE = re.compile(r"\\[^\w\s]|[^\s()\\]+|[()\\]")
INLINE_END_RE = re.compile(
    r"""(?:\s+(?:"(?:\\.|[^"\\])*"|'(?:\\.|[^'\\])*'|\((?:\\.|[^()\\])*\)))?\s*\)"""
)
ESCAPE_RE = re.compile(r"\\([!-/:-@\[-`{-~])")
SCHEME_RE = re.compile(r"[A-Za-z][A-Za-z0-9+.-]*:")
HEADING_RE = re.compile(
    r"^ {0,3}(?:#{1,6}[ \t]+(?P<atx>\S[^\n]*)|(?P<setext>\S[^\n]*)\n {0,3}(?:=+|-+)[ \t]*)$",
    re.MULTILINE,
)
HTML_ANCHOR_RE = re.compile(r'''<[A-Za-z][^>]*?\s(?:id|name)=(?:"([^"]+)"|'([^']+)')[^>]*>''')


def markdown_prose(text: str) -> str:
    lines = []
    fence = ""
    fence_depth = 0
    for line in text.split("\n"):
        quote = QUOTE_PREFIX_RE.match(line)
        quote_depth = quote[0].count(">") if quote else 0
        content = line[quote.end():] if quote else line
        if quote_depth < fence_depth:
            fence = ""

        list_prefix = LIST_PREFIX_RE.match(content)
        marker = FENCE_RE.match(content, list_prefix.end() if list_prefix else 0)
        if fence:
            if (
                quote_depth == fence_depth
                and list_prefix is None
                and marker
                and marker[1].startswith(fence)
                and not marker[2].strip()
            ):
                fence = ""
            lines.append("")
        elif marker and (marker[1].startswith("~") or "`" not in marker[2]):
            fence = marker[1]
            fence_depth = quote_depth
            lines.append("")
        else:
            lines.append(content)
    return "\n".join(lines)


def read_destination(text: str, start: int) -> tuple[str, int]:
    if angle := ANGLE_DEST_RE.match(text, start):
        return angle[1], angle.end()

    end, depth = start, 0
    while token := DEST_TOKEN_RE.match(text, end):
        if token[0] == ")" and depth == 0:
            break
        if token[0] == "(":
            depth += 1
        elif token[0] == ")":
            depth -= 1
        end = token.end()
    return ("", start) if depth else (text[start:end], end)


def link_destinations(text: str) -> Iterator[tuple[int, str]]:
    brackets: list[int] = []
    cursor = 0
    while mark := LINK_MARK_RE.search(text, cursor):
        cursor = mark.end()
        reference = mark.lastgroup == "reference"
        if reference:
            start, pos = mark.start(), cursor
        elif mark[0] == "]" and brackets:
            start = brackets.pop()
            if (opening := INLINE_START_RE.match(text, cursor)) is None:
                continue
            pos = opening.end()
        elif mark.lastgroup == "paragraph_end":
            brackets.clear()
            continue
        elif mark[0] == "[":
            brackets.append(mark.start())
            continue
        else:
            if mark[0].startswith("`") and (span := CODE_SPAN_RE.match(text, mark.start())):
                cursor = span.end()
            continue

        destination, end = read_destination(text, pos)
        if reference:
            cursor = end
        elif closing := INLINE_END_RE.match(text, end):
            cursor = closing.end()
        else:
            continue
        if destination:
            yield start, destination


@cache
def markdown_anchors(path: Path) -> set[str]:
    text = re.sub(r"<!--.*?-->", "", markdown_prose(path.read_text(encoding="utf-8")), flags=re.DOTALL)
    headings: set[str] = set()
    for heading in HEADING_RE.finditer(text):
        title = heading["atx"] or heading["setext"]
        title = re.sub(r"[ \t]+#+[ \t]*$", "", title).strip()
        title = re.sub(r"\[([^\]]+)\](?:\([^)]*\)|\[[^\]]*\])", r"\1", title)
        title = CODE_SPAN_RE.sub(lambda span: span[0].replace("<", "&lt;").replace(">", "&gt;"), title)
        title = unescape(re.sub(r"</?[A-Za-z][^>]*>", "", title))
        slug = re.sub(r"[^\w -]", "", title.lower()).replace(" ", "-")
        anchor, duplicate = slug, 1
        while anchor in headings:
            anchor = f"{slug}-{duplicate}"
            duplicate += 1
        headings.add(anchor)
    return headings | {first or second for first, second in HTML_ANCHOR_RE.findall(text)}


def check_markdown_file(path: Path) -> list[str]:
    text = markdown_prose(path.read_text(encoding="utf-8"))
    source = path.relative_to(ROOT)
    skill = None
    if source.parts[:2] == (".agents", "skills") and len(source.parts) > 3:
        skill = ROOT / ".agents" / "skills" / source.parts[2]
    errors: list[str] = []
    for offset, raw in link_destinations(text):
        link = unescape(ESCAPE_RE.sub(r"\1", raw))
        if link.startswith("//") or SCHEME_RE.match(link):
            continue
        destination, _, fragment = link.partition("#")
        rel = unquote(destination.split("?", 1)[0])
        fragment = unquote(fragment)
        if not rel and not fragment:
            continue
        line = text.count("\n", 0, offset) + 1
        location = f"{source}:{line}"
        try:
            target = (path.parent / (rel or path.name)).resolve()
        except (OSError, RuntimeError, ValueError):
            errors.append(f"{location}: broken relative link `{raw}`")
            continue
        if skill and not target.is_relative_to(skill):
            errors.append(
                f"{location}: relative link `{raw}` escapes skill package `{skill.relative_to(ROOT)}`"
            )
        elif not target.is_relative_to(ROOT):
            errors.append(f"{location}: relative link `{raw}` escapes the repository")
        elif not target.exists():
            errors.append(f"{location}: broken relative link `{raw}`")
        elif fragment and target.suffix.lower() == ".md" and target.is_file():
            if fragment not in markdown_anchors(target):
                errors.append(f"{location}: missing Markdown anchor in relative link `{raw}`")
    return errors


SKIP_DIRS = {".git", "build", "dist", "node_modules", "pkg", "repo-ref", "target"}


def collect_markdown_files() -> list[Path]:
    files: list[Path] = []
    for dirpath, dirnames, filenames in os.walk(ROOT):
        dirnames[:] = [name for name in sorted(dirnames) if name not in SKIP_DIRS]
        for filename in sorted(filenames):
            if filename.lower().endswith(".md"):
                files.append(Path(dirpath) / filename)
    return sorted(files)


def main() -> int:
    files = collect_markdown_files()
    all_errors = [error for path in files for error in check_markdown_file(path)]

    if all_errors:
        print("Documentation link checks FAILED:", file=sys.stderr)
        for err in all_errors:
            print(f"  - {err}", file=sys.stderr)
        return 1

    print(
        f"Documentation checks passed ({len(files)} markdown files verified, 0 broken or escaping relative links)."
    )
    return 0


if __name__ == "__main__":
    sys.exit(main())
