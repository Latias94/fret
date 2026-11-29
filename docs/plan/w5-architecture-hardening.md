# Plan `W5`: Deep Architecture Hardening — Hot-Reload Identity, Tree Ownership, Multi-Tree `DataStore`, Shared `GlyphAtlas` Namespaces & External Widget Protocol

- **Status**: `[DONE]`
- **Owning ADRs**: [ADR-0002](../adr/0002-three-tier-state-and-reactive-bindings.md), [ADR-0003](../adr/0003-fret-kdl-grammar-and-hot-reload.md), [ADR-0004](../adr/0004-drawlist-and-lean-wgpu-pipeline.md), [ADR-0005](../adr/0005-incremental-layout-text-ime-and-a11y.md), [ADR-0007](../adr/0007-unified-input-focus-keymaps-and-dnd.md), [ADR-0009](../adr/0009-extension-boundaries-testing-macros-and-ecosystem.md)
- **Target Files**:
  - `crates/fret-render/src/draw_list.rs`
  - `crates/fret-core/src/{tree.rs,text.rs,input.rs,semantics.rs,paint.rs}`
  - `crates/fret-data/src/{store.rs,patch.rs,blueprint.rs}`
  - `crates/fret-wgpu/src/{atlas.rs,renderer.rs}`, `crates/fret-wgpu/examples/embedded_3d_sandbox.rs`
  - `crates/fret-host/src/{a11y.rs,session.rs}`
  - `kits/` (external `DragNumber` + minimal `CurveEditor` litmus test strictly outside `fret-core` and `fret-widgets`)
  - `docs/{contracts.md,adr/0002-three-tier-state-and-reactive-bindings.md,adr/0003-fret-kdl-grammar-and-hot-reload.md,adr/0004-drawlist-and-lean-wgpu-pipeline.md,adr/0009-extension-boundaries-testing-macros-and-ecosystem.md,development-plan.md}`

> [!IMPORTANT]
> **Budget & Simplicity Discipline**:
> Keep all 6 core crates strictly inside `tools/check_boundaries.py` budgets (`fret-core <= 6,000`, `fret-data <= 5,000`, `fret-host <= 3,500`, `WGSL <= 5`, `unsafe_code = "forbid"`, zero direct `syn`/`quote`/`proc-macro2` in core). Compress redundant boilerplate where needed so `fret-core` stays comfortably below `5,850` and `fret-data` below `4,750`.

---

## Part 1: Separate Hot-Reload Node Reuse from Interactive Session Migration (`fret-data::patch` + `fret-core`)

### Problem
In `crates/fret-data/src/patch.rs:1203-1259`, nodes without an explicit `id` or `for` `key` fall back to `(parent, tag, sibling_ordinal)`. Inserting a new un-ID'd `text_input` ("opacity") before "width" reuses `width`'s `NodeId` **and silently migrates** in-progress CJK IME preedit, uncommitted text drafts, focus, scroll offsets, and active pointer capture / drag sessions to the wrong field!

### Canonical Contract & Implementation
Split **Memory Slot Reuse** from **Interactive Session Migration**:
1. Define `SessionCompatibility` during `MountedBlueprint::reconcile`:
   - A matched node may **inherit stateful interactive sessions** (`focus`, `TextEditState` draft & IME preedit, `ScrollState`, active `PointerCapture`, active `DragSession`) **ONLY IF ALL 3 HOLD**:
     1. **Explicit stable identity**: `node.identity.ordinal.is_none()` (authored `id="..."` or `for` `key="..."`, NEVER positional sibling-ordinal fallback);
     2. **Compatible widget kind/tag**: `old.tag == node.tag`;
     3. **Compatible write-binding target**: `old.writes == item.writes` (same bound `PathId` and `CommitPolicy`, or both unbound).
2. When a node matches via **ordinal fallback** (`ordinal.is_some()`), or when `old.tag != node.tag` or `old.writes != item.writes`:
   - `reconcile` may still reuse the `NodeId` slot for stateless layout/paint efficiency, **but MUST cleanly reset interactive sessions on that node** via a dedicated `UiTree::reset_interactive_state(id)` helper:
     - Cancel active `TextEditState` (dropping uncommitted draft and IME preedit without committing to the new target path!);
     - Blur focus if `tree.focused() == Some(id)` (triggering deterministic `FocusRecovery`);
     - Release/cancel any `PointerCapture` or `DragSession` targeting `id`;
     - Reset `ScrollState` to `[0.0, 0.0]`.
3. **Regression tests (`crates/fret-data/tests/patch.rs`)**:
   - Inserting an un-ID'd `text_input` ("opacity") ahead of an active IME-composing un-ID'd `text_input` ("width") MUST cancel IME/draft and blur focus instead of migrating `"width"`'s draft into `"opacity"`;
   - Inserting a sibling ahead of a **keyed/ID'd** `text_input` (`id="width" bind:value="{width}"`) MUST preserve focus, draft, IME preedit, and scroll offset;
   - Changing `bind:value="{width}"` to `bind:value="{opacity}"` on the same `id="field"` MUST cancel the active editing session rather than committing `"width"`'s draft into `"opacity"`.

---

## Part 2: Explicit `.fret` vs Rust Subtree & Property Ownership Contract (`fret-data::patch` + `ADR-0003`)

### Problem
`MountedBlueprint::reconcile` (`crates/fret-data/src/patch.rs:1185-1189`) currently partitions `tree.children(parent)` into `(self.nodes, external)` on *any* container and silently moves external children to the tail while silently overwriting Rust-mutated properties on bound nodes — without an explicit host-slot boundary.

### Canonical Contract & Implementation
Codify and enforce the **3-Zone Tree Ownership Law**:
1. **Zone 1 — Blueprint-Owned Nodes**: A mounted `.fret` template exclusively owns its declared child structure, cascade styles, and bound properties. Rust updates bound state through `DataStore` (not by racing `tree.set_style` on template-bound properties).
2. **Zone 2 — Explicit Host-Owned Subtree Containers**: Rust dynamic subtrees (`fret-table`, `fret-grid`, `UiReflect` Inspector, custom `CurveEditor`s) attach strictly inside:
   - Custom tags registered via `CustomTagSpec`; OR
   - Explicit built-in `<host_slot id="..." />` (or `slot` host container) nodes declared in `.fret` (with `MountedBlueprint::host_slot(id) -> Option<NodeId>` / `is_host_container(node)`).
   - Inside a host-owned container, `reconcile` guarantees external Rust children are preserved deterministically across reloads without ever reordering or deleting them.
   - If Rust appends stray external children into a non-slot blueprint container, keep reload safe (never corrupt tree links) while exposing a deterministic diagnostic / `MountOwnership` check (and document clearly in `ADR-0003` and `docs/fret-language-spec.md` that only `host_slot` / `CustomTagSpec` containers carry preservation guarantees across reloads).
3. **Zone 3 — Pure-Rust Subtrees**: Nodes outside any `MountedBlueprint` are 100% Rust-owned.
4. **Tests (`crates/fret-data/tests/patch.rs`)**: Verify `<host_slot id="viewport_tools" />` and `CustomTagSpec` containers preserve dynamically mounted Rust subtrees across blueprint reloads, structural `if`/`for` toggles, and sibling reorderings, while removing the `host_slot` cleanly reports removal via `MountDelta`.

---

## Part 3: Multi-`UiTree` Shared `DataStore` (`TreeId`-Partitioned Subscriptions, `fret-core` + `fret-data`)

### Problem
`DataStore` (`crates/fret-data/src/store.rs:55-65, 521-563`) keys `NodeSubscriptions` and `Binding { node: NodeId, .. }` by raw `NodeId` and drains one global `subs.work` vector in `store.flush(tree)`. Because separate `UiTree`s (e.g., 2D HUD + 3D `WorldSpace3D` diegetic panel, or two `dockspace` editor windows) allocate identical `SlotMap` `NodeId` values (`1v1`, `2v1`, ...), sharing one `DataStore` across two `UiTree`s causes **silent cross-tree node corruption** and **flush starvation**!

### Canonical Contract & Implementation
1. Stamp every `UiTree` with a unique, process-monotonic `pub struct TreeId(u64)` (allocated via `AtomicU64`, exposed via `UiTree::id(&self) -> TreeId`).
2. Partition `DataStore` subscriptions cleanly by `TreeId`:
   - `DataStore` maintains `trees: FxHashMap<TreeId, TreeSubscriptions>` (each holding its own `nodes: SecondaryMap<NodeId, NodeSubscriptions>`, `bindings: SlotMap<BindingId, Binding>`, `work: Vec<BindingId>`, and `selected_before` — while `StoreState` values, `PathInterner`, `ActionInterner`, `computed` DAG, and `Localizer` remain **100% shared once** across all trees!).
   - Updating `store.set(path, value)` enqueues matching bindings into **every** subscribed `TreeId`'s `work` queue (still `O(1)` bucket lookup per subscribed tree!).
   - `store.flush(&mut tree_a)` evaluates shared derived `computed` paths once and flushes **only `tree_a.id()`'s** binding work queue, leaving `tree_b.id()`'s pending bindings intact for `store.flush(&mut tree_b)`.
   - `MountedBlueprint::flush(&mut self, tree, store)` and `remove_tree(&mut self, tree_id)` cleanly scope to `tree.id()`.
3. **Tests (`crates/fret-data/tests/store.rs` & `tests/patch.rs`)**:
   - Mount two blueprints into **two separate `UiTree`s** (`hud_tree` and `world_tree`) sharing **one `DataStore`** (guaranteeing overlapping `NodeId`s!), mutate a shared `PathKey` (`player.hp`), call `store.flush(&mut hud_tree)` then `store.flush(&mut world_tree)`, and assert BOTH trees receive exact updates with zero cross-tree corruption and zero starvation; also test selector O(1) fanout across two trees and `store.remove_tree(world_tree.id())`.

---

## Part 4: Multi-Surface GPU `GlyphAtlas` `(font_namespace, font_db_rev)` Isolation (`fret-render` + `fret-core` + `fret-wgpu`)

### Problem
`WgpuUiRenderer` shares one `GlyphAtlas` keyed by `GlyphKey { font_id, glyph_id, size_px_q4 }`. Separate `TextLayoutCache`s each assign local `font_id = 0, 1, ...`, causing silent GPU atlas collisions across surfaces (`embedded_3d_sandbox.rs:117` had to hack `2 * glyph.key.font_id + self.font_namespace`, which external callers cannot even do after `DrawList::glyphs` was privatized!), AND hot-reloading a font into `TextLayoutCache` requires every host to manually flush font IDs.

### Canonical Contract & Implementation
1. Assign every `TextLayoutCache` a unique monotonic `font_namespace: u64` (`AtomicU64`) alongside its existing `font_db_rev: u64`.
2. Store `font_namespace: u64` and `font_db_rev: u64` on `DrawList` (stamped automatically by `extract_draw_list` / `extract_draw_list_unobserved` from `text_cache`, included in `DrawList::cache_key()`).
3. In `fret-wgpu`:
   - Key `GlyphAtlas` entries by `(font_namespace: u64, font_db_rev: u64, GlyphKey)` (with LRU eviction naturally reclaiming old `font_db_rev` pages on font reload!).
   - Remove the manual `2 * glyph.key.font_id + self.font_namespace` hack from `crates/fret-wgpu/examples/embedded_3d_sandbox.rs` and simplify `fret-host/src/session.rs` font-revision invalidation!
4. **Tests (`crates/fret-wgpu/tests/pixel_tests.rs`)**:
   - Prepare and render two surfaces backed by **two separate `TextLayoutCache`s** loaded with **two distinct fonts** (both assigning local `font_id == 0`!) into one shared `WgpuUiRenderer` and verify zero glyph cross-contamination;
   - Register a replacement font (`font_db_rev` bumps) and verify the updated glyph renders without manually calling `clear_glyph_atlas()`.

---

## Part 5: First-Class External Widget Input, Capture, Cancel & A11y Protocol + Litmus Test (`fret-core` + `fret-host` + `kits/`)

### Problem
External widgets (`CustomTagSpec` + `MountDelta`) can observe mount/prop/remove changes, and `fret-core` already exposes `capture_pointer`, `set_semantics`, `input_activation`, `input_navigation`, and `take_pointer_lock_request`. However:
1. Screen-reader semantic actions (`Increment`, `Decrement`, `SetValue`, `Click`) on non-`WriteBinding` external widgets currently only route to `fret-widgets::Widgets` inside `fret-host/src/a11y.rs` & `session.rs` — external kits have no first-class semantic action hook;
2. Composing multiple independent widget controllers (`fret-widgets` + `fret-table` + custom `CurveEditor`) on one `UiTree` lacks a clean, canonical, zero-closure-on-tree dispatch contract (`ExternalWidget` / `SemanticAction` routing).

### Canonical Contract & Implementation
1. **Core Host-Neutral Semantic Action & Widget Routing Seam (`fret-core` + `fret-host`)**:
   - Define a compact `pub struct SemanticActionRequest { pub target: NodeId, pub action: SemanticsActions, pub numeric: Option<f64> }` (in `fret-core::semantics`) and a clean `HostApp::handle_semantic_action` / `InputEvent` hook in `fret-host` (keeping `UiTree` and `DrawList` 100% pure data with zero closures on the tree!).
   - Ensure `fret-core::input` exposes everything an external widget needs cleanly on the same `PointerDown` turn (acquiring `PointerCapture { pointer_lock, cancel_on_escape }`, receiving out-of-bounds `PointerMove`, observing `Escape`/`PointerCancel`/`WindowFocus(false)` cancel, emitting `UiAction::SetPath` with `EditPhase::{Begin, Live, Commit, Cancel}`, emitting `UiCue`, and publishing `SemanticsNode` + `SemanticsNumeric`) without ANY widget-specific branch in `fret-core`.
2. **The Definitive Architecture Litmus Test (Strictly Outside `fret-core` AND `fret-widgets`)**:
   - Add an external integration test/module in `kits/fret-test/tests/external_widget.rs` (depending ONLY on `fret-core`, `fret-data`, `fret-render`, `fret-test` — **ZERO dependency on `fret-widgets` and ZERO special branches added to `fret-core`**) that implements TWO non-trivial custom widgets from scratch:
     1. **Standalone External `DragNumber`**: press-to-capture + `pointer_lock` + out-of-bounds drag scrubbing + `EditPhase::{Begin, Live, Commit}` Undo coalescing + `Escape` cancel (`EditPhase::Cancel` restoring original value) + double-click/Enter inline text-edit fallback + AccessKit `Increment`/`Decrement`/`SetValue` numeric routing + `.fret` hot-reload preservation via `CustomTagSpec` + `MountDelta`!
     2. **Minimal Multi-Point `CurveEditor` Widget**: custom WGSL `MaterialId` curve rendering + hit-testing individual control points inside the widget rect + same-event `PointerCapture` on control-point press + dragging outside bounds + `Escape` cancel reverting the control point + keyboard arrow nudging + accessible value reporting!
   - Also verify composing the external `DragNumber` + `fret-table` + `fret-widgets` simultaneously in the same `UiTree` with zero capture/focus/input conflicts!

---

## Part 6: Tighten Core Contract & ADR Wording

Update `docs/contracts.md`, `docs/adr/0002`, `docs/adr/0003`, `docs/adr/0004`, and `docs/adr/0009`:
- Rename `"Frozen Core Contracts"` -> **`"Core Contracts (0.x — Pre-1.0)"`** (honest maturity signal before `1.0`);
- Replace `"0ms hot-reload"` with **"Compiler-free in-place hot-reload (atomic rollback on error; stateful session migration strictly on compatible keyed nodes)"** and report measured P50/P95 latencies separately;
- Specify stage-scoped complexity (`O(1)` selector-bucket lookup -> `O(k)` bucket fanout -> incremental `taffy`/clip-culled extract/GPU upload);
- Document the 3-Zone Tree Ownership Law (`host_slot` / `CustomTagSpec`), `TreeId`-partitioned `DataStore`, `(font_namespace, font_db_rev)` shared `GlyphAtlas` isolation, and the external `DragNumber` / `CurveEditor` verification bar.

---

## Verification Gates

1. `cargo fmt --all -- --check && cargo fmt --manifest-path kits/Cargo.toml --all -- --check`
2. `cargo test --workspace && cargo test -p fret-wgpu --features vello && cargo test -p fret-host --features vello && cargo test -p fret-core --features complex-scripts`
3. `cargo clippy --workspace --all-targets -- -D warnings && cargo clippy -p fret-wgpu --all-targets --features vello -- -D warnings && cargo clippy -p fret-host --all-targets --features vello -- -D warnings`
4. `python3 tools/check_boundaries.py` (`fret-core <= 6,000` [target `<= 5,850`], `fret-data <= 5,000` [target `<= 4,750`], `fret-host <= 3,500`, `WGSL <= 5`)
5. `cargo check --target wasm32-unknown-unknown -p fret-render -p fret-core -p fret-data -p fret-wgpu -p fret-widgets && cargo check --target wasm32-unknown-unknown -p fret-wgpu --features vello && cargo check --target wasm32-unknown-unknown -p fret-wgpu --example embedded_3d_sandbox`
6. `RUSTDOCFLAGS="-D warnings" cargo doc --workspace --no-deps`
7. `cargo test --manifest-path kits/Cargo.toml --workspace && cargo test --manifest-path kits/Cargo.toml --no-default-features -p fret-test && cargo clippy --manifest-path kits/Cargo.toml --workspace --all-targets -- -D warnings`
8. `cargo publish --workspace --dry-run`
9. Mark `W5` `[DONE]` in `docs/development-plan.md`.

### Hot-reload measurement

The release-mode 500-node regression on Apple M4 measured **7.31 ms P50** and **13.69 ms P95** over
20 samples. Each sample includes KDL parsing and in-place patching, with layout and GPU submission
outside the timed region. Run it with `cargo test --release -p fret-data --test patch
hot_reload_of_500_nodes_keeps_focus_and_state -- --exact --nocapture`.

### Verification record

All nine gates passed on Apple M4 with Rust 1.100.0. Production counts were 5,842 LOC in
`fret-core`, 4,731 in `fret-data`, and 3,151 in `fret-host`, with four built-in WGSL files
and ten ADRs. The no-default-features kit tests ran without `fret-widgets`. The registry
GPU goldens and headless embedded sandbox passed in additional runs. A fresh package target
verified all six archives along with their MIT and Apache licenses and README files.
