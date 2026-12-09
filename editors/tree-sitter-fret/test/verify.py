"""Build and exercise the editor grammar in a caller-provided scratch directory."""

import argparse
import json
import os
from pathlib import Path
import re
import shutil
import subprocess
from tempfile import TemporaryDirectory


def read_exemplars(spec):
    document = spec.read_text(encoding="utf-8")
    section = re.search(r"^## 6\.[^\n]*\n(.*?)(?=^## |\Z)", document, re.MULTILINE | re.DOTALL)
    return re.findall(r"^```fret[ \t]*\n(.*?)^```[ \t]*$", section[1], re.MULTILINE | re.DOTALL) if section else []


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--scratch", type=Path, required=True)
    parser.add_argument("--tree-sitter", default="tree-sitter")
    parser.add_argument(
        "--exemplars-only", action="store_true",
        help="parse the three language specification exemplars without registries or examples",
    )
    args = parser.parse_args()
    executable = shutil.which(args.tree_sitter)
    if executable is None:
        parser.error("install the Tree-sitter CLI or pass --tree-sitter")
    executable = Path(executable).resolve()
    args.scratch.mkdir(parents=True, exist_ok=True)

    source = Path(__file__).resolve().parents[1]
    editors = source.parent
    repo = editors.parent
    exemplars = read_exemplars(repo / "docs" / "fret-language-spec.md")
    if len(exemplars) != 3:
        parser.error(f"expected 3 Fret exemplars in section 6, found {len(exemplars)}")
    if not args.exemplars_only:
        examples = sorted((repo / "examples").rglob("*.fret"))
        registries = sorted((repo / "registries").rglob("*.fret"))
        if not examples or not registries:
            parser.error("run this check from the Fret source checkout")

    zed = editors / "zed" / "languages" / "fret"
    for name in ("highlights", "indents", "brackets", "outline"):
        query = f"{name}.scm"
        if (source / "queries" / query).read_bytes() != (zed / query).read_bytes():
            parser.error(f"Zed {query} differs from the grammar query")

    with TemporaryDirectory(prefix="fret-grammar-", dir=args.scratch.resolve()) as temporary:
        work = Path(temporary)
        grammar = work / source.name
        (grammar / "src").mkdir(parents=True)
        for name in ("grammar.js", "tree-sitter.json", "src/scanner.c"):
            shutil.copyfile(source / name, grammar / name)
        for directory in ("queries", "test/corpus"):
            shutil.copytree(source / directory, grammar / directory)

        config = work / "config.json"
        config.write_text(json.dumps({"parser-directories": [str(work)]}), encoding="utf-8")
        exemplar_paths = []
        for letter, exemplar in zip("abc", exemplars):
            path = work / f"exemplar-{letter}.fret"
            path.write_text(exemplar, encoding="utf-8")
            exemplar_paths.append(path)
        env = dict(
            os.environ,
            TREE_SITTER_LIBDIR=str(work / "lib"),
            XDG_CACHE_HOME=str(work / "cache"),
            TMPDIR=str(work),
        )

        def run(*arguments, stdout=None):
            subprocess.run([executable, *arguments], cwd=grammar, env=env, check=True, stdout=stdout)

        run("generate")
        run("test", "--show-fields", "--config-path", config)
        run("parse", "--quiet", "--config-path", config, *exemplar_paths)
        for query in sorted((grammar / "queries").glob("*.scm")):
            run("query", "--quiet", "--config-path", config, query, *exemplar_paths, stdout=subprocess.DEVNULL)
        run("highlight", "--config-path", config, *exemplar_paths, stdout=subprocess.DEVNULL)
        print(f"Parsed {len(exemplars)} language specification exemplars and verified query parity.", flush=True)

        if not args.exemplars_only:
            paths = work / "paths.txt"
            paths.write_text("\n".join(map(str, registries + examples)) + "\n", encoding="utf-8")
            run("parse", "--quiet", "--stat", "--paths", paths, "--config-path", config)
            print(f"Parsed {len(registries)} registry and {len(examples)} example files without syntax errors.")


if __name__ == "__main__":
    main()
