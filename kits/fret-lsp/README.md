# Fret language server

`fret-lsp` serves `.fret` documents over standard input and output. Run `cargo install fret-lsp`
or build it from the Fret checkout with `cargo install --path kits/fret-lsp --locked`.
See the [editor setup instructions](https://github.com/Latias94/fret/tree/main/editors) for VS Code and Zed.

The server indexes Native `.fret` (`@fret(1)`), uses UTF-16 positions, and checks open
buffers before reading workspace files.
It supports incremental updates, diagnostics for unsaved imports, versioned quick fixes, schema
completion and hover, cross-file navigation and rename, and minimal formatting edits.

Package imports resolve through portable workspace-relative paths in the `packages` map of
schema-v1 `fret-lock.json`. The server accepts both a mapping-only file and the full lockfile
written by `fret add`. The embedded App, Studio, and Icons packages are available without
installation. Definition links into an embedded package open a temporary copy in the editor.
The server keeps these copies for the session and limits rename edits to workspace sources.
Renaming an import filename requires client support for file operations.
