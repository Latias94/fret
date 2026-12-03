# ADR-0004: Unified `DrawList`, Lean `fret-wgpu` & `vello_gpu` Seam

- **Status**: Accepted
- **Date**: 2026-11-28
- **References**: `repo-ref/zed/crates/gpui_wgpu/src/{wgpu_renderer.rs,wgpu_atlas.rs,shaders.wgsl}`, `repo-ref/zed/crates/gpui/src/{bounds_tree.rs,scene.rs}`, `repo-ref/vello/vello_gpu/src/render/wgpu/mod.rs`, `repo-ref/vello/glifo/src/atlas/cache.rs`, `repo-ref/nara/docs/architecture/adr/ADR-003-shared-gpu-rendering-and-color.md`

## Context

Game engines and 3D tools need a compact, predictable `wgpu` UI renderer supporting zero-copy external viewport textures, multi-window tear-out across heterogeneous SDR/HDR/DPI monitors, MSAA 3D engine render passes, 9-slice sprite atlases, batchable custom WGSL UI materials, 3D world-space rendering inside an existing `wgpu::RenderPass`, and WebGPU compatibility — without shader permutation explosion or speculative GPU chunk caches.

## Decision

### 1. Hostless Extract -> Prepare -> Render & Shared vs Per-Surface Split
- Callers own `wgpu::Device`, `wgpu::Queue`, surfaces, and `wgpu::RenderPass`. `fret-wgpu` never installs device error or device-lost callbacks on a shared device.
- **Shared device state vs per-surface frame state**:
  - **`WgpuUiRenderer`** holds device-shared resources: shader modules, lazily cached `FxHashMap<PassTargetKey, PipelineSet>` keyed by validated attachment and raster state (device-supported MSAA counts, standard-Z and Reverse-Z depth comparisons, SDR and HDR formats, simultaneous HUD and `WorldSpace3D`), shared `GlyphAtlas`, texture registry, and custom material registry.
  - **`UiPassState`** owns grow-only instance and clip storage buffers, the `Batcher`, frame transforms, and a dynamic-offset uniform ring per target. `UiRenderPass` retains uniform ranges, glyph pages, and `Send + Sync` external texture leases in a single completion callback when needed. Unchanged states report **0 instance and atlas upload bytes**.
- **Reusable `DrawList` side-tables**: `DrawList` stores commands of at most 64 bytes alongside capacity-retaining arrays for positioned glyphs, icons, transforms, paint records, box shadows, gradient stops, color matrices, clip polygons, and custom-material bytes. `clear()` retains all backing capacities so warmed steady-frame extraction stays allocation-free even for multi-shadow and multi-stop quads.
- Extraction borrows the retained tree and uses a caller-owned reusable `PaintCache`. Each `TextLayoutCache` owns a `font_namespace`; prepared and recorded passes pin live glyph atlas pages through GPU completion.
- Procedural `TriangleStrip 0..4` quads read packed records from one instance buffer (CCW in screen overlays, `+Z` on world-space panels; 64 B built-in quads, 48 B glyphs, variable-length paint records in the buffer tail).

### 2. Explicit Color Space, HDR/EDR & Zero-Copy Texture Lease Contract
- **`Color` (`fret-render`)**: Stores straight linear RGBA internally with explicit sRGB and linear constructors.
- **Target encoding & HDR**: `FretGlobals` carries explicit transfer flags and `hdr_white_scale: f32` (default `1.0`). Float32 targets require `FLOAT32_BLENDABLE`.
- **Color emoji atlas**: `GlyphAtlas` allocates color pages as **`Rgba8UnormSrgb`**.
- **Per-texture `ExternalTextureDesc`**: Every external texture describes its own `{ view, transfer, alpha, sampler, owner }`. Updating a texture view, sampler, or lease with matching alpha and transfer uploads zero instances; each recorded pass pins sampled leases through GPU completion.

### 3. Built-In Pipelines (Hard Cap: <= 5 WGSL Files) & Batchable `CustomMaterial`
All built-in rendering fits inside five `.wgsl` files (four primary pipelines sharing the quad prelude, plus an optional Vello resolve shader; blur, color filters, and layer compositing reuse entry points in the external texture shader):
1. **`SdfQuad`**: Analytical rounded rect, border- or padding-box fill, outline ring, multi-stop linear/radial/conic gradients, and ordered outer and sharp inset shadows. Axis-aligned screen draw and clip bounds share the same pixel snapping.
2. **`Sprite`**: Single-instance UV remapping supporting `TextureFit::{Fill, Contain, Cover}`, 9-slice axis stretch/tile modes, optional center omission, and radial cooldown sweep fills, matching CPU picking (`map_sprite_local_to_uv`) identically.
3. **`Glyph`**: `R8Unorm` masks and `Rgba8UnormSrgb` color emoji in a shared page-budgeted LRU atlas. Shadow, stroke outline, and fill passes reuse positioned glyph ranges; derivative-gated clamped RGSS keeps oblique 3D text sharp without default atlas mipmaps; desktop hosts opt into calibrated monochrome gamma/contrast while headless renderers default to neutral coverage.
4. **`ExternalTexture`**: Zero-copy external viewports, screen/offscreen separable linear Gaussian `BackdropBlur` (with optional saturation), and isolated-layer compositing / `ColorMatrix` filters.
5. **`CustomMaterial` ABI**: Fret reserves `@group(0)` (`FretGlobals`, `fret_instances`, `fret_clips`); custom materials own `@group(1..=3)` and can swap bind groups with zero instance uploads. `QUAD_SHADER_PRELUDE` defines the stable `FretMaterialInstance` ABI.

### 4. Batching, Clipping, Planar Projection, `RenderSlot` & Isolated Layers
- **Shader-level clipping**: Rounded boxes and `<= 8` half-plane convex polygons retain inverse clip space in the dedicated `112 B` clip buffer with analytical fragment derivatives.
- **Planar projection & `RenderSlot` interleaving**: Affine subtrees take the 2D fast path; 2.5D subtrees compose 4×4 matrices before inverting planar homographies (`w > 1e-4`), using identical projected surface coordinates across drawing, hit-testing, and accessibility. `render_screen_with_slots` and `render_with_projection_and_slots` invoke host draw callbacks in paint order inside the root pass with logical bounds and attachment-clipped scissors (preserving rotated `WorldSpace3D` slots until projection). Hosts own non-rectangular clipping of their own draws; slots inside isolated layers are rejected and backdrop pre-passes do not replay slot callbacks.
- **Balanced overlap-aware batching**: `BoundsTree` (`MAX_CHILDREN = 12`) coalesces non-overlapping commands by `(order, pipeline, texture_id)` while preserving overlap order and restoring caller scissors.
- **Isolated layers & blending**: Faded overlapping groups, explicit isolation, non-default blend modes (`SrcOver`, `Multiply`, `Screen`, `Additive`, `Darken`, `Lighten`, `Subtract`, `DstIn` with underlay restoration inside scene-backed backdrop layers), and `ColorMatrix` filters render into bucketed `Rgba16Float` targets (with `Rgba8UnormSrgb` fallback). Non-`SrcOver` layers never seed parent backdrop pixels.
- **Explicit ban**: No speculative GPU chunk-reassembly cache or persistent GPU geometry allocator unless a frozen benchmark proves upload bandwidth is the bottleneck.

### 5. Optional `vello_gpu` Escape Hatch
Under the optional `vello` feature, `fret-wgpu` rasterizes dirty vector layers into extent-bucketed cached textures before the main pass and composites them via `DrawCmd::ExternalTexture`, committing candidate textures only after successful submission.

### 6. Optional Pure-CPU Backend (`fret-cpu`) & Bounded Damage Tracking
Because `fret-render::DrawList` is strictly backend-neutral, `fret-cpu` serves as an optional pure-Rust (`unsafe_code = "forbid"`), GPU-free sibling backend to `fret-wgpu` depending only on `fret-render` and `swash`:
- **Bounded damage tracking**: `DamageRegion` (capped at `<= 3` disjoint rectangles with multi-buffer history) allows `fret-cpu` to rasterize only changed regions on idle/typing/scrolling desktop workloads while enabling `fret-wgpu` hosts to skip redundant presents on unchanged frames.
- **Explicit capability boundary**: `fret-cpu` renders 2D desktop primitives (`SdfQuad`, borders, radii, gradients, `BoxShadow`, `GlyphRun`, `Icon`, `Sprite`/`NineSlice`/`SpriteRadialFill`, `ClipRect`/`ClipPolygon`, isolated layers, `ColorMatrix`) into caller-owned pixel slices (and optional `softbuffer`/Canvas2D host targets) with linear-safe compositing and deterministic backdrop-blur fallback, while reserving 3D `RenderSlot` interleaving and custom WGSL `MaterialId` pipelines strictly for `fret-wgpu` (with optional caller CPU material hooks).

## Consequences

- `fret-wgpu` serves multi-window docking, MSAA 3D engines, HDR swapchains, 2.5D/3D interleaving, and custom vector canvases within five built-in WGSL files.
- `fret-cpu` unlocks low-RAM GPU-free desktop utilities, universal Canvas2D WASM fallback when WebGPU is unavailable, and deterministic headless CI rendering without duplicating UI core state or mutating the `DrawList` ABI.
- Warmed steady-state rendering targets zero heap allocations and minimal draw-call batches.
