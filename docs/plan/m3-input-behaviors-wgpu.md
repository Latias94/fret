# Plan `M3`: Unified Input/Keymaps/Behaviors, `observe` Spine, Multi-Window/MSAA `fret-wgpu` Upgrade & Custom WGSL Materials

- **Status**: `[PENDING]` (starts after `M2-Fix`)
- **Owning ADRs**: [ADR-0003](../adr/0003-fret-kdl-grammar-and-hot-reload.md), [ADR-0004](../adr/0004-drawlist-and-lean-wgpu-pipeline.md), [ADR-0006](../adr/0006-headless-behaviors-widgets-and-reflection.md), [ADR-0007](../adr/0007-unified-input-focus-keymaps-and-dnd.md), [ADR-0008](../adr/0008-theming-i18n-assets-and-sandbox.md), [ADR-0009](../adr/0009-extension-boundaries-testing-macros-and-ecosystem.md)
- **Target Files**:
  - `crates/fret-render/src/{types.rs,draw_list.rs}`
  - `crates/fret-core/src/{input.rs,behaviors.rs,observe.rs,tree.rs,paint.rs,text.rs}`
  - `crates/fret-data/src/{macros.rs,patch.rs}`
  - `crates/fret-wgpu/src/{renderer.rs,batch.rs,atlas.rs,shaders/sdf_quad.wgsl}`
  - `crates/fret-host/src/hot_reload.rs`
  - `examples/hud.fret`

---

## Deliverables

### 0. M2-Fix Tail Polish (~30 LOC across existing M3 target files)
- **Smooth partial-opacity SDF shadows & `CustomMaterial` opacity**: Pass effective subtree `opacity` on `DrawCmd::SdfQuad` and `DrawCmd::CustomMaterial` into the already-unused `QuadInstance.params[4]` padding (`[shadow_blur, flags, opacity, 0.0]` and `[uniform_len, opacity, 0.0, 0.0]` — zero ABI growth, zero extra WGSL files), multiply shadow alpha by `opacity` in `sdf_quad.wgsl`, and guard `style.shadow_blur.is_finite() && style.shadow_blur != 0.0` in `paint.rs`.
- **Avoid dead 0-dependency bindings for constant `for`/`use` props (`crates/fret-data/src/patch.rs:750-757`)**: Whenever `expr.constant()` is `Some(value)`, return `PropertyValue::Literal(...)` directly instead of registering dead `DataStore` bindings on every `for` row.
- **Lexical isolation & minor guards**: Set `child.outer = None` on `use` template expansion (keeping `child.slots` intact), score pseudo specificity via `states.bits().count_ones()` (`patch.rs`), and sanitize `ResolvedTextStyle.font_size` via `effective_font_size` inside `TextShaper::prepare` / `TextLayoutCache::glyphs` (`text.rs`).

### 1. Unified Input Routing, 3D Depth Hit, `Keymap` & `UiCue` (`fret-core::{input, tree}`)
- Complete `InputEvent` (`PointerId::{Mouse, Touch, Pen, Ray}`, `PointerButton`, `PointerMove` with `delta`, `Modifiers`, `KeyDown`/`KeyUp`, `ImePreedit`/`TextCommit`, `PointerCancel`, `WindowFocus`, `Navigate`) and `InputResponse { consumed, target, viewport_hit, cursor, pointer_lock }`.
- Upgrade `ray_plane_to_ui_point` to return `Option<WorldUiHit { x, y, distance, front_facing }>` so `WorldSpace3D` panels compete accurately by depth `t` against 3D scene walls/meshes.
- Reverse-paint-order & `LayerStack` hit-testing (persistent → overlays/modals → main root) with capture-before-release non-leakage, `SmallVec<[PointerCapture; 4]>` + `pointer_hovers` (auto-cleaned on `Up`/`Cancel`/`Blur`/`Escape`/`remove_subtree`), `ActiveInputDevice` (4px deadzone mirrored to `"ui.input.device"`), pure-data context-scoped `Keymap` (IME & modal `block_shortcuts` aware), and separate `UiTree::drain_cues()` (`UiCue` audio/haptic queue).
- Sparse `Transform2d` + cached `world_inv_affine` emitted via `DrawCmd::PushTransform` (`DirtyFlags::PAINT | HIT` only).

### 2. Composable Behaviors, `observe` Spine & External Widget/Macro Seams (`fret-core`, `fret-data`)
- **`fret-core::behaviors`**:
  - `RovingFocus` + `FocusScope` (modal trap) + `FocusRecovery` + scoped `SpatialNav` (explicit `NavNeighbors` + ScrollView-first geometric projection).
  - `SelectionModel` (single, multi, Shift-range over external `RowKey`s).
  - `LayerStack` (persistent toasts, popovers, menus, modals with light-dismissal, `block_shortcuts`, fail-closed modal shielding) + `compute_placement` (flip/shift anchor positioning).
  - Pure-data `Curve` (`Linear | CubicBezier | Spring | Steps`), analytic `SpringSolver`, `TransitionTrack`, `keyframes` runner, and `reduced_motion` enforcement.
  - `KeepLifecycle` (`Keep | Release | Destroy`).
- **`fret-core::observe` (~220 LOC)**: `InvalidationCause`, flat `Copy` `CoreFrameStats` (structural counters + `semantics_fingerprint`/`draw_list_fingerprint` stale-paint detector, zero `Instant::now()`), per-tree opt-in `UiObserver`, and `UiTree::snapshot(SnapshotMode)`.
- **`fret-data` extension seams**:
  - Zero-dep `macro_rules!` helpers (`fret_paths!`, `fret_actions!`, `fret_schema!`, ~150 LOC in `crates/fret-data/src/macros.rs`).
  - `MountedBlueprint::take_delta() -> MountDelta { spawned, props_changed, removed }`, `tag(id)`, `active_prop(id, prop)`, and `CustomTagSpec` validation (~60 LOC in `patch.rs`) for third-party widgets.

### 3. Production `fret-wgpu` Upgrade, Particle/Spine `CustomMaterial` & `BatchBreakReason` (`fret-wgpu`)
- Split device-shared `WgpuUiRenderer` (`FxHashMap<PassTargetKey, PipelineSet>` supporting MSAA `sample_count`, mixed `Bgra8UnormSrgb`/`Rgba8Unorm`/`Rgba16Float` HDR, shared `GlyphAtlas`) from per-surface `UiPassState` (instance buffer, `Batcher`, frame transforms). Never hijack `device` error callbacks.
- Upgrade color emoji atlas pages to `Rgba8UnormSrgb`, add `Globals::{target_encoding, hdr_white_scale}`, fix affine `PushTransform` clipping & quantized transform-scale glyph crispness, and add `FrameStats::batch_breaks: [u32; 6]` + `external_texture_count()`.
- Replace global `premultiplied_alpha` with per-texture `ExternalTextureDesc { view, transfer, alpha, filter, owner }` + `update_external_texture` + `on_submitted_work_done` lease retention.
- Implement string-interned `register_material("@pkg/name", MaterialDesc { shader_clipped, batchable, extra_layout })` + POD `DrawCmd::CustomMaterial::vertex_count: u32` (default `4` for instanced batching; `!= 4` for single-draw vertex-pulled UI particles or Spine2D meshes with arbitrary caller `BlendState` & `@group(2)`), demonstrated with a glowing/radial-cooldown custom WGSL shader.

### 4. `tex-packer` Atlas Loader + `notify` Live Watcher (`fret-host::hot_reload`)
- Parse `tex-packer` JSON descriptors into `ResourceMap` (`UvRect` + `NineSliceInsets`).
- Implement `FsAssetProvider` watching `.fret` (and transitive `import`s), atlases, fonts, and `.wgsl` on disk for < 16ms live hot-reload.

---

## References
`repo-ref/vercel-ui/packages/core/src/foundation/`, `repo-ref/RmlUi/Source/Core/`, `repo-ref/bevy/crates/{bevy_picking,bevy_input_focus}`, `repo-ref/zed/crates/gpui/src/keymap.rs`, `repo-ref/nara/docs/architecture/adr/ADR-003-shared-gpu-rendering-and-color.md`.

## Acceptance Gate
1. Deterministic unit suite for input/capture/`WorldUiHit`/`Keymap`/`UiCue`/behaviors/`observe`/`MountDelta`/`fret_paths!`.
2. GPU tests verifying shared 1-atlas multi-surface rendering, 4x MSAA pass compatibility, `ExternalTextureDesc` mixed alpha & lease retention, batchable `CustomMaterial` (100 instances = 1 draw call), additive vertex-pulled particle `CustomMaterial` (1 draw call), and `batch_breaks` attribution.
3. Live demo editing `examples/hud.fret` / `.wgsl` on disk with **< 16 ms** flicker-free reload and complete mouse-free Gamepad navigation.
4. All 4 required checks + `wasm32-unknown-unknown` pass cleanly.
