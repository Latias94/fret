# Fret editor support

Both editors recognize `.fret` and highlight KDL v2 and Fret syntax. The optional language server
runs over stdio. Install `fret-lsp` separately and put it on the editor's `PATH`, or configure an
absolute executable path in the editor's user settings.

Build and install it from this checkout with `cargo install --path kits/fret-lsp --locked`.
Both editors launch the binary with an empty argument list by default. The server checks unsaved
imports, offers quick fixes and semantic navigation, and formats documents with the same engine
as `fret fmt`.

## VS Code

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

Install Rust with `rustup`. In Zed, run **zed: install dev extension** and select `editors/zed`.
Zed builds the extension and the pinned Tree-sitter KDL grammar on first install. The grammar
recognizes interpolation at the string-fragment level. [Zed extension prerequisites](https://zed.dev/docs/extensions/developing-extensions#developing-an-extension-locally)

To enable the server, add `fret-lsp` to Fret's `language_servers`. Omit `binary` to resolve the
executable from `PATH`. On older Zed releases that auto-start the server, use
`"language_servers": ["!fret-lsp"]` for highlighting alone.

```json
{
  "languages": { "Fret": { "language_servers": ["fret-lsp"] } },
  "lsp": {
    "fret-lsp": { "binary": { "path": "/path/to/fret-lsp", "arguments": [] } }
  }
}
```
