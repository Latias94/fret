# fret-tooling

Hostless authoring tools for `@fret(1)` documents. Callers provide source buffers and
assets. `Source` identifies a buffer by logical URI and SHA-256 content version.
Spans and edits use UTF-8 byte offsets. Use `Source::position` and `Source::byte_offset`
for UTF-16 editor coordinates. `Source::apply` checks the revision and edit boundaries.

Use `format::format_source` and `format::format_edits` to format valid modules while
preserving comments, literal bytes, and balanced opaque directives. Use
`semantic::DocumentIndex` for recovering syntax, symbols, references and rename plans.
`diagnostics::projection_diagnostics` checks syntax and descriptor usage. The CLI and
editor can both use `check_blueprint` and `check_error` for compiler diagnostics.
`docs::symbol_docs` and `docs::minimal_skin` consume tag descriptors. `ProjectSchema`
exposes project-wide declarations and manifests.

`project::read_manifest` delegates package validation to `fret-compiler`.
`[controls].catalog` names a package-relative descriptor catalog used to check
custom properties, outputs, events, and control parts. `ProjectCatalog` retains
the full authoring descriptors for tooling and supplies the selected catalog to
the compiler through the package input snapshot. An explicit catalog overrides the
manifest selection in that snapshot. Embedded packages also resolve dependency
paths and App entries through the virtual filesystem.

Diagnostics can include `related_spans` with `uri`, a byte `span`, and a `message`
for each supporting location. An edit may include `applicability` with one of
`machine_applicable`, `maybe_incorrect`, `has_placeholders`, or `unspecified`.
Empty related spans and absent applicability are omitted from JSON. Lint hints
without edits are advice, not automatic fixes.

| Code | Static check |
| --- | --- |
| `W112` | A later rule in the same cascade tier masks interactive paint. |
| `W113` | A recognizable icon-only button or interactive part has no accessible name. |
| `W114` | A resize handle lacks a directional cursor. |
| `W115` | A multiline editor has an unreachable `submit` action or Enter commit. `primary-enter-submit` dispatches `submit` on Primary+Enter and enables Enter commits. |
| `W116` | A string declaration narrows a `RowKey` port or a legacy keyed control with evidence of numeric keys. |
| `W117` | A retained item or overlay has a timed motion pose without its opposite baseline. |
| `W118` | Alert or validation error text uses ellipsis or a single-line restriction. |
| `W119` | A custom slider or spinbutton lacks numeric range semantics. Use a base range control to supply the range. |

`patch::plan_patch` checks physical addresses against a pinned `PatchSnapshot`, then
returns edited buffers. `plan_patch_checked` validates the candidate with the shared
compiler. The caller owns publication and supplies any project-wide validation and
approval policy. Use `SourceOverlay` to serve draft buffers to an asset provider.

To insert or move a rich-text inline entry, address the record as
`rich-text-inline-list` and use `rich-text-inline` for the entry. An ordinary
`args` field can be addressed as `record-field` in a neighbor expectation or as
an insertion anchor. Supply an insertion fragment without the separating comma.

`patch::preview_patch_impact` consumes a disposable baseline mount seeded with the
preview model and policy. The mount must have the snapshot's ordered source URIs,
bytes, and import projections. The preview runs the regular reload path and reports
survivor and resource decisions, changes to cascade provenance, tiers and winners,
bindgen ABI changes, and changes to the restricted mount's GPU reservation. Pass the
same ABI projection function and engine manifest used for code generation. The
report implements `serde::Serialize`. Node and instance IDs are local to the
preview mount.
