"""Build and exercise the editor grammar in a caller-provided scratch directory."""

import argparse
import json
import os
from pathlib import Path
import shutil
import subprocess
from tempfile import TemporaryDirectory


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--scratch", type=Path, required=True)
    parser.add_argument("--tree-sitter", default="tree-sitter")
    args = parser.parse_args()
    executable = shutil.which(args.tree_sitter)
    if executable is None:
        parser.error("install the Tree-sitter CLI or pass --tree-sitter")
    executable = Path(executable).resolve()
    args.scratch.mkdir(parents=True, exist_ok=True)

    source = Path(__file__).resolve().parents[1]
    editors = source.parent
    repo = editors.parent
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
        paths = work / "paths.txt"
        paths.write_text("\n".join(map(str, registries + examples)) + "\n", encoding="utf-8")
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
        run("parse", "--quiet", "--paths", paths, "--config-path", config)
        for query in sorted((grammar / "queries").glob("*.scm")):
            run("query", "--quiet", "--config-path", config, query, examples[0], stdout=subprocess.DEVNULL)
        run("highlight", "--config-path", config, examples[0], stdout=subprocess.DEVNULL)

    print(f"Parsed {len(registries)} registry and {len(examples)} example files without syntax errors.")


if __name__ == "__main__":
    main()
