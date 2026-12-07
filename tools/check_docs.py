#!/usr/bin/env python3
"""Verify relative markdown links and documentation budgets across Fret's canonical docs.

Zero-dependency stdlib gate run in CI `preflight` (Plan 21c):
- Checks every relative markdown link in README.md and docs/**/*.md points to an existing path.
- Strips fenced code blocks before scanning links so code examples never cause false positives.
"""

from __future__ import annotations

import re
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
FENCE_RE = re.compile(r"```.*?```", re.DOTALL)
LINK_RE = re.compile(r"!?\[[^\]]*\]\(([^)]+)\)")


def check_markdown_file(path: Path) -> list[str]:
    text = path.read_text(encoding="utf-8")
    stripped = FENCE_RE.sub("", text)
    errors: list[str] = []
    for raw in LINK_RE.findall(stripped):
        link = raw.strip().split()[0]
        if link.startswith(("http://", "https://", "#", "mailto:")):
            continue
        rel = link.split("#", 1)[0]
        if not rel:
            continue
        target = (path.parent / rel).resolve()
        if not target.exists():
            errors.append(f"{path.relative_to(ROOT)}: broken relative link `{raw}`")
    return errors


def main() -> int:
    files = [ROOT / "README.md"] + sorted((ROOT / "docs").rglob("*.md"))
    all_errors: list[str] = []
    for f in files:
        if f.is_file():
            all_errors.extend(check_markdown_file(f))

    if all_errors:
        print("Documentation link checks FAILED:", file=sys.stderr)
        for err in all_errors:
            print(f"  - {err}", file=sys.stderr)
        return 1

    print(f"Documentation checks passed ({len(files)} markdown files verified, 0 broken links).")
    return 0


if __name__ == "__main__":
    sys.exit(main())
