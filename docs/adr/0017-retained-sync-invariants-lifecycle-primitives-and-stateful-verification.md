# ADR-0017: Retained Multi-Structure Invariants, Kernel Lifecycle Primitives & Shrinkable Stateful Verification

- **Status**: Accepted
- **Date**: 2026-12-03
- **Builds On**: [ADR-0001](./0001-hostless-topology-and-budgets.md), [ADR-0002](./0002-three-tier-state-and-reactive-bindings.md), [ADR-0005](./0005-incremental-layout-text-ime-and-a11y.md), [ADR-0006](./0006-headless-behaviors-widgets-and-reflection.md), [ADR-0007](./0007-unified-input-focus-keymaps-and-dnd.md), [ADR-0010](./0010-performance-registries-and-non-goals.md)
- **References**: `crates/fret-core/src/removals.rs`, `crates/fret-core/src/layout/solve.rs`, `crates/fret-a11y/src/lib.rs`, `docs/plans/12-state-machine-hardening-fuzzing-and-escape-hatch-cookbook.md`

## Context

Retained SoA UI engines achieve zero-allocation steady frames and 100k-row virtualization by coordinating five stateful structures (`UiTree`, Taffy layout state, `DataStore`, AccessKit projections, and `VirtualRowPool`). Industry postmortems across Bevy UI, Godot, Slint, RecyclerView, and AccessKit consumers show that ad-hoc synchronization across these structures produces severe, hard-to-reproduce defects: mirrored layout-tree SlotMap panics, AccessKit orphan-node/dangling-focus crashes, recycled-slot ABA writes, stale-state hot reloads, and unbounded removal logs.

## Decision

### 1. Single Authoritative Tree & Direct Taffy Integration
- `UiTree` is the single structural source of truth. Layout delegates to Taffy by implementing `TraversePartialTree`, `LayoutPartialTree`, and `CacheTree` directly over `UiTree`'s SoA storage (`crates/fret-core/src/layout/solve.rs`). **Never maintain a mirrored `TaffyTree` or separate secondary node-ID map.**
- Frame phases execute strictly unidirectionally (Input -> Store/Reconcile -> Layout -> Paint -> Accessibility) with zero re-entrant structural mutation during Layout or Paint.

### 2. Four Converged Kernel Lifecycle Primitives
Eliminate ad-hoc per-control lifecycle bookkeeping by enforcing four shared primitives:
- **Bounded `RemovalCursor` + Mandatory `RemovalLagged` Recovery**: `UiTree::removal_cursor()` maintains a bounded ring (`MAX_REMOVALS = 4096`) to guarantee bounded memory over multi-hour sessions. Every downstream subscriber (`TextLayoutCache`, `BaseRuntime`, `fret-inspector`, `fret-devtools`, `fret-canvas`, `fret-a11y`, `fret-host`, `fret-table`, `fret-grid`) MUST handle `Err(RemovalLagged)` by pruning its caches via `retain(|id, _| tree.contains(id))`.
- **Unified `ControlledPort`**: Consolidate `draft -> emit -> settle`, `ChangeSource` tagging, and echo/single-frame-snap-back suppression into one shared `fret-base` primitive rather than duplicating flags per control.
- **ABA-Proof `NodePool` Recycle Generations & Offscreen Focus**: Every pooled slot increments a monotonic recycle generation on reassignment so stale drafts, dwell timers, and pending actions from the previous logical item cannot affect the new item. Programmatic focus of offscreen virtual items uses a two-phase protocol (record logical target key -> scroll to mount -> focus upon bind), while active focus/IME/draft rows stay pinned in KeepAlive slots.
- **Automatic Dead-Anchor Overlay Retirement**: `LayerStack` automatically parks/retires open overlays whose anchor node dies during reconcile or pre-layout and restores focus cleanly.

### 3. Pre-Emission `fret-a11y::FocusGuard` & Hot-Reload Default Refresh
- **`FocusGuard`**: Immediately before emitting any `accesskit::TreeUpdate`, `fret-a11y` verifies that `update.focus` points to a live node reachable from the emitted tree root (falling back to the nearest surviving focus container or `ROOT`), guarantees full-node attribute snapshots for every dirty node, marks parents dirty on child mutations, and preserves parent-before-child multi-subtree graft order.
- **Stale-State-Free Hot Reload**: Track each declared `.fret` `state`'s last compiled default. On hot-reload, if a live instance's value still equals the prior compiled default and the new default changed, refresh it cleanly to the new default while preserving user-modified runtime values. `fret-devtools` additionally exposes a one-click `Hard Reset State` action.

### 4. Production Zero-Scan Law & Shrinkable Stateful Oracle Verification
- **Zero production scans**: Production frames NEVER execute whole-tree validation scans (`AGENTS.md` Anti-Pattern #1).
- **Test/Fuzz-only invariant + semantic oracle suite**: Provide `FretTester::assert_surface_invariants()` checking acyclic topology, zero dead `NodeId`s across focus/capture/`LayerStack`/`BaseRuntime`/`AccessKit`, live `accesskit_consumer::Tree` replay of every emitted `TreeUpdate`, and bounded `NodePool` slot invariants.
- **Unified `arbitrary::Arbitrary` `UiOp` generator**: Share ONE `UiOp` sequence model across both fast PR shrinkable stateful property tests (automatically shrinking ~40-step failures into 3–4-step minimal reproducers) and long-running coverage fuzzers, coupled with lightweight semantic oracles (virtual visible slice parity, controlled write parity, overlay anchor/focus parity, and `> 4096` removal storms).

### 5. Runnable Escape-Hatch Cookbook
- Custom non-standard interactive controls (node graphs, timelines, custom brushes) use Fret's documented escape-hatch stack (`fret-canvas`, `SecondaryMap<NodeId, State>` + `RemovalCursor`, `MountDelta`, optional `CustomMaterial` / `RenderSlot`), backed by a compiled, CI-tested ~150-line recipe in `docs/custom-controls-cookbook.md`.

## Consequences

- Retained state-machine complexity stays encapsulated inside four mechanically verified primitives rather than leaking across every widget or host integration.
- Multi-structure desynchronization bugs (ABA writes, AccessKit panics, dangling anchors, stale hot-reload defaults) are caught deterministically with minimal shrunk reproducers before release.
