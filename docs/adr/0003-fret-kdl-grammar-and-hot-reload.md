# ADR-0003: `.fret` KDL v2 Grammar & 0ms In-Place Hot-Reload

- **Status**: Accepted
- **Date**: 2026-11-28
- **References**: `repo-ref/json-render/packages/core/src/`, `repo-ref/nsh/crates/nsh-core/src/element/flow.rs`

## Context

Rust UI iteration is often bottlenecked by compile/link cycles, while runtime binary patching introduces fragile ABI/static/TLS constraints and high runtime complexity. Conversely, embedding a JS VM breaks pure-Rust single-binary game engine integration.

## Decision

### 1. Declarative `.fret` Assets Based on KDL v2 (`kdl` crate)
- Use the `kdl` (v6 / KDL v2) parser directly — zero custom lexer/parser maintenance, with exact source spans for reload diagnostics.
- Top-level declarations:
  - `style "<selector>" { <prop> <val> ... }` (class `.foo`, pseudo-state `.foo:hover` / `:active` / `:focus` / `:disabled`, transitions `transition "width" 180ms ease-out`, custom material `material "id"`).
  - `state "<path>" <initial_value>` (declares `PathOrigin::Local` defaults).
  - `computed "<path>" "<expr>"` (declares static-DAG derived `PathId`).
  - `template "<Name>" { ... }` (reusable subtree with optional `slot "<name>"` insertion points).
- Structural flow directives inside templates:
  - `if "{cond}" { ... }` — conditional subtree mounting/unmounting.
  - `for item="row" in="{items}" key="id" { ... }` — keyed list reconciled via prefix fast-path + `FxHashMap<RowKey, NodeId>` (`nsh` `flow.rs` pattern).
  - `use "<TemplateName>" prop=... { ... }` — template instantiation with slot projection.
- **Dual authoring parity**: Rust code can construct and mutate the exact same `UiTree` SoA arena directly (e.g., reflection inspectors, debug views) without being forced into `.fret` files.

### 2. 0ms Stateful In-Place Hot-Reload (`fret-data::patch`)
When a `.fret` file changes on disk (or an external live patch arrives):
1. Parse into a new `UiBlueprint` (on syntax error, keep the current live tree intact and report exact KDL span error).
2. Reconcile the new blueprint in-place against the existing mounted `UiTree` using stable match keys: `(parent, explicit id/key)` first, falling back to `(parent, tag, sibling_ordinal)`.
3. **Preserve `NodeId` on match**: Surviving nodes keep their `NodeId` and all SoA transient state (focus, scroll offset, text draft/caret, fold state, active transitions). `DataStore` (`Host` + `Local`) is untouched.
4. Recompute affected `StyleRule`s and re-register changed `BindingTarget`s in `O(changed_bindings)` via the reverse index, then execute one `DataStore::flush`.

### 3. Single Patch Path for Visual Inspector & Plugins / AI
Runtime property edits (visual UI inspector) and sandboxed external UI updates (WASM plugins, game mod scripts, AI streaming UI) apply through the exact same `UiBlueprint` / `PatchOp` API without any second codepath.

## Consequences

- Layout, style, template, and WGSL material tweaks reflect in **< 16ms** without recompiling Rust.
- No binary hot-patching or JS VM complexity is required.
