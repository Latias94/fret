# Fret editor support

VS Code and Zed recognize `.fret` files and highlight Route Ω `@fret(1)` syntax. The optional language
server runs over stdio. Install `fret-lsp` separately and put it on the editor's `PATH`, or configure
an absolute executable path in the editor's user settings.

Build and install it from this checkout with `cargo install --path kits/fret-lsp --locked`.
Both editors launch the binary with an empty argument list by default. The server checks unsaved
imports, offers quick fixes and semantic navigation, and formats documents with the same engine
as `fret fmt`.

## VS Code

VS Code uses the bundled TextMate grammar for `source.fret`, with highlighting available on file open.
With Node.js and the `code` CLI installed, run these commands from the repository:

```sh
cd editors/vscode
npm install
npx @vscode/vsce package --out fret.vsix
code --install-extension fret.vsix
```

For a development session with highlighting only, run `code --extensionDevelopmentPath="$PWD"`
from `editors/vscode`. To enable the server, open a trusted workspace, set the following user
settings, and run **Developer: Reload Window**. Omit `fret.lsp.path` to use `PATH`.

```json
{
  "fret.lsp.enabled": true,
  "fret.lsp.path": "/path/to/fret-lsp",
  "fret.lsp.args": []
}
```

## Zed

The extension bundles Fret's highlights, indentation, bracket and outline queries. The grammar
revision in `zed/extension.toml` fetches generated C sources from the Fret grammar release tag.
Once that revision is available, install Rust with `rustup`, then run **zed: install dev extension**
and select `editors/zed`.
[Zed extension prerequisites](https://zed.dev/docs/extensions/developing-extensions#developing-an-extension-locally)

To enable the server, add `fret-lsp` to Fret's `language_servers`. Omit `binary` to resolve the
executable from `PATH`. On older Zed releases that auto-start the server, use
`"language_servers": ["!fret-lsp"]` to disable it.

```json
{
  "languages": { "Fret": { "language_servers": ["fret-lsp"] } },
  "lsp": {
    "fret-lsp": { "binary": { "path": "/path/to/fret-lsp", "arguments": [] } }
  }
}
```

To load local highlighting before the grammar revision is published, build the grammar with the
Tree-sitter CLI and Emscripten in an absolute scratch directory. Open a module in an isolated Zed
profile.

```sh
scratch=/path/to/scratch
grammar="$scratch/tree-sitter-fret"
extension="$scratch/zed/extensions/installed/fret"
mkdir -p "$scratch" "$extension/grammars"
cp -R editors/tree-sitter-fret "$scratch/"
cp -R editors/zed/extension.toml editors/zed/languages "$extension/"
(cd "$grammar" && tree-sitter generate && tree-sitter build --wasm --output "$extension/grammars/fret.wasm")
printf '%s\n' '@fret(1)' 'export component Demo() { col { text("Hello, Fret") } }' > "$scratch/demo.fret"
zed --user-data-dir "$scratch/zed" "$scratch/demo.fret"
```

## Package manifests

Use your editor's TOML support for `fret.toml`. For schema validation with Taplo, copy
`fret.schema.json` next to `fret.toml` and put `#:schema ./fret.schema.json` at the top of the
manifest. The schema covers the package and workspace tables. [Manifest schema](vscode/schemas/fret.schema.json)
and [Package and Binary ABI Specification](../docs/fret-pkg-abi-spec.md).

## Tree-sitter

The source grammar and editor queries live in [tree-sitter-fret](tree-sitter-fret/). The grammar
supplies syntax trees for editors. `fret check` and `fret-lsp` validate types, imports and directive
payloads. Use Tree-sitter CLI 0.25.10 or newer with Node.js and a C compiler. From the repository root,
run the corpus, parse the three §6 exemplars, and check query compatibility and Zed parity.
[Language specification](../docs/fret-language-spec.md)

```sh
scratch=/path/to/scratch
python3 editors/tree-sitter-fret/test/verify.py --scratch "$scratch" --exemplars-only
node --test editors/vscode/extension.test.cjs
```

Omit `--exemplars-only` to also parse every `.fret` file in `registries/` and `examples/`.

Generate the parser from the grammar directory in scratch to use it in other editors. Neovim can load
the parser built by `tree-sitter build --output fret.so` from `parser/fret.so` on its runtime path.
Place `highlights.scm`, `locals.scm` and `folds.scm` under `queries/fret/` on that path. Register the
extension with `vim.filetype.add({ extension = { fret = "fret" } })` and start Tree-sitter with
`vim.treesitter.start()` in the `fret` filetype handler.

In Helix, point `[[grammar]]` at the generated grammar directory and associate `.fret` with it in
`languages.toml`. Run `hx --grammar build` and place `highlights.scm`, `indents.scm` and `locals.scm`
under `runtime/queries/fret/` in the Helix configuration directory.

```toml
[[grammar]]
name = "fret"
source = { path = "/path/to/scratch/tree-sitter-fret" }

[[language]]
name = "fret"
scope = "source.fret"
file-types = ["fret"]
comment-token = "//"
indent = { tab-width = 4, unit = "    " }
```
