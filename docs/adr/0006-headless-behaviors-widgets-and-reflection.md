# ADR-0006: Headless Behavior Engines, ≤ 12 Widgets & `UiReflect`

- **Status**: Partially Superseded by [ADR-0013](./0013-modular-layering-skin-agnostic-contracts-and-portable-core.md) (monolithic widget crate & fixed primitive-count ceiling superseded; hostless headless behaviors & `UiReflect` remain active)
- **Date**: 2026-11-28
- **References**: `repo-ref/vercel-ui/packages/core/src/foundation/`, `repo-ref/nsh/crates/nsh-core/src/core/list.rs`

## Context

Shipping massive hardcoded design-system crates inside a UI framework core destroys compile latency and locks users into web-centric aesthetics. Game UIs and GPU editors instead need rock-solid orthogonal interaction primitives (gamepad spatial focus, overlays/popups, range selection, drag-scrubbing numeric inputs, 100k-row virtual trees, reflection inspectors) styled externally via `.fret` theme assets.

## Decision

### 1. Composable Pure-Rust Behavior Engines (`fret-core::behaviors`)
Borrowing `vercel-ui`'s `foundation/<job>/` decomposition (in pure Rust data structs, without closure graphs or DOM glue), factor reusable interaction logic into compact modules in `fret-core`:
- **`RovingFocus` + `SpatialNav` + `FocusRecovery`**: 1D list/tab roving focus, 2D geometric projection navigation for Gamepad D-Pad/stick, and deterministic focus restoration when a focused item or modal closes.
- **`SelectionModel`**: Single, multi, and Shift-range selection over external `RowKey`s (independent of pooled virtual row `NodeId`s).
- **`LayerStack` + `compute_placement`**: Nested overlay stack (popovers, menus, modals, persistent toasts) with light-dismissal, modal input shielding, and flip/shift anchor positioning (supporting 2D rects and virtual points).
- **`SpringSolver` & `TransitionTrack`**: Allocation-free analytic damped spring solver (`solve_spring`) and easing transitions over `NodeStyle` numeric/color channels.
- **`KeepLifecycle`**: Explicit `Keep | Release | Destroy` states so hidden dock tabs and off-screen HUD panels suspend overlay/event listeners while retaining internal state.
- **Zero-cost Observer / Snapshot Hook** (~200 LOC): Optional callback hook + `UiSnapshot` export for deterministic headless tests and AI/editor automation without a separate diagnostics crate.

### 2. Strictly ≤ 12 Orthogonal Primitives (`fret-widgets`)
`WidgetKind` is locked to 12 interactive primitives:
`Button`, `TextInput`, `ScrollView`, `DragNumber`, `Toggle`, `Dropdown`, `TreeView`, `Tabs`, `Viewport`, `Slider`, `SplitPane`, and `ScrollBar`.
- Mount `Box`, `Text`, and `Sprite` directly through `UiTree`. `ToastQueue` manages notification lifetime and live priority independently of its presentation.
- Register `WIDGET_TAGS` and track mount changes to attach these controllers to named `.fret` parts. `menu` shares the dropdown controller and `modal` composes `LayerStack`; neither increases the primitive count. Frame runtimes synchronize `DataStore` path revisions before layout. The store owns the committed value, while controllers own transient drafts and captures.
- Hosts that run layout directly call `Widgets::sync_layout` before input, paint, or accessibility projection. The hosted and headless frame entry points synchronize track and thumb geometry after layout.
- Visual themes and composite components (cards, badges, RPG health bars, editor chrome) are authored as **external `.fret` templates + style assets**, NOT hardcoded Rust design-system crates inside this repository.

### 3. Virtualization & Reflection Inspector (`fret-widgets`)
- **Virtualized Lists (`fret-widgets::virtual_list`)**: `VirtualAxis` finds the visible bands and sticky items. `NodePool` retains keyed rows across overlapping windows and retires recycled children. `ScrollBar` uses the same controller for a native scroll node or a virtual range.
- **Property Inspector (`fret-widgets::property_inspector`)**: `UiReflect` exposes recursive schemas, leaf paths, and collection operations. `BuiltInspector` presents shared labels and per-axis consensus over `InspectTargets`. Scrubs preserve relative values; typing writes absolute values. A cancel restores each object's baseline and a commit records one undo group.
- **Visual Inspector (`fret-widgets::devtools`)**: The visual inspector reads retained trees independently of property reflection. Layout, clip, invalidation, and renderer-provided batch overlays are opt-in.

## Consequences

- `fret-widgets` retains the 12-primitive cap and follows the advisory LOC target in ADR-0001.
- Vertical domain kits (Game UI Kit, Workbench/Node/Gizmo Kit) and styled themes live cleanly as external `.fret` asset packages or separate downstream crates.
