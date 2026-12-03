# fret-tooling

Hostless authoring tools for `.fret` documents. Callers supply source buffers and a
`fret_data::asset::AssetProvider`. The crate keeps diagnostics, formatting, live schema,
and source edits shared between command-line tools and editor integrations.

`Source` identifies a buffer by logical URI and SHA-256 content version. Diagnostic
spans and edits use UTF-8 byte offsets. Use `Source::position` and `Source::byte_offset`
at a UTF-16 editor boundary. `Source::apply` checks the version and every edit before
returning a new buffer.

Use `standard_tags`, `check_blueprint`, and `check_error` to share compiler and skin
diagnostics with the CLI. `ProjectSchema` and `symbol_docs` expose the same descriptors
and compiled entry contracts. `format_source` checks that the resulting KDL projects
to the same declarations.

Use `semantic::SemanticIndex` to index authored declarations and imports from `Source` buffers.
It provides completion, hover, definitions, references, and rename plans in UTF-8 byte spans.
The editor adapter owns buffer versions, workspace file discovery, and file operations.

`patch::plan_patch_at_version` pins the loaded entry and imports, resolves typed
`PatchOp` targets against that baseline, and returns the reparsed draft and changed
source buffers. The caller chooses the writable URIs, validates the draft with its
custom tags and mount policy, and owns filesystem publication. `SourceOverlay`
can serve those candidate buffers to the caller's compiler and preview.
