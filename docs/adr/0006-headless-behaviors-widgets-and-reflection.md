# ADR-0006: Headless Behavior Engines, Pooled Virtualization & `UiReflect`

- **Status**: Accepted
- **Date**: 2026-11-28
- **References**: `repo-ref/vercel-ui/packages/core/src/foundation/`, `repo-ref/nsh/crates/nsh-core/src/core/list.rs`

## Context

Shipping hardcoded design-system crates inside a UI framework core hurts compile latency and locks downstream products into one aesthetic. Game HUDs, native desktop apps, and 3D/DCC editors instead need orthogonal headless interaction engines, pooled virtualization, and reflection-driven inspection styled externally via `.fret` assets.

## Decision

### 1. Composable Pure-Rust Behavior Engines (`fret-core::behaviors`)
Factor cross-cutting interaction mechanisms into compact, closure-free Rust data modules inside `fret-core`:
- **`RovingFocus` + `SpatialNav` + `FocusRecovery`**: 1D list/tab roving focus, 2D geometric projection navigation for Gamepad D-Pad/stick, and deterministic focus restoration when a focused item or modal closes.
- **`SelectionModel`**: Single, multi, and Shift-range selection over external `RowKey`s (independent of pooled virtual row `NodeId`s).
- **`LayerStack` + `compute_placement`**: Nested overlay stack (popovers, menus, modals, persistent toasts) with atomic dismissal, modal input shielding, and anchor positioning (`side`, `align`, arrow geometry, and available bounds).
- **`SpringState::advance` & `TransitionTrack`**: Allocation-free physical spring integration and easing transitions over `NodeStyle` numeric, color, and custom-material channels.
- **`KeepLifecycle`**: Explicit `Keep | Release | Destroy` states so hidden tabs and off-screen panels suspend listeners while preserving internal state.

### 2. Orthogonal Headless Primitives & Admission Discipline
- Universal unstyled interaction state machines (toggles, selection/combobox, numeric scrubbers, ranges, disclosures, tabs, menus, toolbars, overlays, toast queues, trees, splitters) live in `fret-base` ([ADR-0013](./0013-modular-layering-skin-agnostic-contracts-and-portable-core.md)).
- A primitive belongs in the shared headless layer only when deleting it would force multiple product verticals (App, Studio, Game HUD) to re-implement stateful keyboard, pointer, focus, transaction, or accessibility policy; pure visual composition belongs strictly in `.fret` templates.
- `CONTROL_TAGS` defines the canonical tag, parts, and ports for each control. `BaseRuntime` attaches controllers to authored `.fret` trees and synchronizes committed state from `DataStore` while owning transient drafts and captures. The built-in `scroll_view` delegates scrolling to `UiTree`.

### 3. Persistent Pooled Virtualization & Row Identity Retirement
- **`VirtualAxis` & Row Pooling**: Factor virtualization into pure-math `VirtualAxis` (`SizeModel::Uniform` `O(1)` and non-subtractive monotonic `SizeModel::Variable(SegmentTree<f64>)` `O(log N)`, lanes, sticky headers, pinned indices, end-anchor compensation) paired with persistent keyed row pools.
- **`VirtualRowPool` for authored rows.** `TreeView` and `LogConsole` reuse retained template sub-mounts and fixed local `PathId`s across scrolling. The logical `RowKey` is independent of the slot. Rebinding a slot from row A to row B atomically:
  1. Retires active input captures, drafts, drags, command snapshots, and `active_descendant` targeting row A;
  2. Revokes row A's semantic mapping and rotates external AccessKit `AccessId`s before publishing row B;
  3. Advances the slot `generation` so a `SlotToken` captured for row A cannot authorize work on row B.
- **`NodePool` for table and grid.** `fret-table` and `fret-grid` reuse retained nodes by their logical keys. Recycling retires subtree interactions and rotates semantic IDs. The kits populate node data directly, while `VirtualRowPool` rebinds template-local paths.

### 4. Reflection-Driven Property Inspection (`UiReflect`)
- `UiReflect` exposes recursive schemas (`Optional`, `List`, `Map`, `Record`), leaf/channel paths, field metadata, and structured write rejection without forcing full-object clones per frame.
- `fret-inspector` computes per-field and per-axis consensus (`Same`, `Mixed`, `Unavailable`), supports relative-delta drags vs absolute text entry, preserves drafts on rejection, and routes committed edits through caller-owned document history / transaction sinks by stable target ID rather than current selection.

## Consequences

- Headless primitives, virtualization, and reflection inspection remain 100% hostless, closure-free, and skin-agnostic.
- Styled `.fret` registries and domain-specific editor suites evolve independently without inflating core crates.
