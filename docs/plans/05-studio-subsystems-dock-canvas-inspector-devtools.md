# Plan 05: Specialized Hostless Studio Subsystems (`fret-dock`, `fret-canvas`, `fret-inspector`, `fret-devtools`)

- **Priority**: P1 (Parallelizable into 3 Independent Tracks after Plan `04a`)
- **Status**: Ready
- **Owning ADRs**: [ADR-0001](../adr/0001-hostless-topology-and-budgets.md), [ADR-0006](../adr/0006-headless-behaviors-widgets-and-reflection.md), [ADR-0013](../adr/0013-modular-layering-skin-agnostic-contracts-and-portable-core.md), [ADR-0014](../adr/0014-declarative-cascade-color-algebra-rendering-and-scoped-context.md)
- **Crates**: `crates/fret-dock`, `crates/fret-canvas`, `crates/fret-inspector`, `crates/fret-devtools` (all hostless, WASM-ready, zero `wgpu`/`winit`/`accesskit`, zero skin hardcoding; registered in `tools/check_boundaries.py`)

---

## Track A: `fret-dock` (Hostless Multi-Viewport Docking)
- **Prerequisite verification gate**: Before adding an external docking crate dependency (e.g. `dockspace`), explicitly verify its published crates.io version, public API, MSRV (vs Fret's workspace `rust-version`), license compatibility, and feature graph. Keep strictly **one** authoritative dock graph (never run two dock state machines side by side).
- **Responsibilities**:
  - Extract pure hostless docking logic out of `crates/fret-host/src/dock.rs` into `crates/fret-dock`.
  - Provide authoritative pane tree (`Split`, `Tabs`, `ContainedFloating`), active pane tracking, 5-way center + 4-way edge drop-guide targeting with hysteresis, non-interactive live drag preview ghost reconciliation (reusing one overlay across targets without remounting documents), fail-closed `PointerClearance`, deferred `ClosePlan`, versioned `WorkspaceLayout` / `DockspaceDocument` serialization with cold-start monitor clamping, and explicit native tear-out / dock-back presentation protocol for `fret-host`.
  - Publish active document pane context for [ADR-0014](../adr/0014-declarative-cascade-color-algebra-rendering-and-scoped-context.md) detached-utility-window fallback layers.
- **Verification**: Pass host-conformance scenarios (`L01`–`L08` center merge, N/S/E/W split, contained floating, native tear-out/dock-back, cancel/occlusion/rejection rollback, cold-start recovery) plus preservation of scroll, drafts, focus, and explicit IME handoff/settlement policy.

## Track B: `fret-canvas` (Hostless 2D Vector Painter, `ViewPanner`, Curve & Gradient)
- **Responsibilities** (depends only on `fret-render` + optional `fret-core`; zero `wgpu` / zero extra built-in `.wgsl` files):
  - **`Painter2D`**: Hostless immediate 2D vector/mesh command recorder (`Polyline`, `CubicBezier`, `Polygon`, `Grid`, `DashedStroke`, `Arc`, `Circle`) emitting vertex-pulled / `CustomMaterial` data or optional `Vello` scene commands.
  - **`ViewPanner`**: Reusable 2D viewport controller with bidirectional screen <-> data coordinate transforms, MMB or `Space+Drag` pan, cursor-centered wheel/pinch zoom, bounded adaptive `1/2/5 × 10^n` grid generation, snap-to-grid, and `F` fit-to-bounds; consumes input strictly inside its captured pane.
  - **1D Curve & Multi-Stop Gradient Editors**:
    - 1D Bezier curve interaction state (add/delete keys, linked vs broken in/out tangents, numeric coordinate editing, `Escape` cancel, 1 Undo transaction per gesture).
    - Multi-stop gradient ramp interaction state (stable stop IDs so dragging a stop past another never swaps the dragged handle, add/delete/sort, offset precision, interpolation mode selection, 1 Undo per gesture).
    - Scope stays strictly 1D curves + gradient ramps (no full node-graph engine or nonlinear timeline sequencer).

## Track C: `fret-inspector` & `fret-devtools` (Skin-Agnostic Editor Controllers)

### 1. `fret-inspector`
- **Purge all Studio hardcoding** (`crates/fret-widgets/src/property_inspector/selection/rows.rs`, `color.rs`, `asset.rs`):
  - Replace 400 lines of `writeln!` KDL generation (`use PropertyRow`, `use Vec3Row`, `.studio-inspector-*`, `"PROPERTY"`, `"VALUE"`) with **typed row view-models projected into `DataStore` + skin slot/part templates**.
  - Remove `"ColorPickerPopover"` / `"color-picker-hex"` hardcoding in `color.rs` -> bind strictly via explicit `ColorPickerParts` / `CustomTagSpec`.
  - Remove `"fret-ui-studio.asset.*"` hardcoding in `asset.rs` -> use neutral default action IDs overridable via `AssetPickerConfig`.
- **Pro Reflection Inspector Features**:
  - `Consensus<T>::{Same(T), Mixed, Unavailable(ReasonId)}` per field and per axis (`Same(Null)` is valid null, distinct from `Mixed` and `Unavailable`).
  - Pluggable **`TransactionSink`** trait (`apply(DocumentEdit) -> Result<EditReceipt, WriteRejection>`) decoupling `BuiltInspector` from mandatory `&mut EditHistory<T>` so host engines route edits directly into their unified Undo stack (keeping `EditHistory<T>` as an optional reusable helper).
  - **`InspectorPin::{FollowSelection, Pinned(TargetId)}`**: writes pinned `"target"` and `"document"` slots into the inspector pane's `CommandContext` (and masks foreign fallback if the pinned document closes!).
  - Persisted collapsible sections keyed by `(SchemaId, GroupId)` (surviving selection changes & hot-reload) + top property filter bar (temporarily expanding matching groups and restoring original fold state on clear).
  - Inline `Optional` presence toggle, inline `List` (`+`/`-`/reorder), and inline `Map` (insert/remove/rename key using a **stable `DraftId`** before commit to validate key type & duplicates without keying on volatile row index!).
  - 4-state **`KeyframeMark::{Unsupported, Unanimated, AnimatedUnkeyed, KeyedAtPlayhead}`** (with multi-select `Consensus<KeyframeMark>`) + distinct `Override` state (`Revert` restores inherited value, not default).
  - Custom field-widget override registry keyed by `FieldKind` / custom tag (`Angle`, `LayerMask`, `Curve1D`, `Gradient`).
- **HDR / OKHSL `ColorPicker`**:
  - Linear RGBA authoritative state separating normalized base RGB (`0..=1`) and **`2^EV` exposure intensity** (`ev` soft range `[-8, +8]`, step `0.1`; alpha independent of EV).
  - Support 2D SV + OKHSL planes (via `CustomMaterial` payload mode switch, `0` new built-in WGSL), hue bar, alpha checkerboard slider, keyboard numeric alternatives, Linear vs sRGB readout toggle, saved/recent swatches, SDR-preview hex warning (never overwriting HDR linear values on tab switch or close!), and hostless `Eyedropper` request/cancel hook.
- **`AssetCatalog` & `AssetPicker`**:
  - Shared `SelectionModel` (click, range, toggle, blank-space marquee), type compatibility validation, missing-reference preservation, and clean `fret-base::Combobox` / `TreeView` reuse.

### 2. `fret-devtools`
- **Zero-idle-cost on-demand observability**: subscribes only while open; zero steady-frame sampling when closed; never puts clocks or full event logs into `CoreFrameStats`; redacts `PathPrivacy::Secret`.
- **Purge hardcoded cyan KDL (`#17222b` / `#426788`)**: render via caller-supplied / theme-tokenized `.fret` skin following host Dark/Light/HC.
- **5 Diagnostic Views**:
  1. **Elements**: virtualized searchable node tree + box-model/clip/dirty/batch overlays + forced pseudo-states.
  2. **Cascade**: per-property winner/loser rules, `@layer`, specificity, source location, and token dereference chain.
  3. **Store & DAG**: live type-checked `DataStore` editor (showing `WriteRejection`, masking `Secret`) + `PathId` / `computed` dependency & reverse-subscriber graph + last invalidation cause.
  4. **Events**: bounded ring buffer of `InputEvent` / routing / `UiAction` / `EditPhase` / `UiCue` with pause, filter, and dropped count.
  5. **Perf**: caller-supplied per-stage CPU/GPU frame timing samples (e.g. last 240 frames) plotted via `fret-canvas` sparklines (gracefully showing unavailable when host supplies no timing source).

## Mandatory Acceptance Criteria
- **Zero skin hardcoding**: `grep` verifies zero `@fret-ui/studio`, `fret-ui-studio.`, `PropertyRow`, `Vec3Row`, `ColorPickerPopover`, `.studio-`, or `#426788` across `fret-dock`, `fret-canvas`, `fret-inspector`, and `fret-devtools`.
- **Independent minimal-skin replacement tests** pass for Inspector, ColorPicker, AssetPicker, Dock, and DevTools.
- End-to-end tests cover HDR `linear [2.0, 0.5, 0.25, 0.4]` round-trip, `Map` rename duplicate rejection via `DraftId`, `InspectorPin` across closed document, `Curve`/`Gradient` single-gesture Undo, and `L01`–`L08` dock conformance.
- All 4 mandatory checks + `wasm32-unknown-unknown` green.
