# Plan 12: Retained State-Machine Hardening, Stateful Oracle Fuzzing & Custom Control Cookbook

- **Priority**: P1, before 1.0. Builds on Plan 10 and can run alongside Plan 11.
- **Status**: Ready ([execution index](README.md#active-sub-tracks))
- **Owning ADRs**: [ADR-0001](../adr/0001-hostless-topology-and-budgets.md), [ADR-0002](../adr/0002-three-tier-state-and-reactive-bindings.md), [ADR-0004](../adr/0004-drawlist-and-lean-wgpu-pipeline.md), [ADR-0005](../adr/0005-incremental-layout-text-ime-and-a11y.md), [ADR-0006](../adr/0006-headless-behaviors-widgets-and-reflection.md), [ADR-0007](../adr/0007-unified-input-focus-keymaps-and-dnd.md), [ADR-0010](../adr/0010-performance-registries-and-non-goals.md), [ADR-0017](../adr/0017-retained-sync-invariants-lifecycle-primitives-and-stateful-verification.md)
- **Crates & Paths**: `crates/fret-core`, `crates/fret-data`, `crates/fret-base`, `crates/fret-devtools`, `crates/fret-canvas`, `crates/fret-a11y`, `crates/fret-host`, `crates/fret-wgpu`, `kits/fret-table`, `kits/fret-grid`, `kits/fret-test`, `fuzz/`, `docs/custom-controls-cookbook.md`

---

## Goal

Verify retained state and lifecycle across the core, GPU, and desktop host. Give authors a
runnable recipe for custom controls such as node graphs, timelines, and brushes.

---

## 1. Kernel, GPU, and Host Hardening

### `12a` lifecycle and control contracts

1. **Removal journal and subscriber registry (`fret-core`, `fret-data`).** Keep the 4,096-entry
   removal history bounded and reclaim dead `Weak` subscriptions even when no nodes are removed.
   Reuse `LinkIndex`'s cursor across structural rebuilds. Prune dead IDs from `LinkScope` `sources`
   and `targets` as well as `members`, on ordinary drains and lag recovery.
   - Repeat subscription/release and `.fret` remount/rebuild with unchanged tree topology and
     reused node IDs to verify that live subscriptions and registry storage stay bounded.
   - In `> 4096` removal storms, verify `RemovalLagged` recovery prunes subscriber-owned state
     in `TextLayoutCache`, `DataStore` (node bindings and surface environments), `LinkIndex`,
     and `fret-grid`. Check that the store's tree-lifetime cursor is released as well. Verify
     retirement separately through `MountDelta` for `BaseRuntime` and `fret-table` and
     the incremental change stream for `fret-a11y`.
2. **One motion tick per tree (`fret-data`).** Guard `SurfaceFrame::finish` at tree/frame scope
   according to [ADR-0001](../adr/0001-hostless-topology-and-budgets.md). Step two independent
   roots on one `UiTree` with the same nonzero `dt` in one frame and assert both present, but
   motion advances once. Two independent trees each advance once on their own clocks.
3. **Controlled edit settlement (`fret-base`).** Consolidate the `ValuePort::{Local, Controlled,
   TwoWay}` draft, emit, and settle protocol into a shared `ControlledPort`. Retain `ChangeSource`,
   transaction identity, and duplicate or stale receipt handling across numeric and text fields,
   sliders, toggles, and selects. Test the distinct receipt and echo states in §3.
4. **Pool generation and offscreen focus (`fret-base`).** Keep the existing `VirtualRowPool`
   slot guard and add generation-checked deferred work for `NodePool`. Recycling a slot for a
   new key cancels its pending dwell, edit, and drag work. `focus_item(key)` records the key and
   scrolls in phase one, then resolves focus when that key binds to a live slot in phase two.
   Cancel on delete, filter, disable, or surface switch. Assert container keyboard focus,
   semantic active descendant, and inline-editor focus separately. Keep active editing or
   IME rows pinned while the session remains eligible.
5. **Overlay anchor lifetime (`fret-core`).** Deleting an anchor retires its overlays and
   restores eligible focus. A live anchor clipped out of the viewport or detached from its
   presenting root follows `hide_when_detached`. Test both policies and stale opener identity
   after a row rebind.
6. **AccessKit focus eligibility (`fret-a11y`).** Use the incremental projection to guard focus
   just before emission, falling back to the nearest eligible container or projection root.
   Child mutations dirty affected parents. Replay tests prove reachability and parent-before-child
   graft order without a production full-tree walk.
7. **Reload defaults and scoped reset (`fret-data`, `fret-devtools`).** Track default provenance
   separately from value equality for both document-level and instance-level `state`.
   Refresh an untouched default when its declaration changes, including expression defaults.
   Exercise two instances with different edits, including an explicit user write back to the
   old default. Keep that edited value on reload. `Hard Reset State` cancels active edits in
   the target mount before reinitializing its UI-local state. Check that other mounts and host
   paths are unaffected.
8. **Deferred work on reveal (`fret-data`).** Verify that parked readers catch up to current
   values on reveal. Cover a shared live reader in another root or tree and a binding that
   reveals the branch itself. Preserve the `authored_tree_heap` and warmed `B1`/`B3` allocation
   budgets.

### `12a` GPU and desktop host regressions

- **Sub-viewport backdrop prepass (`fret-wgpu`).** Validate one physical viewport, scissor, and
  projection for both `prepare_layers` and `UiRenderPass::with_viewport`. If backdrop blur is
  supported only for a full attachment, return an explicit error for sub-viewports and document
  the separate target per viewport. Run a non-zero-origin, two-color GPU pixel case to verify
  sampling alignment, or to verify rejection and the pixels from the separate-target route.
- **Fallible external texture publication (`fret-wgpu`).** Share one validation and publication
  contract across `register_external_texture`, `update_external_texture`, and texture transactions.
  Check available descriptor constraints for a single-sample, filterable 2D view, usage, and
  device compatibility. Return an actionable error without replacing a valid view, sampler, or
  lease. Verify rejected replacement and transaction failure leave the old texture drawable.
- **In-tree popup fallback (`fret-host`).** If `inner_position()` or native global positioning
  is unavailable, as on Wayland, present the in-tree popup required by
  [ADR-0007](../adr/0007-unified-input-focus-keymaps-and-dnd.md). A capability-path regression
  must show that an unavailable origin creates no unpositioned OS window and preserves
  anchor, dismissal, and focus behavior.

## 2. Runnable custom control cookbook (`12a`)

Write `docs/custom-controls-cookbook.md` and ship a compiled, CI-tested mini node graph or
keyframe timeline of roughly 150 lines. Demonstrate vector drawing and hit testing via
`fret-canvas`, and explain where `CustomMaterial` or `RenderSlot` fits. Follow the same control
through initial mount, `MountDelta`, compatible reload with an active session, and unmount.
Keep per-node state in a `SecondaryMap` with `RemovalCursor` and show `RemovalLagged` pruning.
Route document writes through `UiAction` and `EditPhase` so Undo stays in the host document.
Verify pointer drag, connection or keyframe edits, zoom/pan, reload, and clean retirement
headlessly. Link the shipped cookbook from the architecture and agent routing docs.

## 3. Stateful oracle fuzzer and dual-tier goldens (`12b`)

**Production boundary.** Whole-tree validation belongs in `FretTester`, test helpers, and
fuzzing. Frame paths use incremental state.

1. **Surface invariants.** Add `FretTester::assert_surface_invariants()` for acyclic retained
   topology, valid live IDs and focus across `UiTree`, mounts, capture, drags, layers, Base,
   and projection. Replay every `accesskit::TreeUpdate` into an actual `accesskit_consumer::Tree`
   and assert live, reachable focus and valid subtree order. Check pool bounds separately for
   bound and parked slots. Bound mounted keys by the visible window, overscan, and pins with no
   duplicate keys, and total `VirtualRowPool::resident_slots()` by its configured capacity.
2. **Shared `arbitrary::Arbitrary` `UiOp` model.** Drive fast PR property tests and a long-running
   coverage fuzzer from one model of host writes and receipts, `.fret` reload and `PatchOp`
   apply/reject, virtual insert/remove/resize/focus, IME, pointer/gamepad/keyboard input, and
   removal storms. Shrink structured sequences and preserve the same failing oracle. Replay
   minimized cases in `fuzz/tests/corpus.rs`. Include Chinese IME preedit followed by virtual
   row reuse and overlay-anchor removal. A rejected patch preserves focus, draft, and semantics.
3. **Oracles after each operation.**
   - **Incremental layout cache equivalence.** After random SoA tree mutations, style updates,
     reloads, and viewport resizes, compare every node's incrementally computed `LayoutRect`
     against a clean-cache full Taffy layout pass (within floating-point epsilon) to prove zero
     missed dirty propagation or stale layout cache drift.
   - **Virtualization and scroll anchoring.** Visible row keys, order, and text match the model's
     visible slice; variable-height insertions, removals, and item resizes above the viewport
     preserve anchor visual offset without scroll jumps. A cancelled offscreen focus request
     never focuses a recycled slot. Test the container, active descendant, and inline editor as
     separate focus outcomes.
   - **Controlled edit.** Immediate ack settles to the canonical host value without an
     intermediate rebound. Late ack keeps the pending edit identifiable across frames and
     settles it only on a matching receipt. An `AwaitingReceipt` numeric editor can display the
     last accepted value while keeping the draft. Rejection restores or preserves the draft and
     reports its reason. Echoes of committed values stay deduplicated, external conflicts do
     not overwrite an active draft, and stale receipts cannot change a new session.
   - **Overlay and focus.** Anchor deletion retires the layer and recovers eligible focus.
     Clipping or detaching a live anchor follows `hide_when_detached` and is tested separately.
4. **CPU and GPU goldens.** Pin font bytes, locale, viewport, DPI, theme, data, and animation time.
   Compare exact CPU pixels on macOS, Linux, and Windows for layout, text, and themes, including
   RTL Grid, nested percentages with intrinsic sizing, mixed-font baselines, and CJK and
   Southeast Asian line breaking. Run GPU pixel and CPU/GPU parity tests on a dedicated adapter
   job that executes the tests and records the backend, adapter, and scene tolerance. Cover
   backdrop blur, masks, `SdfQuad`, custom materials, and interleaved passes. On failure, save
   expected, actual, and diff PNGs plus a side-by-side HTML report.

## Mandatory Acceptance Criteria

- `12a` passes the unchanged-topology boundedness, removal-storm, dual-root tick, nonzero-origin
  backdrop, texture replacement, popup fallback, and control state regressions. The cookbook
  recipe compiles and passes its headless lifecycle checks.
- `12b` passes AccessKit replay and the shared stateful oracles. Minimized corpus replay runs
  in CI in under 5 seconds without panics or mismatches. CPU and GPU golden jobs execute and
  publish the specified failure artifacts.
- Add no whole-tree production scans. Pass the
  [shared plan checks](README.md#shared-non-negotiable-invariants-every-plan), plus kits, fuzz,
  wasm32, and packaging smoke.
