# Plan `W6-Fix`: `W6` Review Closure, `fret-a11y` Crate Extraction & Internal Module Decomposition

- **Status**: `[DONE]`
- **Base Commit**: `9b2bb2a` (`W6`)
- **Owning ADRs**: [ADR-0001](../adr/0001-hostless-topology-and-budgets.md), [ADR-0002](../adr/0002-three-tier-state-and-reactive-bindings.md), [ADR-0003](../adr/0003-fret-kdl-grammar-and-hot-reload.md), [ADR-0004](../adr/0004-drawlist-and-lean-wgpu-pipeline.md), [ADR-0005](../adr/0005-incremental-layout-text-ime-and-a11y.md), [ADR-0007](../adr/0007-unified-input-focus-keymaps-and-dnd.md)

> [!IMPORTANT]
> **Why `W6-Fix` Comes Before `W7`–`W10`**:
> 1. Closes all **4 `[P0]`** and **17 `[P1]`** defects uncovered by the adversarial review of `W6` (`beddbf1..9b2bb2a`) before building production UX layers on top.
> 2. Extracts **`fret-a11y`** as the 7th core crate (pure hostless AccessKit projection & action routing depending ONLY on `fret-core`, `fret-render`, and `accesskit` — ZERO `winit`/`wgpu`/`notify`/`dock`) so embedded game engines with their own window loop (e.g. Nara) can adopt full screen-reader accessibility directly without pulling in `fret-host`.
> 3. Splits the 6 oversized `>1,000`-line single files into clean internal submodule directories so `W7`–`W10` can land cleanly without multi-thousand-line file churn.
> 4. Land **one clean, independently tested commit per Part (`Part 1 -> Part 4`)** directly on `main`. Per-crate LOC limits are advisory; all hard boundaries (`tools/check_boundaries.py`, `unsafe_code = "forbid"`, zero proc-macro deps in core, `WGSL <= 5`) remain strictly enforced.

---

## Part 1: Close All 4 `[P0]` Blocking Bugs from `W6` Review

1. **`[P0]` AccessKit `A11yChange::Transform` fast-path dropping same-frame child-list & `labelled_by` updates (`crates/fret-host/src/a11y.rs`)**:
   - **Bug**: When parent `P` has `A11yChange::Transform` (scroll/transform) and in the same frame a child `C` toggles `Display::None <-> Display::Flex`, opens as a `Layer`, or a `labelled_by` node `L` becomes `SECRET`/`HIDDEN`/removed, `P` either takes the transform fast-path and skips child/label updates or is skipped by `seen.insert(P)`, producing orphaned nodes or duplicate parents (AccessKit panic).
   - **Fix**: Track full-rebuild enqueues separately from transform-only entries (`full: HashSet<NodeId>`) so any child/layer/label change upgrades `P` out of the transform fast-path and executes a full projection even if `P` was already visited as transform-only.
   - **Tests**: Same-frame scroll + child `Display::None <-> Flex`, same-frame scroll + `open_layer(child)`, same-frame scroll + `labelled_by` becoming `SECRET`/removed — verify valid AccessKit tree with zero duplicate parents, zero orphans, and accurate labels.

2. **`[P0]` Stale `self.input.root` permanently breaking focus, editing, capture, and multi-root AccessKit routing (`crates/fret-core/src/{behaviors.rs,input.rs,tree.rs,text.rs}`, `crates/fret-host/src/a11y.rs`)**:
   - **Bug**: `self.input.root` is recorded in `dispatch_input_with_drop` and never cleared when that root is removed (`remove_subtree`/`remove_input_node`). After removing a root, every call to `set_focus`, `open_layer`, `close_layer_at`, `restore_focus`, `set_text_editing`, `capture_pointer`, `preedit_text`, and `commit_text` validates against the dead root and silently fails. On multi-root trees (`root1`, `root2`), `Accessibility::route_action` validates `Action::Focus` on `root2` then `set_focus` checks `root1` and silently rejects it.
   - **Fix**: Clear `self.input.root` when the recorded root is removed (or invalidated), resolve `interaction_root(id)` from `id`'s actual live tree root when `self.input.root` is absent/dead/different root, and pass the explicit `root` through `Accessibility::route_action` / `edit_semantic_text` -> `focus_text` so multi-root surfaces never cross-reject.
   - **Tests**: Removing a previously dispatched root and focusing/editing/capturing on a newly spawned root; two live roots (`root1`, `root2`) routing AccessKit `Action::Focus` & `SetValue` onto `root2` right after pointer input on `root1`.

3. **`[P0]` Sandbox `max_string_bytes` bypass via overridden `bind:value` (`crates/fret-data/src/{patch.rs,store.rs}`)**:
   - **Bug**: In a sandboxed blueprint like `text_input bind:value="draft" value="static"`, `refresh_node` drops the read binding via `ordinary.retain`, leaving `bindings` empty; `replace_owned_bindings` calls `unsubscribe_node` and drops `max_string_bytes`, while `tree.set_write_bindings` remains active — so `DataStore::route_action` sees `limit = None` and accepts unbounded strings!
   - **Fix**: Store per-node `max_string_bytes` independently of read bindings (or retain the node entry in `TreeSubscriptions` whenever `max_string_bytes.is_some()` or write bindings exist, AND enforce the mount/sandbox `max_string_bytes` even if a node was removed after queuing `SetPath`).
   - **Tests**: Sandboxed `text_input bind:value="draft" value="static"` committing a string exceeding `max_string_bytes` is rejected/clamped for both local `state` and `writable_host_paths`, including if the node is removed before `drain_actions`.

4. **`[P0]` Unmounted `MountedBlueprint` self-dirtying `structural_dirty` and resurrecting on `flush()` / `set_themes()` / `patch_blueprint()` (`crates/fret-data/src/{patch.rs,store.rs}`)**:
   - **Bug**: `MountedBlueprint::unmount` calls `reset_source` BEFORE removing structural watches, triggering `store.notify` and setting `structural_dirty = true` during unmount; subsequent `flush()`, `set_themes()`, or `patch_blueprint()` enters `apply()` with `mounting = true` and spawns a zombie root!
   - **Fix**: Remove structural watches FIRST in `unmount()`, clear `structural_dirty`, mark the mount explicitly `unmounted = true`, and make post-unmount `flush()` a safe no-op (`Ok(FlushStats::default())`) and post-unmount `set_themes()` / `patch_blueprint()` / `patch_draft()` return a typed error (or clean no-op per contract) without ever respawning nodes or reclaiming namespaces.
   - **Tests**: Blueprint whose `if` watches local `state`/`computed`/token: `unmount()` followed by `flush()`, `set_themes()`, and `patch_blueprint()` never spawns zombie nodes or collides with another mount taking the namespace.

---

## Part 2: Close All 17 `[P1]` Edge Cases from `W6` Review

1. **Core interaction, focus, layers, `READ_ONLY` & `NodePool` (`fret-core`, `fret-host`, `fret-widgets`)**:
   - **`close_layer_at` & `focus_trap()`**: Re-check node availability inside `focus_trap()` and validate restore target in `close_layer_at` with `Interaction::Restore` so closing a layer with `FocusScope { trap: true }` properly restores focus instead of dropping it to `None`.
   - **`wants_keyboard(root)`**: Check `Interaction::Restore` (or `focus_trap()`) so a `Modal`/`Menu` containing a focused child `FocusScope { trap: true }` still returns `wants_keyboard(root) == true`.
   - **`Popover { block_shortcuts: false }` over `Modal`/`Menu`**: Ensure the topmost `Popover` permits focus, text editing, IME, clipboard, and AccessKit inside itself (not blocked by an underlying `Modal` focus trap).
   - **Focused `READ_ONLY` text selection rendering & guard**: Paint selection highlight & caret on focused `READ_ONLY` text inputs (and refresh clipped focused read-only editors), stop unfocused/trapped `READ_ONLY` pointer clicks from mutating selection, and omit `Action::SetTextSelection` in a11y when `F::DISABLED` is also set.
   - **`clipboard_key` (`session.rs`)**: Gate on `is_text_editing(id) || (text_edit(id).is_some() && semantic_flags(id).contains(READ_ONLY))` so `Ctrl+C/X/V` is NOT swallowed on an escaped non-editing `TextInput`.
   - **`NodePool::reconcile` (`virtual_list.rs`)**: Cancel text editing and reset scroll offsets across the entire recycled slot **subtree** (not just the outer `Box` container!) BEFORE focus recovery so descendant drafts are cancelled rather than committed on recycle.
   - **`reparent` & `detach_subtree` (`tree.rs`, `input.rs`)**: Cancel active text editing if reparented under a `READ_ONLY` ancestor; close open layers parented or anchored inside a detached subtree; expire `drag_sources` lifetimes inside `cancel_target_input(..., subtree = true)` when `suspend_input`/`detach_subtree` runs.
   - **Multi-window mouse switch (`input.rs`)**: Bump `tree.input.activity` on meaningful `PointerPhase::Move` so moving the mouse over Window A after keyboard input in Window B updates `ui.input.device` back to `"mouse"`.

2. **Data, Patch, Host & Kits (`fret-data`, `fret-host`, `kits/`)**:
   - **`slot` identity & positional reset (`patch.rs`)**: Include `slot` name in `Identity.group` and do NOT exempt `slot` from `positional` propagation when unnamed/positional; reject duplicate `id` on sibling flow nodes (`if`/`use`) so they cannot collide in `Identity`.
   - **`host_slot` -> custom tag retag (`patch.rs`)**: Require `node.tag == "host_slot"` (not merely `node.host_container`) so retagging `host_slot id="x"` to `data_grid id="x"` emits `MountDelta::removed` and removes orphaned Rust children.
   - **`Driver::redraw` pointer-lock order (`session.rs`)**: Run `self.settle_frame` BEFORE draining/applying `pointer_lock` actions so first-frame and tab-switch pointer locks apply to the newly active surface without being wiped by `window.show(...)`.
   - **`kits/fret-grid` & `kits/fret-table` `sessions_reset`**: Reset interactive state across entire slot/cell subtrees and recover focus once after resetting all slots (matching `reconcile`'s `recover_reset_focus` batching so focus never bounces between two reset slots).

3. **`fret-wgpu` (`crates/fret-wgpu/src/renderer.rs`)**:
   - **`set_gamma`**: Require `gamma.gamma.is_finite() && gamma.gamma > 0.0 && gamma.contrast.is_finite()` (rejecting `<= 0.0` just like `set_hdr_white_scale`).
   - **`clear_glyph_atlas()` on 0-visible-glyph `GlyphRun`**: Track `consulted_atlas: bool` on `PreparedPass` so `clear_glyph_atlas()` invalidates surfaces with non-empty `GlyphRun`s even when `glyph_instances == 0`, while quad-only surfaces still upload `0` bytes.
   - **Culled resource validation**: Record `(TextureId, rev)` / `(MaterialId, rev)` in `collect()` before clipping/culling so unregistering or incompatibly re-registering a culled resource still triggers validation on the next `prepare()`.

---

## Part 3: Extract `fret-a11y` as the 7th Core Crate (Hostless AccessKit Bridge)

1. **Create `crates/fret-a11y/`**:
   - Dependencies: **ONLY `fret-core`, `fret-render`, and `accesskit`** (ZERO `winit`, ZERO `wgpu`, ZERO `notify`, ZERO `fret-data`, ZERO `fret-widgets`, ZERO proc-macros, `unsafe_code = "forbid"`).
   - Move `crates/fret-host/src/a11y.rs` and `crates/fret-host/tests/a11y.rs` into `crates/fret-a11y/`.
   - Decouple line 24 (`use crate::dock::{accessors, records}`) cleanly by exposing a minimal host-agnostic `GraftTarget` / graft-slice interface on `Accessibility` so `fret-host`'s `dock` feeds its graft list into `fret-a11y` without `fret-a11y` knowing about `dock`!
   - Re-export `pub use fret_a11y::*;` (or `pub mod a11y`) from `fret-host` so existing `fret-host` callers keep zero friction.
2. **Update Workspace & Guardrails**:
   - Add `crates/fret-a11y` to root `Cargo.toml` workspace members, `tools/check_boundaries.py` (7-crate topology, allowed internal deps `{"fret-core", "fret-render"}`, forbidden external deps `{"wgpu", "winit", "kdl", "taffy", "parley", "syn", "quote", "proc-macro2"}`, advisory LOC target `2_000`), `AGENTS.md`, `docs/adr/0001-hostless-topology-and-budgets.md`, and `.github/workflows/ci.yml`.
   - Include `LICENSE-MIT`, `LICENSE-APACHE`, `README.md`, and `rustdoc` checks on `fret-a11y`, and verify `cargo check --target wasm32-unknown-unknown -p fret-a11y` if `accesskit` supports wasm32 (or document platform target cleanly).

---

## Part 4: Internal Submodule Decomposition (Zero Behavioral Change)

Split the 6 monolithic `>1,000`-line source files into clean, idiomatic module directories so `W7`–`W10` remain easy to navigate, test, and review (keeping all public APIs identical):
- `crates/fret-core/src/input.rs` (`1,435` LOC) -> `crates/fret-core/src/input/{mod.rs,hit.rs,pointer.rs,keyboard.rs,drag.rs}`
- `crates/fret-core/src/text.rs` (`1,184` LOC) -> `crates/fret-core/src/text/{mod.rs,cache.rs,edit.rs,ime.rs}`
- `crates/fret-core/src/behaviors.rs` (`1,050` LOC) -> `crates/fret-core/src/behaviors/{mod.rs,focus.rs,layers.rs,motion.rs}`
- `crates/fret-data/src/patch.rs` (`1,676` LOC) -> `crates/fret-data/src/patch/{mod.rs,expand.rs,reconcile.rs,style.rs}`
- `crates/fret-host/src/session.rs` (`1,521` LOC) -> `crates/fret-host/src/session/{mod.rs,gpu.rs,window.rs,input.rs,driver.rs}`
- `crates/fret-widgets/src/primitives.rs` (`1,867` LOC) -> `crates/fret-widgets/src/primitives/{mod.rs,controls.rs,number.rs,menu.rs,tree_view.rs}`

---

## Verification Gates

1. `cargo fmt --all -- --check && cargo fmt --manifest-path kits/Cargo.toml --all -- --check`
2. `cargo test --workspace && cargo test -p fret-wgpu --features vello && cargo test -p fret-host --features vello && cargo test -p fret-core --features complex-scripts`
3. `cargo clippy --workspace --all-targets -- -D warnings && cargo clippy -p fret-wgpu --all-targets --features vello -- -D warnings && cargo clippy -p fret-host --all-targets --features vello -- -D warnings`
4. `python3 tools/check_boundaries.py` (7-crate topology + advisory LOC report + `WGSL <= 5`)
5. `cargo check --target wasm32-unknown-unknown -p fret-render -p fret-core -p fret-data -p fret-wgpu -p fret-widgets && cargo check --target wasm32-unknown-unknown -p fret-wgpu --features vello && cargo check --target wasm32-unknown-unknown -p fret-wgpu --example embedded_3d_sandbox`
6. `RUSTDOCFLAGS="-D warnings" cargo doc --workspace --no-deps`
7. `cargo test --manifest-path kits/Cargo.toml --workspace && cargo test --manifest-path kits/Cargo.toml --no-default-features -p fret-test && cargo test --manifest-path kits/Cargo.toml --no-default-features --features golden -p fret-test && cargo clippy --manifest-path kits/Cargo.toml --workspace --all-targets -- -D warnings`
8. `cargo check --manifest-path benches/fret-bench/Cargo.toml --features fret --bin fret`
9. Mark `W6-Fix` `[DONE]` in `docs/development-plan.md`.
