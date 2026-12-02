# ADR-0009: Extension Boundaries, Observability Spine, Macros & Ecosystem Governance

- **Status**: Partially Superseded by [ADR-0013](./0013-modular-layering-skin-agnostic-contracts-and-portable-core.md) (fixed crate-count & LOC caps superseded; extension seams, observability spine, zero-dep macros & 36-token contract remain active)
- **Date**: 2026-11-28
- **References**: `repo-ref/fret-v0/`, `repo-ref/flutter/packages/flutter_test/`, `repo-ref/zed/crates/gpui/src/test.rs`, `repo-ref/RmlUi/`, `repo-ref/godot/scene/`, `repo-ref/bevy/crates/{bevy_ui,bevy_picking}`, `repo-ref/virtual/`, `repo-ref/nara/`, `repo-ref/dioxus/`, `repo-ref/slint/`, `repo-ref/egui/`, `repo-ref/gpui-component/`, `repo-ref/tailwindcss/`

## Context

Heavy-UI games and professional 3D engine editors demand extensible VFX (UI particles, Spine2D/Live2D, custom WGSL blend modes), RenderTextures and multiple 3D/XR coordinate spaces, rich virtualized data views (2D grids, TreeTables, sticky headers, reverse chat logs), third-party widgets, crystal-clear game-engine click arbitration, Flutter-grade automated testing, ergonomic Rust macros, and a healthy external ecosystem — without inflating Fret's seven core crates or repeating monolithic diagnostics/component bloat.

## Decision

### 1. Visual & Spatial Extension Boundaries (Particles, Spine2D, RenderTexture, Multi-Space)
- **Single-Pass Z-Interleaved VFX & Vertex-Pulled Meshes (`CustomMaterial`)**:
  - `DrawCmd::CustomMaterial` adds one POD field: `vertex_count: u32` (default `4`).
  - Callers supply `wgpu::RenderPipeline` per `PassTargetKey` with any `wgpu::BlendState` (**Additive**, **Multiply**, **Screen**, **Subtractive**) + optional storage or atlas bindings in groups 1–3 via `MaterialDesc`.
  - When `vertex_count == 4` and `batchable == true`, `BoundsTree` batches identical `MaterialId`s into 1 draw call (thousands of Bezier wires, radial cooldowns, chart bars).
  - When `vertex_count != 4` (e.g., `6 * active_particles` or `spine_vertex_count`), the caller’s vertex shader pulls GPU-simulated particles or Spine2D vertices using `vertex_index`. Fret supplies the transform, instances, and clip chains in group 0 and preserves UI paint order in 2D and `WorldSpace3D`.
- **Bidirectional RenderTexture & Pre-Pass Extensions (`ExternalTexture` + `UiSurface::Offscreen`)**:
  - **Engine/Third-Party → UI**: 3D character/weapon previews, multi-pass Bloom/blur/refraction, complex multi-slot Spine2D/Live2D/Rive, video frames, and `vello_gpu` vector layers render on `&mut CommandEncoder` before the UI pass and inject zero-copy via `update_external_texture(id, ExternalTextureDesc)`.
  - **UI → Engine/Curved 3D Meshes**: `UiSurface::Offscreen` renders any `UiTree` onto a caller RenderTexture (mapped onto curved cockpit glass, CRT screens, or holographic materials); callers raycast their 3D mesh UV `(u, v) -> (u * width, v * height)` and feed standard `InputEvent` (`PointerId::Ray`) into Fret.
- **All Spatial Modes Covered by 3 `UiSurface` Primitives** (zero enum bloat):
  - `ScreenOverlay` (HUD & screen-anchored world markers/nameplates);
  - `WorldSpace3D` supports diegetic panels, tilted HUDs, caller-computed billboards, and stereo or split-screen draws. Prepare one state and call `render_with_projection(&state, &mut ui_pass, projection)` for each camera.
  - `Offscreen` (arbitrary RenderTexture & curved 3D mesh projections).
- **Explicit Prohibitions**: No `DrawCmd::CustomMesh` vertex-buffer cache and no closures inside `DrawList`.

### 2. Composable Virtualization & Third-Party Widget Protocol
- **Composable Virtualization Core (`fret-widgets::virtual_list`)**:
  - Factor virtualization into pure-math `VirtualAxis` (`SizeModel::Uniform` `O(1)` + `SizeModel::Variable(SegmentTree<f64>)` non-subtractive monotonic `O(log N)` point-resize/prefix/lookup, `lanes`, `sticky_headers` push-off planner, `pinned_indices`, `ScrollAnchor::End` + same-frame resize/prepend `scroll_delta` compensation) + keyed `NodePool<K>` (preserving surviving `NodeId`s across scrolls).
  - Unifies 100k `VirtualList`, 2D Virtual Grids (inventory/asset thumbnails), Multi-Column `TreeTable`s, Sticky Section Headers, and Reverse-Anchor Chat/Log Consoles without duplicating pooling logic.
- **Third-Party Widget Extension Protocol (Zero `WidgetKind` Bloat)**:
  - `MountedBlueprint` exposes `take_delta(&mut store) -> MountDelta { spawned, props_changed, removed, sessions_reset }`, `tag(id)`, `active_prop(&store, id, prop)`, and `CustomTagSpec` validation. Attach Rust children inside registered tags or `host_slot` containers. [ADR-0003](./0003-fret-kdl-grammar-and-hot-reload.md)
  - `UiSurfaceRuntime::flush_with_mount_deltas` shares each drained delta with built-in widgets and caller-owned controllers before layout. Table and grid controllers consume that same delta and reuse the tree's selection and virtualization primitives.
  - **State and lifecycle**. External kits store durable state in `DataStore` (`PathOrigin::Local` + `MountId`) or `RowKey`-keyed models, and keep transient interaction state in a controller indexed by `NodeId` within its tree. Drop removed entries and cancel `sessions_reset` entries before rebinding properties. Compatible keyed nodes preserve sessions through compiler-free in-place hot-reload.
  - **Input and accessibility**. Dispatch input once and route the event and `InputResponse` to controllers that own its target, focused node, or captured pointer. A controller can acquire capture on the same `PointerDown`. Apply the latest `take_pointer_lock_request` after controllers run. Forward cancel and window-focus loss to the controller that held the gesture. Controllers emit `UiAction` with edit phases, emit cues separately, and publish `SemanticsNode`. The host projects accessibility requests to `SemanticActionRequest { target, action, numeric }` and gives `HostApp::handle_semantic_action` first claim over widget requests.
  - **Paint and cursor**. `CustomTagSpec` may seed kind, focusability and semantics without retaining controllers. `SurfaceFrame` borrows a `PaintOverlay` after layout for ordered post-children paint. `cursor_icon_with` borrows an optional `CursorResolver` and queries it with node-local coordinates after input or synthetic hover reconciliation. The native `HostApp` provides both hooks. External controllers can call `request_anim_frame(node)` to coalesce paint-only redraws independently of retained animation tracks.
  - **Verification bar**. The independent DragNumber and CurveEditor tests exercise capture, cancellation, numeric semantics, in-place reload, and custom material extraction through public APIs with `fret-widgets` disabled. A separate composition test runs the external controller alongside `fret-table` and built-in `Widgets` in one tree. [External widget tests](../../kits/fret-test/tests/external_widget.rs)

### 3. Fret vs Game-Engine Click & Input Responsibility Contract
- `WorldUiQuad::pick` returns `Option<WorldUiHit { x, y, distance, front_facing }>` so `WorldSpace3D` panels compete by ray parameter `t` against 3D scene walls and meshes.
- **Canonical 4-Stage Engine Loop**: (1) `Route Input` (`LockOwner` → `EngineCapture` → `wants_keyboard()` / IME gate → Fret 2D HUD → 3D Gizmos → depth-sorted `min(t_world_ui, t_3d_mesh)`) → (2) `Drain` (`drain_actions()` into ECS events + `UndoCoalescer`; `drain_cues()` into audio/haptics) → (3) `Gameplay/ECS Step` → (4) `Sync & Render`.
- **Conflict Guardrails**:
  - Single engine-owned `LockOwner` (`None | EngineFpsLook | EngineCameraOrbit | FretWidget`) arbitrates OS pointer lock.
  - Entering `wants_keyboard()` flushes held gameplay keys and still forwards raw `KeyUp` to the engine so movement keys never stick.
  - Active `EngineCapture` (gizmo drag / camera orbit / held fire) sends one `InputEvent::PointerCancel` to Fret and owns the pointer until release; RMB on a 3D viewport uses a 4px motion deadzone to disambiguate orbit vs Fret context menu.

### 4. Lightweight Observability Spine (~270 LOC Core) & External Flutter-Grade `fret-test`
- **Core Hooks Only (Zero Telemetry Mega-Crate, Zero Release Overhead)**:
  - `fret-core::observe` (~220 LOC): `InvalidationCause`, flat `Copy` `CoreFrameStats` (structural counters + `semantics_fingerprint` & `draw_list_fingerprint` stale-paint detector; zero `Instant::now()`), per-tree opt-in `UiObserver`, and `UiTree::snapshot(SnapshotMode)`.
  - The tree snapshots its counters before invoking `UiObserver`. Observers implement `Send + Sync` and may reenter frame reporting.
  - `fret-wgpu`: `FrameStats::batch_breaks: BatchBreakCounts` (`PipelineKind | TextureOrAtlasPage | OverlapOrder | TransformChange | Barrier | HardwareScissor`), atlas/upload byte counters, optional `prepare_with_trace`, and `external_texture_count()`.
- **External `[dev-dependencies]` `fret-test` Crate**:
  - Deterministic virtual clock (`pump(dt)`, `pump_until_settled()`), composable semantic/key `Finder`, Flutter-style `warn_if_missed` hit-test verified clicks/drags, multi-device drivers (IME, gamepad, 3D ray, hot-reload), optional `ddmin` repro shrinker, and a **4-level assertion pyramid**: (L1) semantics/a11y/stale-paint invariants, (L2) actions/Undo/cue isolation, (L3) deterministic CI counter/allocation/batch-break budgets, (L4) headless `wgpu` offscreen golden PNG diffing.
  - L1–L3 run without a renderer by default. Enable `golden` for L4 and run it with a native offscreen adapter.

### 5. Macro Strategy & Ecosystem Governance
- **Macros**:
  - **Include** zero-dep `macro_rules!` (`fret_paths!`, `fret_actions!`, `fret_schema!`, ~150 LOC) in `fret-data`.
  - **Forbid** `rsx!`/inline UI-tree proc-macros and forbid direct `syn`/`quote`/`proc-macro2` dependencies in all seven core crates (mechanically enforced in `tools/check_boundaries.py`).
  - **External opt-in crates**: `fret-derive` (`#[derive(UiReflect)]`) and manifest-only `fret-bindgen` (emits `PathKey<T>`/`ActionId` handles from `UiBlueprint::extract_manifest()` and preserves compiler-free in-place hot-reload).
- **Canonical 36-Token Semantic Contract** (in `PathOrigin::Token`):
  - `surface.{base, raised, elevated, overlay, input}`, `text.{primary, secondary, muted, disabled, on-accent}`, `accent.{primary, hover, active, subtle}`, `border.{subtle, default, strong, focus}`, `status.{info, success, warning, danger}`, `space.{xs, sm, md, lg, xl}`, `radius.{sm, md, lg, pill}`, `font.{ui, mono, size-sm, size-md, size-lg}`.
- **Package Namespacing**: `@<pkg>/<rel-path>` `AssetUri`s (preserving `:` rejection), `<pkg>.<action>` action names, and string-interned `WgpuUiRenderer::register_material("@pkg/name", desc) -> MaterialId`.
- **Pragmatic Versioning Policy**:
  - Follow mature Rust UI monorepo practice (`egui`, `iced`, `slint`, `bevy`): keep **lockstep workspace versioning throughout `0.x`** (`0.2`, `0.3`, ...) for frictionless user adoption and single-matrix testing.
  - The boundary checks keep the GPU backend, hostless AccessKit projection, and native windowing in `fret-wgpu`, `fret-a11y`, and `fret-host`, respectively. Their releases can be decoupled from a `1.0` core anchor (`fret-render`, `fret-core`, and `fret-data`).

## Consequences

- Heavy game VFX (10k UI particles, Spine2D, RenderTextures, curved/VR spaces), complex virtualized tables/grids, third-party kits, and Flutter-grade CI testing all plug cleanly into Fret without adding core crates, breaking LOC/WGSL caps, or reviving diagnostic bloat.
