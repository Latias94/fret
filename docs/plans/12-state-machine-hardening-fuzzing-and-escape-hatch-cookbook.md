# Plan 12: Retained State-Machine Hardening, Stateful Oracle Fuzzing & Custom Control Cookbook

- **Priority**: P1 (Follows Plan 10 single-runtime convergence; parallelizable alongside Plan 11)
- **Status**: Ready
- **Owning ADRs**: [ADR-0002](../adr/0002-three-tier-state-and-reactive-bindings.md), [ADR-0005](../adr/0005-incremental-layout-text-ime-and-a11y.md), [ADR-0006](../adr/0006-headless-behaviors-widgets-and-reflection.md), [ADR-0007](../adr/0007-unified-input-focus-keymaps-and-dnd.md), [ADR-0010](../adr/0010-performance-registries-and-non-goals.md)
- **Crates & Paths**: `crates/fret-core`, `crates/fret-base`, `crates/fret-inspector`, `crates/fret-devtools`, `crates/fret-canvas`, `crates/fret-a11y`, `crates/fret-host`, `kits/fret-test`, `fuzz/`, `docs/custom-controls-cookbook.md`

---

## Goal

Make Fret's retained SoA state-machine complexity **mechanically verified and structurally un-leakable** instead of relying on programmer discipline, while lowering the first-30-minutes barrier for building custom non-standard interactive controls (node graphs, timelines, custom brushes) via a runnable, CI-verified Cookbook.

---

## 1. Unified Kernel Lifecycle Primitives (Eliminate Per-Control Reinvention)

1. **`UiTree::removal_cursor()` `RemovalLagged` Audit & Storm Recovery**:
   - `crates/fret-core/src/removals.rs` already caps unread history at `MAX_REMOVALS = 4096` and returns `Err(RemovalLagged)` when a slow subscriber falls behind.
   - Audit **every** downstream subscriber (`fret-core::text::cache`, `fret-base`, `fret-inspector`, `fret-devtools`, `fret-canvas`, `fret-a11y`, `fret-host`, `kits/fret-table`, `kits/fret-grid`) so **100% of them handle `Err(RemovalLagged)` with a full `retain(|id, _| tree.contains(id))` prune** (never swallowing lag errors or retaining dead `NodeId`s).
   - Add dedicated `> 4096` batch-removal storm tests proving bounded memory and zero stale entries across every subscriber.
2. **Unified `ControlledPort` Primitive (`crates/fret-base`)**:
   - Consolidate controlled/uncontrolled `draft -> emit -> settle`, `ChangeSource` tagging, and single-frame snap-back / echo deduplication into ONE shared `ControlledPort<T>` state helper inside `fret-base`, eliminating ad-hoc per-control flags across sliders, toggles, drag numbers, selects, and text fields.
3. **ABA-Proof `NodePool` Generation Guard (`crates/fret-base`)**:
   - Ensure `NodePool` / `VirtualRowPool` tracks a monotonic per-slot recycle generation whenever a pooled slot is reassigned to a new logical item index, automatically invalidating any stale inline text-edit draft, delayed dwell timer, or pending drag/focus state attached to the previous logical item.
4. **Automatic Dead-Anchor Overlay Retirement (`crates/fret-core`)**:
   - Guarantee `LayerStack` automatically retires/parks any open overlay whose anchor node is removed or detached during reconcile or pre-layout, restoring focus cleanly without relying on individual popover/menu/dialog controllers to remember to close themselves.
5. **Pre-Emission `fret-a11y::FocusGuard` & Full-Reachability Gate (`crates/fret-a11y`)**:
   - Add a final pre-emission `FocusGuard` right before emitting any `accesskit::TreeUpdate`: verify `focus` resolves to a live node reachable from the emitted tree root (falling back to the nearest surviving focus container or `ROOT` otherwise), and ensure child mutations always mark the parent dirty while preserving parent-before-child multi-subtree graft order.
6. **Stale-State-Free Hot Reload & DevTools `Hard Reset State` (`crates/fret-data`, `crates/fret-devtools`)**:
   - Track each declared `.fret` `state`'s last compiled default value: on hot-reload, if the live value still equals the previous compiled default and the new default changed, refresh it cleanly to the new default (solving the Slint `#8369` stale-state trap without wiping user-edited state!).
   - Add an explicit one-click **`Hard Reset State`** command/action in `fret-devtools` to reset all UI-local state back to freshly mounted defaults on demand.
7. **Two-Phase Offscreen Focus Protocol & Hidden-Subtree Lazy Evaluation Evaluation (`crates/fret-base`, `crates/fret-data`)**:
   - Ensure virtualized lists/trees support two-phase programmatic focus of unmounted offscreen items (`focus_item(key)` -> scroll target into window -> focus immediately once slot mounts/binds).
   - Evaluate & implement (only if zero regression to `authored_tree_heap` and warmed `B1`/`B3` zero-alloc invariants) lazy pull-on-reveal skipping for bindings owned exclusively by hidden (`display: none` / collapsed / inactive tab) subtrees so off-screen panels do not spin dirty expressions unnecessarily.

---

## 2. Shrinkable Stateful Property Testing, Oracle Fuzzer & Dual-Tier Golden Gate (`kits/fret-test`, `fuzz/`)

> **Hard Production Boundary**: Never run whole-tree validation scans during production layout, input, or paint frames (`AGENTS.md` Anti-Pattern #1). All invariant checks live strictly behind `FretTester` / test helpers / `fuzz/`.

1. **`FretTester::assert_surface_invariants()` + Live `accesskit_consumer::Tree` Replay (`kits/fret-test`)**:
   - Single comprehensive verifier checking across `UiTree` + `MountedBlueprint` + `BaseRuntime` + `AccessKit`:
     - Tree parent/child/sibling links are acyclic and contain zero dead `NodeId`s.
     - `UiTree` and `Taffy` layout state remain strictly synchronized (already directly implemented via `LayoutPartialTree` / `CacheTree` on `UiTree` with zero mirrored `TaffyTree`).
     - Focus, pointer capture, active drag state, `LayerStack`, `BaseRuntime`, and `AccessKit` projection contain **zero removed/dangling `NodeId`s** and never trap focus inside a parked or hidden layer.
     - Replay every emitted `accesskit::TreeUpdate` into a real `accesskit_consumer::Tree` inside test/fuzz runs to mechanically rule out orphan-node or dangling-focus panics.
     - `NodePool` / `VirtualRowPool` resident slot count stays strictly within `visible + 2 * overscan + pinned` bounds with zero duplicate logical-index mounts.
2. **Unified `arbitrary::Arbitrary` `UiOp` Model: Shrinkable Stateful Property Tests + Coverage Fuzzer (`fuzz/`, `kits/fret-test`)**:
   - Model structured UI operations (`enum UiOp`: host `DataStore` write, controlled host ack/reject, live `.fret` hot-reload adding/removing/reordering keyed nodes or changing defaults or deleting overlay anchors, virtual scroll/insert/remove/resize/offscreen-focus, inline rename, pointer press/move/drag/release, wheel, keyboard Tab/arrows/Escape, and `> 4096` removal storms) using ONE shared `arbitrary::Arbitrary` type.
   - Drive BOTH:
     - **Fast PR shrinkable stateful property tests** (automatically shrinking a 40-step failure down to a minimal 3–4 step reproducer), AND
     - **Long-running coverage-guided fuzz target** in `fuzz/` (plus deterministic shrunk regressions in `fuzz/tests/corpus.rs`).
   - After every `UiOp`, run BOTH `assert_surface_invariants()` (with live `accesskit_consumer::Tree` replay) AND lightweight **Semantic Oracles**:
     - **Virtualization slice oracle**: mounted visible rows in `VirtualRowPool` / `TreeView` match the authoritative logical data slice `[start..end]` in order with matching text/key labels (catches ABA stale text and off-by-one drift!).
     - **Controlled port oracle**: after host commit or rejection, displayed control state matches the authoritative host model with zero 1-frame snap-back.
     - **Overlay & focus oracle**: deleting an active overlay's anchor removes the layer cleanly and never leaves focus on a dead or hidden node.
3. **Drift-Resistant Dual-Tier Golden Pipeline & Side-by-Side HTML Diff Gallery (`kits/fret-test`, `kits/fret-ui-assets`)**:
   - Anchor cross-platform PR layout/text/theme golden regressions on 100% deterministic **`fret-cpu` software rasterization** (zero cross-OS/driver antialiasing drift across macOS/Linux/Windows).
   - Focus **Metal/wgpu goldens** on GPU shader paths (`SdfQuad`, shadows, `BackdropBlur`, `DstIn`, `CustomMaterial`) with perceptual tolerance controls, and emit a self-contained **side-by-side HTML diff gallery** whenever a golden mismatch occurs so visual review and blessing take seconds.

---

## 3. Runnable Custom Interactive Control Cookbook (`docs/custom-controls-cookbook.md` + Tested Example)

Lower the "first 30 minutes" ramp for non-standard interactive controls:
1. Write a concise, practical **Custom Interactive Control Cookbook** (`docs/custom-controls-cookbook.md`, linked from `docs/architecture.md` and `llms.txt`) walking through Fret's canonical escape-hatch stack:
   - Custom vector drawing & hit-testing via `fret-canvas` (and when to graduate to `CustomMaterial` or `RenderSlot`),
   - External per-node transient state in `SecondaryMap<NodeId, MyState>` cleaned up via `UiTree::removal_cursor()` (with `RemovalLagged` `retain` fallback),
   - Incremental mount/reload synchronization via `MountDelta`,
   - Single-source-of-truth host `Document` updates via `UiAction` + `EditPhase` Undo transactions.
2. Ship a **real, compiled, CI-tested ~150-line interactive mini Node Graph (or Keyframe Timeline) recipe** (in `crates/fret-canvas/tests/` or `examples/`) verifying pointer drag, node connection/keyframe edit, zoom/pan, hot-reload state preservation, and clean retirement on unmount.

---

## Mandatory Acceptance Criteria

- Every `RemovalCursor` subscriber across the workspace handles `Err(RemovalLagged)` with full `retain` pruning and passes `> 4096` removal-storm tests.
- `fret-a11y::FocusGuard` prevents dangling focus & orphan panics, verified via live `accesskit_consumer::Tree` replay inside stateful tests.
- Hot-reload refreshes unedited `state` defaults when the compiled default changes while preserving user-modified state, and `fret-devtools` exposes `Hard Reset State`.
- `ControlledPort`, ABA-guarded `NodePool` recycle generations, and two-phase offscreen `focus_item(key)` are verified with targeted unit tests (including mid-drag/mid-edit recycle and host-reject settle).
- `FretTester::assert_surface_invariants()` + unified `Arbitrary` `UiOp` shrinkable stateful property tests + fuzz corpus regression test pass in CI (`fuzz --test corpus` runs cleanly in `< 5s` with zero panics or oracle mismatches).
- Dual-tier golden pipeline supports deterministic `fret-cpu` cross-platform goldens alongside GPU shader goldens and emits a side-by-side HTML diff report on failure.
- The ~150-line Custom Interactive Control Cookbook recipe compiles, passes headless interaction + hot-reload tests, and is indexed in `docs/custom-controls-cookbook.md` and `llms.txt`.
- Zero whole-tree validation scans added to production frame paths; all 4 mandatory workspace checks + `kits` + `fuzz` + `wasm32` + packaging smoke pass 100%.
