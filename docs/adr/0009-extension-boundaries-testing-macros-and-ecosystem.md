# ADR-0009: Extension Boundaries, Observability Spine, Macros & Ecosystem Governance

- **Status**: Accepted
- **Date**: 2026-11-28
- **References**: `repo-ref/flutter/packages/flutter_test/`, `repo-ref/zed/crates/gpui/src/test.rs`, `repo-ref/RmlUi/`, `repo-ref/godot/scene/`, `repo-ref/bevy/crates/{bevy_ui,bevy_picking}`, `repo-ref/nara/`, `repo-ref/egui/`

## Context

Heavy-UI games and 3D engine editors need extensible VFX (UI particles, Spine2D/Live2D, custom WGSL blend modes), RenderTextures across 3D/XR spaces, external data-view kits, unambiguous engine click arbitration, deterministic offscreen testing, ergonomic macros, and a stable design-token ABI — without bloating hostless core crates or creating monolithic diagnostics crates.

## Decision

### 1. Visual & Spatial Extension Boundaries (Particles, Spine2D, RenderTexture, Multi-Space)
- **Single-pass Z-interleaved VFX & vertex-pulled meshes (`CustomMaterial`)**:
  - `DrawCmd::CustomMaterial` carries `vertex_count: u32` (default `4`). Callers register `wgpu::RenderPipeline` per `PassTargetKey` with custom blend states and bind groups `@group(1..=3)`.
  - Batchable 4-vertex instances coalesce via `BoundsTree`; vertex-pulled draws (`vertex_count != 4`) pull GPU particles or Spine2D geometry via `vertex_index` while preserving Fret's transforms, clips, and paint order.
- **Bidirectional RenderTexture seams (`ExternalTexture` + `UiSurface::Offscreen`)**:
  - **Engine -> UI**: 3D previews, multi-pass post-processing, Spine/Live2D/Rive, video frames, and Vello layers inject zero-copy via `update_external_texture`.
  - **UI -> Engine**: `UiSurface::Offscreen` renders any `UiTree` onto a caller RenderTexture for curved/VR/holographic surfaces; callers feed raycasted UV coordinates as `PointerId::Ray`.
- **Three orthogonal `UiSurface` modes**: `ScreenOverlay`, `WorldSpace3D` (supporting multi-camera/stereo draws from one prepared state), and `Offscreen`.
- **Explicit bans**: No `DrawCmd::CustomMesh` vertex-buffer cache and no closures inside `DrawList`.

### 2. External Widget Extension Protocol
- `MountedBlueprint` exposes `take_delta(&mut store) -> MountDelta { spawned, props_changed, removed, sessions_reset }`, `tag(id)`, `active_prop(&store, id, prop)`, and `CustomTagSpec` validation. `UiSurfaceRuntime::flush_with_mount_deltas` shares drained deltas across built-in and caller-owned controllers before layout.
- External controllers keep durable state in `DataStore` (`PathOrigin::Local` + `MountId`) or `RowKey`-keyed models and transient interaction state indexed by `NodeId`, dropping removed entries and cancelling `sessions_reset` entries before rebinding.
- `PaintOverlay` (post-children paint hook), `CursorResolver` (coordinate-dependent cursor query), and `request_anim_frame(node)` allow external canvas/table/grid kits to integrate seamlessly through public hostless APIs.

### 3. Engine Click & Input Arbitration Boundary
- `WorldUiQuad::pick` returns `Option<WorldUiHit { x, y, distance, front_facing }>` so `WorldSpace3D` panels compete by ray distance `t` against 3D scene geometry.
- **Canonical 4-stage engine loop**: (1) Route input (`LockOwner` -> `EngineCapture` -> `wants_keyboard()` / IME gate -> 2D HUD -> 3D gizmos -> depth-sorted `min(t_world_ui, t_3d_mesh)`) -> (2) Drain (`drain_actions()` into ECS/Undo; `drain_cues()` into audio/haptics) -> (3) Gameplay/ECS step -> (4) Sync & Render.
- **Conflict guardrails**: While `fret-core` owns pointer capture and lock requests ([ADR-0007](./0007-unified-input-focus-keymaps-and-dnd.md)), a single host/engine arbiter resolves OS pointer-lock ownership across FPS camera modes and UI widgets; entering `wants_keyboard()` flushes held gameplay keys while forwarding raw `KeyUp` so movement never sticks; active `EngineCapture` sends one `PointerCancel` to Fret and owns the pointer until release.

### 4. Lightweight Observability Spine & External `fret-test`
- **Core hooks only (zero release overhead when unused)**:
  - `fret-core::observe`: `InvalidationCause`, flat `Copy` `CoreFrameStats` (structural counters + `semantics_fingerprint` and `draw_list_fingerprint` stale-paint detector; zero `Instant::now()`), per-tree opt-in `Arc<dyn UiObserver>` (`Send + Sync`, snapshotted counters before callback), and `UiTree::snapshot(SnapshotMode)` (automatically redacting `SECRET` and filtering `DEBUG_OVERLAY` / `AGENT_HIDDEN`).
  - `fret-wgpu`: `FrameStats::batch_breaks: BatchBreakCounts` (`PipelineKind | TextureOrAtlasPage | OverlapOrder | TransformChange | Barrier | HardwareScissor`), atlas/upload byte counters, optional `prepare_with_trace`, and `external_texture_count()`.
- **External `[dev-dependencies]` `fret-test`**: Deterministic virtual clock (`pump(dt)`, `pump_until_settled()`), semantic/key `Finder`, hit-test verified drivers, optional `ddmin` repro shrinker, and a 4-level assertion pyramid: (L1) semantics/a11y/stale-paint invariants, (L2) actions/Undo/cue isolation, (L3) deterministic work-count/allocation/batch-break budgets, (L4) opt-in headless `wgpu` golden PNG diffing.

### 5. Macro Strategy & Ecosystem Governance
- **Macros**: Provide zero-dep `macro_rules!` (`fret_paths!`, `fret_actions!`, `fret_schema!`) in `fret-data`. Forbid `rsx!`/inline UI-tree proc-macros and direct `syn`/`quote`/`proc-macro2` dependencies in runtime workspace crates. Provide opt-in external crates for `#[derive(UiReflect)]` (`fret-derive`) and manifest-only typed handle codegen (`fret-bindgen`), preserving compiler-free hot-reload.
- **Canonical 36-Token Semantic Contract** (`PathOrigin::Token`):
  - `surface.{base, raised, elevated, overlay, input}`, `text.{primary, secondary, muted, disabled, on-accent}`, `accent.{primary, hover, active, subtle}`, `border.{subtle, default, strong, focus}`, `status.{info, success, warning, danger}`, `space.{xs, sm, md, lg, xl}`, `radius.{sm, md, lg, pill}`, `font.{ui, mono, size-sm, size-md, size-lg}`.
- **Namespacing & Versioning**: `@<pkg>/<rel-path>` module URIs, `<pkg>.<action>` action names, string-interned `MaterialId`s, and lockstep workspace versioning during `0.x` while keeping `fret-wgpu`, `fret-a11y`, and `fret-host` cleanly isolated for independent cadence post-`1.0`.

## Consequences

- Heavy game VFX, multi-space RenderTextures, external virtualized kits, and Flutter-grade deterministic testing integrate through narrow public seams without bloating hostless core crates.
