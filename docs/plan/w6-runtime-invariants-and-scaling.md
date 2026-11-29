# Plan `W6`: `W5-Fix` + Runtime Invariants, Sandbox Hardening, True `O(1)` Local Scaling & Fine-Grained GPU Invalidation

- **Status**: `[DONE]`
- **Base Commit**: `b073973` (`W5`)
- **Owning ADRs**: [ADR-0002](../adr/0002-three-tier-state-and-reactive-bindings.md), [ADR-0003](../adr/0003-fret-kdl-grammar-and-hot-reload.md), [ADR-0004](../adr/0004-drawlist-and-lean-wgpu-pipeline.md), [ADR-0005](../adr/0005-incremental-layout-text-ime-and-a11y.md), [ADR-0007](../adr/0007-unified-input-focus-keymaps-and-dnd.md), [ADR-0009](../adr/0009-extension-boundaries-testing-macros-and-ecosystem.md), [ADR-0010](../adr/0010-performance-registries-and-non-goals.md)

> [!IMPORTANT]
> **Execution, Commit & LOC Budget Rules**:
> - Execute cleanly in order `Part 1 -> Part 6` directly on `main`. **Land one clean, independently verified commit per Part** (not one giant commit) so every invariant and performance target is bisectable.
> - **Hard LOC Headroom Discipline**: At `b073973`, `fret-core` is `5,842 / 6,000` and `fret-data` is `4,731 / 5,000`. Consolidate duplicate interaction/validation helpers and replace redundant `draft()` / scanning boilerplate as you go so **`fret-core <= 5,920`**, **`fret-data <= 4,920`**, and all 6 crates + `WGSL <= 5` + `unsafe_code = "forbid"` pass `python3 tools/check_boundaries.py` with room to spare. Never weaken any lint or guardrail.

---

## Part 1: `W5-Fix` — Session Migration Propagation, `host_slot` Retagging, External Semantic Routing & Kit Cleanup

Close every `[P0]` and `[P1]` uncovered in the `b073973` review before layering `W6` features on top:

1. **`[P0]` Propagate positional ancestor reset to keyed descendants (`crates/fret-data/src/patch.rs`)**:
   - Track `positional: bool` in `Expansion` `Scope` whenever an enclosing `if`, `use`, or non-unique/computed `for` matches positionally (instead of hiding its ordinal only inside `child.group`).
   - Propagate `ancestor_reset: bool` recursively down `MountedBlueprint::reconcile` so a keyed descendant (`text_input id="title"`) inside a positionally reused/reset `box` / `if` / `use` is forced to `SessionCompatibility::Reset` rather than migrating focus, IME preedit, draft, scroll, or capture from an old sibling branch into a newly inserted sibling branch.
2. **Do not wipe un-ID'd sessions on non-reload runtime refreshes (`crates/fret-data/src/patch.rs`)**:
   - Distinguish runtime refreshes (`replacement.is_none()`, e.g. an unrelated `if`/`for` toggling in `flush()` or `set_themes()`) from blueprint source hot-reloads (`replacement.is_some()`): when `replacement.is_none()` and `(old.identity == next.identity && old.span == next.span && old.tag == next.tag && old.writes == next.writes)` (with `!ancestor_reset`), preserve interactive sessions so typing or scrolling in an un-ID'd widget is never aborted by an unrelated `if`/`for` update or theme switch.
3. **Fix `reset_interactive_state`, drag-over reset, `recover_reset_focus` ordering & `host_slot` retagging (`crates/fret-core/src/{tree.rs,input.rs}`, `crates/fret-data/src/patch.rs`)**:
   - Have `UiTree::reset_interactive_state(id)` clear `:hover` (`clear_hovers`) as well as focus/editing/scroll/capture so repurposed siblings never inherit stale `PseudoState::HOVERED`.
   - Fix `cancel_target_input(id, false)` (`input.rs:785`): resetting a hovered drop target (`over && !subtree`) must call `set_drag_over(None)` (matching node removal), NOT `end_drag(true)`. Also reject already-expired `drag.lifetime.strong_count() == 0` up front in `resume_drag_session`, and drop stale `old.active`/`old.forced`/`old.effects` on `Reset` nodes.
   - Run `store.flush(tree)` / `store.flush_bindings` BEFORE `tree.recover_reset_focus(...)` in `apply()` / `flush()` so recovering focus onto a surviving `text_input` does not turn on `is_text_editing` before pending `"value"` writes land.
   - When `host_slot id="x"` is retagged to a non-host tag (e.g. `box id="x"`), report `MountDelta::removed` (even before the first `take_delta()`) and reset cleanly instead of silently orphaning attached Rust children on the `box`. Always run `check_tree(tree)` at entry to `set_themes` (even when `self.themes == themes`), and prune stale `self.nodes` entries if a blueprint node was externally removed.
4. **Fix external semantic action routing, `Dropdown` toggle-close & `Driver` pointer lock (`crates/fret-core/src/semantics.rs`, `crates/fret-host/src/{a11y.rs,session.rs}`, `crates/fret-widgets/src/primitives.rs`)**:
   - Give `HostApp::handle_semantic_action` consistent first claim across `Click`, numeric `SetValue` / `Increment` / `Decrement`, and `Expand` / `Collapse` (keeping string `SetValue` routed directly to `TextInput::edit_semantic_text`, and falling back to built-in `edit_semantic_value` / `trigger` / `Widgets::run_semantic_action` when `handle_semantic_action` returns `false`). Also fix write-bound numeric nodes advertising `INCREMENT`/`DECREMENT` without `SET_VALUE`.
   - Fix `tree.activate_semantic(id)` / `Widgets::run_semantic_action` so unclaimed `ACTIVATE` returns `false` (respecting `tree.trigger` / `self.activate` return values) instead of falsely swallowing rejected external widget requests, and guard `Widgets::run_semantic_action` against concurrent `NumberMode::Scrub`.
   - Fix `Driver::redraw` to cancel capture (`MOUSE_CANCEL`) if `window.pointer_lock(true)` returns `false`, and drain `take_pointer_lock_request()` unconditionally in `Driver::actions` (even when `event.is_none()`, e.g., after `handle_semantic_action`).
   - Add tests in `crates/fret-host/tests/a11y.rs` covering `HostApp::handle_semantic_action` priority, rejection/fallback, `Dropdown` a11y toggle-close (with Part 3 anchor rule), and immediate pointer-lock release.
5. **Fix `kits/` test isolation & `sessions_reset` handling (`kits/fret-test/`, `kits/fret-table/`, `kits/fret-grid/`, `.github/workflows/ci.yml`)**:
   - Remove `"widgets"` from `kits/fret-test/Cargo.toml` `default` features (`default = ["golden"]`, keeping `widgets` optional for callers or using local `Widgets::default()` in `fret-table`'s composition test) so BOTH CPU and GPU `CurveEditor` tests in `kits/fret-test` compile and run with **zero `fret-widgets` dependency** by default; add `--no-default-features --features golden -p fret-test` to CI compile/test checks.
   - Update `kits/fret-table/src/mount.rs` so `sessions_reset` also resets interactive state on Rust-owned cells/dividers and `release_resize` calls `tree.reset_interactive_state(resize.divider)` instead of dispatching a synthetic `InputEvent::PointerCancel` (fixing both `input_events` inflation and `Touch` button-suppression leak).
   - Handle `delta.sessions_reset` in `kits/fret-grid/src/mount.rs` to clear focus/drag state on Rust-owned grid slots.
6. **Tests**:
   - `crates/fret-data/tests/patch.rs`: positional `box`/`if`/`use` wrapping keyed `text_input id="title"` forces reset on sibling insert; non-reload `flush()` (`if` toggle / `set_themes`) preserves un-ID'd editor/scroll/drop-target; `:hover` cleared on reset; `recover_reset_focus` preserves pending `"value"` write; `host_slot` -> `box` retag reports removal.

---

## Part 2: Strict `DataStore` Ownership, Persistent `extern` Contracts, Multi-Mount Isolation & Sandbox Security (`fret-data` + `fret-widgets`)

1. **Mount-scoped ownership for `computed`, `state`, `tokens`, immutable `PathOrigin` & `StoreId` verification (`crates/fret-data/src/{store.rs,patch.rs}`)**:
   - Stamp every `DataStore` with a unique `StoreId(u64)` and verify it on `MountedBlueprint` operations (`check_store`), preventing OOB/underflow panics on mismatched `DataStore`s.
   - Enforce clean multi-mount ownership:
     - Either scope mount-local `state` / `computed` / theme-token overrides per mount instance (recommended, keeping `extern`/host paths global) OR reject conflicting takeover when a second live mount registers a different `computed` expression or conflicting `state` on an already-owned path with a typed error (while refcounting identical shared declarations safely).
     - Isolate `tokens` / `set_themes` across coexisting mounts so Mount A calling `set_themes` or `unmount` NEVER clobbers Mount B's active `$token` values.
     - Track mount-owned `state` paths and reset them when the owning mount unmounts so remounts start clean instead of inheriting stale/wrong-typed values.
   - Make `PathOrigin` immutable once created: `path_with_origin` MUST NOT flip an existing `Host` or `Token` path to `Local`, and forbid `computed` / `state` from taking over a `Host` or `PathPrivacy::Secret` path (preserving `slot.secret` across mount/unmount).
2. **Enforce `extern` `ValueKind` and `read-only=#true` for the entire mount lifetime (`crates/fret-data/src/{store.rs,patch.rs}`)**:
   - Reject duplicate conflicting `extern` declarations across root + imports instead of silently overwriting `read_only` or `ValueKind`.
   - Track active `extern` `ValueKind` + `read_only` constraints in `DataStore` (`PathState`) for the lifetime of mounted blueprints (refcounted across mounts):
     - Reject incompatible `ValueKind` writes through `set`, `set_typed`, and `try_key::<T>` (returning `false` / typed error while keeping undeclared dynamic paths flexible via `UiValue`);
     - Enforce `read_only` in `DataStore::route_action` and cross-mount `bind:*`; block `SetPath` on `Host`-origin `computed` paths and reject/clamp strings exceeding sandbox `max_string_bytes`.
3. **Scope `MountedBlueprint::flush`, fix `sync_tree_tokens`, prune empty trees & close `Widgets`/`VisualInspector` leaks (`crates/fret-data/src/{store.rs,patch.rs}`, `crates/fret-widgets/src/{inspector.rs,primitives.rs}`)**:
   - Scope `MountedBlueprint::flush` so flushing Mount A only flushes Mount A's bound nodes (not sibling Mount B on the same `UiTree`, and without stealing Mount B's `FlushStats`).
   - Prune empty `TreeSubscriptions` on `unsubscribe_node` (and auto-prune dead `NodeId` subscriptions during `flush_bindings`) so dropped/unmounted trees never leak unbounded iteration in `self.trees`.
   - Fix `DataStore::sync_tree_tokens`: mounting a new idle `UiTree` (default `Mouse`, `reduced_motion = false`) MUST NOT clobber an active tree's `Gamepad` / `reduced_motion = true`; track per-tree input activity serial / revision so returning keyboard input on Tree A (after Tree B switched to `Gamepad`) publishes `"keyboard"` back cleanly.
   - Assign every `VisualInspector` a unique `MountId` (`fret.visual.<seq>`) instead of hardcoded `"fret.visual"`, guard `self.selected` with `tree.kind(id).is_some()` before mutating/previewing, unsubscribe `Widgets::bind_theme` bindings on `Widgets::remove` / `KeepLifecycle::Destroy` / `BuiltInspector::close`, and add `Widgets::prune(&mut self, tree)`.
4. **Close all 3 Sandbox DoS / Bypass vectors (`crates/fret-data/src/{blueprint.rs,patch.rs,sandbox.rs}`)**:
   - **Eliminate `O(tokens * themes)` path-interning DoS**: stop pre-multiplying every `(theme, token)` pair into permanent `DataStore` paths; store/resolve theme token overrides without cartesian path explosion and bound interned paths under `SandboxLimits` (1,000 tokens x 1,000 empty themes must be rejected or stay `O(tokens)`).
   - **Close decoy-template manifest/sandbox bypass**: never allow an uncalled template's `use "Main" secret="0"` to scrub `"secret.*"` from `extract_manifest().read_paths` or `write_paths`; also validate `PropExpr::Asset` on `on-*` action props.
   - **Bound `cascade_edge` shorthand expansion & fix `allowed_assets`**: account expanded shorthand bindings/ops (`padding`/`margin`/`inset`) against `SandboxLimits::Bindings` and `ExprOps`/depth (blocking 6x binding amplification and 2,000-deep `LengthOr` chains); allow `SandboxPolicy::allowed_assets` URIs on `texture`/`atlas`/`material` without spuriously requiring `readable_host_paths`.
5. **Tests**:
   - Repro tests for: two `namespace = None` mounts with same vs conflicting `computed` & `tokens` & `state`; persistent `extern score i32` rejecting `store.key::<bool>("score")` + `set_typed(true)` and `extern read-only=#true` blocking `route_action`; `Host`/`Secret` takeover rejection; 1,000 tokens x 1,000 themes DoS test; decoy-template `secret.*` sandbox test; `cascade_edge` sandbox limit test; two coexisting `VisualInspector` instances; `KeepLifecycle::Destroy` subscription cleanup.

---

## Part 3: Unified Core Interaction Boundary & Lifecycle Integrity (`fret-core` + `fret-host` + `fret-widgets`)

1. **One canonical core interaction predicate (`UiTree::can_interact_in(root, id, intent)`) shared across Pointer, Keyboard, IME, Clipboard, Semantic Actions & AccessKit (`crates/fret-core/src/{input.rs,behaviors.rs,semantics.rs,text.rs}`, `crates/fret-host/src/{a11y.rs,session.rs}`)**:
   - Replace scattered `node_available` / `focus_allowed` / ad-hoc checks with one compact authority enforcing ALL 5 invariants (also reducing net LOC in `fret-core`!):
     1. **Reachability**: `id` must be reachable from `root` or an open layer (blocks detached subtrees from `detach_subtree` receiving keyboard, IME, `Confirm`, `Keymap`, or captured pointer events);
     2. **Ancestor availability & layer consistency**: block `Display::None` and `DISABLED` ancestors, and make `semantic_flags` stop at `is_layer_root` (or auto-close layers when their anchor ancestor hides/disables) so visual paint, hit-test, and AccessKit never disagree;
     3. **Modal / Menu / `block_shortcuts` / `FocusScope { trap: true }` scope**:
        - Enforce uniformly on ALL AccessKit & semantic actions (`SetValue`, `Click`, `SetTextSelection`, `ReplaceSelectedText`, `Increment`, `Decrement`, `Expand`, `Collapse`), host `Ctrl+C`/`X`/`V` (`clipboard_key`), `copy_selection` / `cut_selection` / `paste_text`, `ime_query`, and `Keymap`/`cancel` (also guarding disabled/hidden `root`);
        - **Dropdown toggle-close exception**: let a `LayerKind::Menu` record its optional trigger/anchor node (already passed or explicitly linked on `LayerSpec`) so activating the open `Dropdown`'s own trigger button via AccessKit `ACTIVATE` is allowed to close the menu, while all other background controls remain blocked!
        - Fix `Menu { block_shortcuts: false }` opened over `Modal { block_shortcuts: true }` so keyboard input still reaches the top menu;
     4. **`SemanticsFlags::READ_ONLY`**: enforce across ALL interactive text editing paths (`focus_text`, `set_text_editing`, `preedit_text`, `commit_text`, `edit_text_key`, `cut_selection`, `paste_text`, `replace_text_in_range_utf16`) while keeping copy/selection/caret reading allowed;
     5. **Overlay blur & rotated clip hit-testing**: fix `blur_text_pointer()` so clicking non-focusable background inside an open overlay blurs editors inside that overlay; test inverse local clip bounds on rotated clip containers instead of surface AABB.
2. **Unified structural cleanup on `reparent`, `open_layer`, hide/disable, and `NodePool::reconcile` (`crates/fret-core/src/{tree.rs,input.rs}`, `crates/fret-widgets/src/{virtual_list.rs,primitives.rs}`)**:
   - `reparent` (`append_child` / `detach_subtree`): clear stale `PseudoState::HOVERED` on old ancestors, recover/blur focus if a focused node escapes a `Modal`/`FocusScope { trap: true }` or enters a `DISABLED`/`Display::None`/detached subtree, and cancel stale captures/drags/editing.
   - `open_layer`, `Display::None`, `DISABLED`, `style_mut`: cancel occluded/invalidated `PointerCapture`s (emitting `pointer_lock = Some(false)`), `DragSession`s, and `HOVERED` states.
   - `NodePool::reconcile` (`crates/fret-widgets/src/virtual_list.rs`): call `reset_interactive_state` on recycled row slots (and abort any active `Widgets::number` scrub bound to that slot) so row `0`'s focus/draft/scrub never bleeds into row `50`; clear `EXPANDED`/`EXPAND`/`COLLAPSE` in `apply_tree_drop` when emptying a parent.
3. **Tests**:
   - Repro tests for: modal blocking ALL AccessKit actions + clipboard + IME + `FocusScope::trap`, while allowing open `Dropdown` trigger toggle-close and `Menu`-over-`Modal` keyboard nav; `READ_ONLY` blocking key/IME/paste/cut/replace; `detach_subtree` blocking input; `reparent` clearing `:hover` & modal-escaped focus; `NodePool::reconcile` clearing recycled row draft/focus.

---

## Part 4: True `O(1)` Local-Change Scaling — Eliminate Remaining `O(total)` Clones, Scans & Rebuilds (`fret-data` + `fret-core` + `fret-host`)

1. **Zero-clone runtime `if`/`for` & token-only `set_themes` (`crates/fret-data/src/{patch.rs,store.rs,sandbox.rs}`)**:
   - Separate routine runtime `if`/`for` structural refreshes (and token-only `set_themes`) from atomic-rollback asset hot-reloads:
     - Routine `if`/`for` refreshes MUST NOT call `store.draft()` / clone `StoreState` or linearly scan `0..state.paths.len()` in `store.publish()`.
     - For atomic reloads (`BlueprintDraft::apply`), replace full `StoreState::clone()` with a compact touched-path delta journal, and run `sandbox.shape` once per batch instead of `O(batch_ops * total_ast_nodes)`.
   - **Acceptance test**: toggling 1 `if` removing 1 `box` with `20,000` unrelated paths in `DataStore` allocates `O(1)` bytes (asserting allocation bytes with `20,000` unrelated paths stay within `<= 2x` of the `0`-unrelated-path baseline, not `~3 MB`).
2. **Local `O(|computed|)` topological sort & dirty-driven `watched` (`crates/fret-data/src/{store.rs,patch.rs}`)**:
   - In `DataStore::replace_computed_internal`, sort ONLY the `computed` path subset instead of allocating/iterating `0..state.paths.len()`.
   - Track `self.watched` paths through `DataStore` dirty notifications instead of linearly scanning every mount's `self.watched` on unrelated writes.
3. **`SparseSecondaryMap` for transforms & smart `layout_tree` invalidation (`crates/fret-core/src/{tree.rs,layout.rs}`)**:
   - Switch `transforms` and `world_inv_affine` from dense `SecondaryMap` to `SparseSecondaryMap` so `refresh_affines()` is `O(|transformed_nodes|)` instead of `O(total_nodes_capacity)`.
   - Skip `tree.invalidate_affines()` in `layout_tree` when zero bounds changed, and avoid marking `paint_order_dirty` in `style_mut` when z-order/clip/layer/opacity/transform fields did not change.
4. **AccessKit `O(1)` scroll/transform projection & clipped `Text` culling (`crates/fret-host/src/a11y.rs`, `crates/fret-core/src/paint.rs`)**:
   - Emit parent-local AccessKit bounds + `Node::set_transform` on scrolled/transformed containers so a 1px scroll updates only the scrolled container node (zero descendant rebuilds, zero `TextRun` regeneration across 10k off-screen rows!).
   - Cull off-screen `Text` nodes inside clipped `ScrollView`s in `paint.rs` using conservative visual overhang bounds (e.g. cached text visual bounds / font-size margin) instead of unconditionally emitting every off-screen `Text` node.
5. **Tests**:
   - Allocation invariance test for `if` toggle + `computed` mount/unmount with 20,000 unrelated `DataStore` paths;
   - `a11y` test verifying a 1px scroll updates only the scrolled container's transform (not regenerating descendant nodes or `TextRun`s);
   - `paint` test verifying clipped `ScrollView` culls off-screen `Text` nodes while preserving visible glyph overhang.

---

## Part 5: `fret-wgpu` Fine-Grained Per-Surface Invalidation & Collision-Free Font Namespaces (`fret-render` + `fret-core` + `fret-wgpu`)

1. **Per-surface resource dependency tracking (`crates/fret-wgpu/src/renderer.rs`)**:
   - Remove the global `resource_revision` hammer from `PrepareSignature`:
     - Record on each `UiPassState` only the `(TextureId, rev)` and `(MaterialId, rev)` entries actually referenced in that surface's prepared batches (with per-texture and per-material revision counters).
     - Updating an `ExternalTexture` `view` with identical `(alpha, transfer)` updates its `TextureSlot` bind group in place with **0 instance upload bytes on EVERY surface** (even surfaces using that texture!); changing `(alpha, transfer)` or unregistering invalidates **only** surfaces referencing that `TextureId`.
     - Indirect `Material`'s group-2 bind group through a shared slot (matching `TextureSlot`) so `set_material_bind_group` uploads **0 instance bytes** on all surfaces, and `register_material` / `unregister_material` invalidates **only** surfaces referencing that `MaterialId`.
2. **Stop spurious `GlyphAtlas::revision` bumps (`crates/fret-wgpu/src/atlas.rs`)**:
   - Do NOT bump `atlas.revision` on unpinned LRU evictions (prepared surfaces pin all their used tiles!) or on `self.empty` whitespace cache resets; only bump on `clear_glyph_atlas()` (and ignore `atlas_revision` entirely on surfaces with zero glyph instances).
   - Reset `scaler_scope` and `scaler_epoch` inside `GlyphAtlas::clear()`.
3. **Move uniform-only state OUT of `PrepareSignature` (`crates/fret-wgpu/src/renderer.rs`)**:
   - Exclude `WorldSpace3D.model_matrix`, `gamma`, `hdr_white_scale`, and `target_encoding` from `PrepareSignature` (only `logical_size`, `scale_factor`, and 2D-vs-3D mode affect instance buffers).
   - Validate `gamma.is_finite()` in `set_gamma` (preventing `NaN` cache poisoning) and read live `self.gamma` / `self.hdr_white_scale` / `model_matrix` in `render()` so rotating a 3D diegetic panel or adjusting gamma/HDR scale uploads **0 instance bytes**.
4. **Collision-free manual `DrawList` font namespace allocator (`crates/fret-render/src/draw_list.rs`, `crates/fret-core/src/text.rs`)**:
   - Expose `pub fn next_font_namespace() -> u64` in `fret-render` (monotonic `AtomicU64` starting at `1`) and use it for BOTH `TextLayoutCache` and manual `DrawList::set_font_scope` callers so manual lists can never accidentally collide with `TextLayoutCache`.
5. **GPU Pixel & Upload Regression Tests (`crates/fret-wgpu/tests/pixel_tests.rs`)**:
   - Static 1,000-quad panel uploads **`0` instance bytes** and **`0` atlas bytes** when:
     1. an unrelated `ExternalTexture` updates or unregisters;
     2. an unrelated `Material` registers or updates its bind group;
     3. `WorldSpace3D.model_matrix` rotates/translates;
     4. `set_gamma` (including `NaN` ignored) or `set_hdr_white_scale` changes;
     5. another surface triggers `GlyphAtlas` LRU eviction or whitespace reset.
   - Same-`font_id` revision-only GPU pixel test switching Ahem -> Noto on fixed `(font_namespace, font_id = 0)` by bumping only `font_db_rev` (verifying `scaler_epoch` produces distinct pixels).

---

## Part 6: LOC Compression, Docs Precision & Final Release Gates

1. **LOC Headroom Check**:
   - Verify `fret-core <= 5,920 / 6,000`, `fret-data <= 4,920 / 5,000`, `fret-host <= 3,400 / 3,500`, `fret-wgpu <= 6,000`, `fret-widgets <= 5,000`, `fret-render <= 2,000`, `WGSL <= 5`.
2. **Close all remaining doc drift**:
   - `docs/engine-integration.md`: remove outdated `"Keep face IDs unique across surfaces sharing one atlas."`, document `(font_namespace, font_db_rev)` / `next_font_namespace()`, `sessions_reset`, `host_slot` / `check_ownership`, `SemanticActionRequest`, `HostApp::handle_semantic_action`, and zero-upload `ExternalTexture`/`Material`/`WorldSpace3D` rules;
   - `docs/adr/0003-fret-kdl-grammar-and-hot-reload.md`: fix `CompiledBlueprint::dependencies` -> `UiBlueprint::dependencies`;
   - Update remaining 4 `"Frozen"` phrases (`docs/architecture.md:40,44`, `docs/adr/0010-performance-registries-and-non-goals.md:32-33`, `docs/why-fret.md:99`, `AGENTS.md:8`) to match `Core Contracts (0.x — Pre-1.0)`;
   - Update `docs/contracts.md`, `docs/adr/0002`, `docs/adr/0004`, `docs/fret-language-spec.md` (`host_slot` disallowed in sandboxed mounts; accurate `MaterialDesc` / `render` signatures; mount-scoped `state`/`computed`/`tokens` & persistent `extern` lifetime), `kits/README.md`, and `README.md`.
3. **Update `.github/workflows/ci.yml`** to also verify `cargo test --manifest-path kits/Cargo.toml --no-default-features -p fret-test` and `cargo check --manifest-path kits/Cargo.toml --no-default-features --features golden --tests -p fret-test` (confirming GPU `CurveEditor` compiles with zero `fret-widgets` dependency).

---

## Verification Gates

1. `cargo fmt --all -- --check && cargo fmt --manifest-path kits/Cargo.toml --all -- --check`
2. `cargo test --workspace && cargo test -p fret-wgpu --features vello && cargo test -p fret-host --features vello && cargo test -p fret-core --features complex-scripts`
3. `cargo clippy --workspace --all-targets -- -D warnings && cargo clippy -p fret-wgpu --all-targets --features vello -- -D warnings && cargo clippy -p fret-host --all-targets --features vello -- -D warnings`
4. `python3 tools/check_boundaries.py`
5. `cargo check --target wasm32-unknown-unknown -p fret-render -p fret-core -p fret-data -p fret-wgpu -p fret-widgets && cargo check --target wasm32-unknown-unknown -p fret-wgpu --features vello && cargo check --target wasm32-unknown-unknown -p fret-wgpu --example embedded_3d_sandbox`
6. `RUSTDOCFLAGS="-D warnings" cargo doc --workspace --no-deps`
7. `cargo test --manifest-path kits/Cargo.toml --workspace && cargo test --manifest-path kits/Cargo.toml --no-default-features -p fret-test && cargo test --manifest-path kits/Cargo.toml --no-default-features --features golden -p fret-test && cargo clippy --manifest-path kits/Cargo.toml --workspace --all-targets -- -D warnings`
8. `cargo check --manifest-path benches/fret-bench/Cargo.toml --features fret --bin fret`
9. `cargo publish --workspace --dry-run`
10. Mark `W6` `[DONE]` in `docs/development-plan.md`.
