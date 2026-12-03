# ADR-0003: `.fret` KDL v2 Grammar, Single-Node Cascade, Composition & In-Place Hot-Reload

- **Status**: Accepted
- **Date**: 2026-11-28
- **References**: `repo-ref/RmlUi/`, `repo-ref/bevy_cobweb_ui/`, `repo-ref/json-render/packages/core/src/`, `repo-ref/nsh/crates/nsh-core/src/element/flow.rs`, `https://www.w3.org/TR/css-cascade-5/`

## Context

Rust UI iteration is often bottlenecked by compile/link cycles, while binary patching introduces fragile ABI constraints and embedding a JS VM breaks pure-Rust single-binary game engine integration. Declarative `.fret` assets need a predictable styling cascade, zero-wrapper template composition, and compiler-free hot-reload without dragging browser-DOM selector traversal into the engine.

## Decision

### 1. Declarative `.fret` Assets Based on KDL v2
- The bounded in-tree KDL v2 lexer borrows unescaped lexemes, preserves byte spans, accumulates independent diagnostics, and rejects child blocks deeper than 128 levels without external parser bloat.
- **Lexical discipline**: Bare `$token` / `$ns::token` are design-token references; hex colors are quoted; bare numbers denote logical `px` or unitless scalars; units and durations use quoted strings or KDL v2 type annotations. Concrete grammar details live in [`.fret` language reference](../fret-language-spec.md).
- **Top-level declarations**: `import`, `tokens`, `theme`, `layer`, `[export] style`, `state`, `computed`, `keyframes`, `keymap`, `[export] template`, and optional `extern` / `action` contracts.
- **Structural flow & dual authoring parity**: Templates support `if`, keyed `for`, `use` with default/named/scoped slots, and localization expressions. Rust code can construct and mutate the exact same `UiTree` SoA arena directly without being forced into `.fret` files.

### 2. Single-Node Layered Style Cascade & Anti-Combinator Firewall
- **Single-node matching only**: Style rules evaluate predicates strictly on one node (`#id`, `.class`, `[attr]`, `:pseudo`, single-node `:not(...)`, tag, `::part`). Ancestor, descendant, child, and sibling combinators (` `, `>`, `+`, `~`, cross-node `::part()` chains) and synthetic `::before`/`::after` pseudo-elements are forbidden. Matching never traverses other nodes; cost depends only on a node's indexed candidate rules and predicates, independent of total tree size.
- **Authoritative style precedence**:
  1. Style declarations default to **file-private lexical scope** (`export style` opts into cross-file visibility).
  2. Declared `@layer` groups establish coarse precedence in declaration order (with deterministic ordering across imports and hot-reload); unlayered styles outrank layered styles.
  3. Within a layer, rules sort by specificity `(ids, classes + attrs + pseudos, tag | part)`, followed by caller-supplied rule tie-breaking and source order. `:not(...)` takes a comma-separated list of single-node compound selectors, excludes a node if any argument matches, and contributes the greatest argument specificity.
  4. Inline/bound properties outrank ordinary stylesheet rules without letting visual style overrides alter a property's single write target ([ADR-0012](./0012-foundation-contracts-overlays-and-local-actions.md)); active paint transitions interpolate above resolved static style values.
- **Explicit tokens over inheritance**: Nodes resolve explicit tokens/props rather than CSS ancestor `color`/`font-*` inheritance. Runtime sparse state attributes (`data-*`) are updated by owning controllers and invalidate only the affected node.

### 3. Zero-Wrapper Template Composition & Lexical Context
- Wrapper templates accumulate `class` lists cleanly with deduplication.
- `slot ... merge-props` merges outer trigger/part attributes, roles, deduplicated classes, and ordered action handlers directly onto a single projected child element (empty slots use fallback content; multiple projected roots produce a static diagnostic; single-winner `bind:` ownership is preserved).
- `provide` / `consume` links compound template parts by lexical declaration scope at compile time (slots retain caller scope; missing providers diagnose cleanly; runtime reads resolve directly through bound `PathId`s with zero ancestor walks).

### 4. Compiler-Free In-Place Hot-Reload (`fret-data::patch`)
When a `.fret` file or any transitive `import` changes (or an external live patch arrives):
1. Parse into a `UiBlueprint`, validate a shadow draft if needed, and lower to an immutable `Arc<CompiledModule>`. Different windows can mount the same module with separate instance namespaces. Errors roll back atomically and report KDL `SourceSpan`s.
2. Reconcile in-place against the existing mounted `UiTree` using stable match keys: `(parent, explicit id/key)` first, falling back to `(parent, tag, sibling_ordinal)`. Sibling flow nodes require distinct explicit IDs; slot names participate in projected child identity.
3. **Node reuse and session migration.** Compatible explicit-ID matches keep their `NodeId` and live sessions when tags, write targets, and commit policies match. A stylesheet-only replacement skips template re-expansion when the mount has nodes, both modules are trusted and free of style links, the replacement carries no explicit state writes, and the mount has no pending structural changes. `MountDelta::sessions_reset` identifies reused nodes whose controller sessions must reset.
4. Recompute affected cascades and reverse binding edges, flushing pending values before recovering focus.

<a name="3-tree-ownership"></a>

### 5. Tree Ownership & Single Patch Path
- **Blueprint-owned nodes**: `.fret` owns declared child structure, cascade styles, and bound properties; Rust updates bound values through `DataStore`.
- **Host-owned subtree containers**: `host_slot` or registered `CustomTagSpec` containers retain Rust children in place across reconciles; removing or retagging the container reports removal in `MountDelta::removed`.
- **Pure Rust subtrees**: Rust controls nodes outside a `MountedBlueprint`.
- **Single patch path**: Visual inspector edits and sandboxed plugin/AI updates flow through the same `PatchOp` + `BlueprintDraft` shadow validator + `patch_blueprint` reconciler ([ADR-0008](./0008-theming-i18n-assets-and-sandbox.md)).

## Consequences

- Layout, theme, style, template, localization, and WGSL material edits apply in place without recompiling Rust.
- Single-node cascade rules give predictable layering and zero-wrapper composition while guaranteeing zero ancestor-walk selector costs.
