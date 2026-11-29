# ADR-0003: `.fret` KDL v2 Grammar & Compiler-Free In-Place Hot-Reload

- **Status**: Accepted
- **Date**: 2026-11-28
- **References**: `repo-ref/RmlUi/`, `repo-ref/bevy_cobweb_ui/`, `repo-ref/json-render/packages/core/src/`, `repo-ref/nsh/crates/nsh-core/src/element/flow.rs`

## Context

Rust UI iteration is often bottlenecked by compile/link cycles, while runtime binary patching introduces fragile ABI/static/TLS constraints and high runtime complexity. Conversely, embedding a JS VM breaks pure-Rust single-binary game engine integration.

## Decision

### 1. Declarative `.fret` Assets Based on KDL v2 (`kdl = "6"`)
- Use the `kdl` v6 (KDL 2.0.0 specification) parser directly — zero custom lexer/parser maintenance, preserving exact `SourceSpan { file_id, start, len }` on blueprint nodes and style rules for reload diagnostics, Visual Inspector provenance, and LLM self-repair.
- **Strict KDL v2 Lexical Rules** (all entries and `entry.ty()` type annotations are parsed, never truncated to `.first()`):
  - Bare `$token` and `$ns::token` are legal KDL v2 bare identifiers used for design-token references.
  - Hex colors MUST be quoted (`"#18181b"`, `"#fbbf24cc"`).
  - Bare numbers (`16`, `1.5`) denote logical `px` or unitless scalars.
  - Units and durations MUST use **quoted unit strings** (`"50%"`, `"100vw"`, `"1.5rem"`, `"180ms"`, `"safe-top+12"`) or **KDL v2 type annotations** (`(pct)50`, `(vw)100`, `(rem)1.5`, `(ms)180`, `(t)"hud.title"`). Bare `180ms` is illegal in KDL v2 and is never used.
- **Reserved Top-Level Declarations (8 keywords + optional contract declarations)**:
  - `import "<uri>" [as="<alias>"]` resolves multi-file composition through the hostless `AssetProvider`. `UiBlueprint::dependencies` tracks transitive sources for hot-reload. [ADR-0008](./0008-theming-i18n-assets-and-sandbox.md)
  - `tokens { <name> <val> ... }` — base design tokens lowered into `PathOrigin::Token`.
  - `theme "<name>" { ... }` — composable runtime theme overlay (tokens + style overrides).
  - `style "<selector>" { <prop> <val> ... }` — classes, pseudo-states (`:hover`, `:active`, `:focus`, `:focus-visible`, `:disabled`, `:drag-over`), `transition "bg" "180ms" ease-out`, `animation "<keyframes>" ...`, `cue-hover`/`cue-focus`/`cue-click`/`cue-disabled` (with optional `haptic="..."`), `pointer-events`, and custom `material "<uri>"`.
  - `state "<path>" <initial_value>` — declares `PathOrigin::Local` defaults.
  - `computed "<path>" "<expr>"` — declares static-DAG derived `PathId`.
  - `keyframes "<name>" { at 0.0 { ... } ... }` — timeline animation definitions.
  - `template "<Name>" { ... }` — reusable subtree with optional `slot "<name>"` insertion points.
  - Optional `extern "<path>" <kind> [read-only=#true]` & `action "<name>"` declarations for manifest/schema validation.
- **Structural Flow & Binding Directives Inside Templates**:
  - `if "{cond}" { ... }` — conditional subtree mounting/unmounting.
  - `for item="row" in="{items}" key="id" { ... }` — keyed list reconciled via prefix fast-path + `FxHashMap<RowKey, NodeId>` (`nsh` `flow.rs` pattern).
  - `use "<TemplateName>" prop=... { ... }` — template instantiation with slot projection.
  - Localization: `(t)"hud.title"` or `"{t('inv.items', count=player.count)}"` with optional `fallback="..."`.
  - **Dual authoring parity**: Rust code can construct and mutate the exact same `UiTree` SoA arena directly (e.g., reflection inspectors, debug views) without being forced into `.fret` files.

### 2. Compiler-Free In-Place Hot-Reload (`fret-data::patch`)
When a `.fret` file or any transitive `import` changes on disk (or an external live patch arrives):
1. Parse into a new `UiBlueprint` and validate a shadow draft. Errors roll back atomically and report the KDL `SourceSpan`.
2. Reconcile the new blueprint in-place against the existing mounted `UiTree` using stable match keys: `(parent, explicit id/key)` first, falling back to `(parent, tag, sibling_ordinal)`.
   Sibling flow nodes require distinct explicit IDs. Slot names are part of projected child identity. A positional slot resets its children's sessions on source reload.
3. **Node reuse and session migration.** A match may keep its `NodeId`. During a source reload, sessions require an explicit identity match and compatible tags and write bindings, including paths and commit policies. Resetting a positional ancestor also resets its descendants. An unkeyed node may keep its session on a runtime refresh when its source identity and bindings stay the same. A row key identifies a single root along an unambiguous loop branch. Use a loop `id` for repeated or computed loop sources and assign explicit IDs to interactive descendants and multi-root row elements.
4. Recompute affected cascades and update reverse binding edges. Flush pending values before recovering focus. `MountDelta::sessions_reset` reports the reused nodes whose controller state needs cancellation.

### 3. Tree Ownership

1. **Blueprint-owned nodes**. `.fret` owns its declared child structure, cascade styles, and bound properties. Rust changes bound values through `DataStore`.
2. **Host-owned subtree containers.** Declare `host_slot id="viewport_tools"` in a trusted mount or register a `CustomTagSpec`. Use `MountedBlueprint::host_slot` or `is_host_container` to find the insertion point. A surviving container keeps its Rust children in place while authored children reconcile. Removing a container or retagging `host_slot` reports it in `MountDelta::removed` and removes attached children with it. Detach children first if they must outlive the container. `MountedBlueprint::check_ownership` reports stray attachments.
3. **Pure Rust subtrees**. Rust controls nodes outside a `MountedBlueprint`, including their lifecycle, style, and layout.

### 4. Single Patch Path for Visual Inspector & Sandboxed Plugins / AI
Runtime property edits (Visual UI Inspector) and sandboxed external UI updates (WASM plugins, game mod scripts, AI streaming UI) apply through the exact same `PatchOp` + `BlueprintDraft` shadow validation + `patch_blueprint` reconciler ([ADR-0008](./0008-theming-i18n-assets-and-sandbox.md)) without any second codepath.

## Consequences

- Layout, theme, style, template, localization, and WGSL material tweaks apply without recompiling Rust. The 500-node B7 parse-and-patch benchmark records P50 and P95 separately. [Benchmark results](../../benches/fret-bench/RESULTS.md)
- No binary hot-patching, no AOT widget-tree codegen split, and no JS VM complexity are required.
