# Fret language server

`fret-lsp` serves `.fret` documents over standard input and output. Run `cargo install fret-lsp`
or build it from the Fret checkout with `cargo install --path kits/fret-lsp --locked`.
See the [editor setup instructions](https://github.com/fret-ui/fret/tree/main/editors) for VS Code and Zed.

The server uses UTF-16 positions and checks open buffers before reading workspace files.
For `@fret(1)`, it provides linked type hover, context-aware completion, cross-file navigation and
rename, versioned diagnostics and quick fixes, and minimal formatting edits. Unknown revisions
get a delimiter-based outline and syntax diagnostics through the lossless token tree index.

Hover on a typed action or its `emit` target to see the host action ID and the JSON envelope.
Action completions show the same wire shape. An `emit` call offers its remaining named fields or
explicit `null` for a nullable positional payload, including during edits to an unfinished call.
The compiler checks types and payload shapes. The server locates argument errors and offers
versioned fixes for unambiguous field names, positional and named syntax, and arity errors where
the edit preserves comments and the declaration permits the proposed payload.

An LSP client can send an `EngineSchemaManifest` object as
`initializationOptions.engineSchemaManifest`. The server checks the compiled module against that
manifest before exposing its linked types and reports a schema diagnostic on mismatch.

Package imports resolve through portable workspace-relative paths in the `packages` map of
schema-v1 `fret-lock.json`. The server accepts both a mapping-only file and the full lockfile
written by `fret add`. The embedded App, Studio, and Icons packages are available without
installation. Definition links into an embedded package open a temporary copy in the editor.
The server keeps these copies for the session and limits rename edits to workspace sources.
Renaming an import filename requires client support for file operations.
