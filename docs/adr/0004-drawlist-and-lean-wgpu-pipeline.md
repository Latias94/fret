# ADR-0004: Unified `DrawList`, Lean `fret-wgpu` & `vello_gpu` Seam

- **Status**: Accepted
- **Date**: 2026-11-28
- **References**: `repo-ref/zed/crates/gpui_wgpu/src/{wgpu_renderer.rs,wgpu_atlas.rs,shaders.wgsl}`, `repo-ref/zed/crates/gpui/src/{bounds_tree.rs,scene.rs}`, `repo-ref/vello/vello_gpu/src/render/wgpu/mod.rs`, `repo-ref/vello/glifo/src/atlas/cache.rs`, `repo-ref/nara/docs/architecture/adr/ADR-003-shared-gpu-rendering-and-color.md`, `repo-ref/egui-snarl/`

## Context

Game engines and 3D tools need a compact, predictable `wgpu` UI renderer supporting zero-copy external viewport textures, multi-window tear-out (`dockspace`) across heterogeneous SDR/HDR/DPI monitors, MSAA 3D engine render passes, 9-slice sprite atlases (`tex-packer`), batchable custom WGSL UI materials (e.g., thousands of node-graph Bezier wires), 3D world-space rendering inside an existing `wgpu::RenderPass`, and WASM/WebGPU compatibility — without exploding into dozens of WGSL shader permutations or speculative GPU chunk caches.

## Decision

### 1. Hostless Extract → Prepare → Render & Shared vs Per-Surface Split
- Callers own `wgpu::Device`, `wgpu::Queue`, surfaces, and `wgpu::RenderPass`. `fret-wgpu` NEVER calls `device.on_uncaptured_error` or `set_device_lost_callback` (shared hosts like `nara` and `fret-host` own the single device error fan-out).
- **Split shared device state from per-surface frame state (M3)**:
  - **`WgpuUiRenderer`** holds device-shared resources: shader modules, lazily cached `FxHashMap<PassTargetKey, PipelineSet>` keyed by `PassTargetKey { color_format, depth_format: Option<TextureFormat>, depth_compare: Option<CompareFunction>, sample_count: u32 }` (supporting 1x/4x MSAA 3D passes, both standard-Z `LessEqual` and Reverse-Z `GreaterEqual` depth occlusion, mixed `Bgra8UnormSrgb` / `Rgba8Unorm` / HDR `Rgba16Float` windows, and simultaneous HUD + `WorldSpace3D` with **zero extra WGSL files**), shared `GlyphAtlas`, shared texture registry, and custom material registry.
  - **`UiPassState`** (one per window/offscreen/3D UI target) owns the grow-only `STORAGE | COPY_DST` instance buffer, `Batcher`, and frame transforms, so preparing Window B never clobbers Window A before submission and all windows share one `GlyphAtlas`. Its prepare key includes the draw list identity, revision, and font scope along with the surface, pass target, and resource revisions. An unchanged key returns in `O(1)` with **0 uploaded bytes**.
- `DrawList` stores flat commands and positioned glyphs in capacity-retaining `Vec`s (`clear()` preserves allocations → **0 steady-frame heap allocations**) and tracks a monotonic `revision: u64` bumped on extraction/mutation.
- Each `TextLayoutCache` assigns local font IDs in its own `font_namespace`. Extraction stamps `(font_namespace, font_db_rev)` on the `DrawList`. Atlas and raster cache keys include that scope. Callers provide fonts by local ID from the cache that extracted the list. After changing a font database, re-extract with the new revision. Atlas LRU reclaims old entries as needed.
- Procedural `TriangleStrip 0..4` quads (zero vertex buffers) read packed `QuadInstance` records from the single storage buffer.
- `render<'a>(&'a self, pass_state: &'a UiPassState, render_pass: &mut wgpu::RenderPass<'a>, view_proj: [[f32; 4]; 4])` records UI draw calls directly into the caller's active `RenderPass` (convenience single-surface wrapper remains ergonomic for simple callers).

### 2. Explicit Color Space, HDR/EDR & Zero-Copy Texture Lease Contract
- **`Color` (`fret-render`)**: Stores linear RGBA internally with explicit constructors (`Color::from_srgb8`, `Color::from_srgb`, `Color::from_linear`).
- **Target encoding & HDR**: `@group(0)` `Globals` carries `target_encoding` (`Linear` vs `SrgbEncoded`) and `hdr_white_scale: f32` (default `1.0`, allowing post-tonemap SDR white scaling on `Rgba16Float` HDR swapchains).
- **Color emoji atlas**: `GlyphAtlas` allocates color pages as **`Rgba8UnormSrgb`** (avoiding lossy 8-bit linear quantization/dark-channel banding).
- **Per-texture `ExternalTextureDesc` (replaces global `premultiplied_alpha: bool`)**:
  - `ExternalTextureDesc { view: wgpu::TextureView, transfer: ColorTransfer, alpha: AlphaMode, filter: wgpu::FilterMode, owner: Option<Arc<dyn Any + Send + Sync>> }`.
  - Supports `update_external_texture(id, desc)` fast-path for 60/120fps live viewports without invalidating retained UI geometry, retains `owner` leases until `pass.on_submitted_work_done` fires (matching `nara`'s `WgpuImageOutput`), and packs per-instance `(alpha, transfer)` bits into `QuadInstance.params[2].x` so `nara` viewports, `vello_gpu` layers, and straight-alpha sprites composite accurately in one pass.

### 3. Built-In Pipelines (Hard Cap: ≤ 5 WGSL Files) & Batchable `CustomMaterial`
1. **`SdfQuad`**: Analytical rounded rect + per-side border + `SIMPLE_PRIMITIVE_FLAG` fast path + Raph Levien's analytical `erf7` `blurred_rounded_rect` single-draw drop/inset shadow.
2. **`Sprite` (`tex-packer` + 9-Slice)**: Fragment-shader 9-slice UV remapping from per-instance `uv_rect` + `NineSliceInsets` + `tint` (**1 instance instead of 9 quads**).
3. **`Glyph`**: `R8Unorm` monochrome mask with contrast/gamma correction + `Rgba8UnormSrgb` color emoji (+ optional 5th-slot `dual_source_blending` subpixel variant gated on adapter features), backed by `etagere::BucketedAtlasAllocator`, 1px transparent padding, q4 subpixel binning, quantized transform-scale awareness for zoomed canvases, batched `queue.write_texture` flush, and frame-serial LRU eviction.
4. **`ExternalTexture`**: Zero-copy textured quad sampling caller-registered `ExternalTextureDesc` (`@group(2)`).
5. **`CustomMaterial` ABI (`MaterialDesc`)**: Callers register custom `wgpu::RenderPipeline`s with `MaterialDesc { shader_clipped: bool, batchable: bool, extra_layout: Option<&BindGroupLayout> }` conforming to `@group(0)` globals + `@group(1)` instance storage (64-byte inline uniform payload per instance) + optional `@group(2)` caller bind group. When `batchable == true`, consecutive or non-overlapping instances of the same `MaterialId` coalesce into **1 draw call** (enabling downstream node graphs, curve editors, and plots to draw thousands of Bezier wires/bars without draw-call blowup).

### 4. Batching, Clipping, Transforms & Opacity
- **Shader-level clipping**: Every instance carries `clip_rect: vec4<f32>`. Ordinary `PushClip`/`PopClip` updates the active clip rect without hardware `set_scissor_rect` splits; hardware scissors change only on `CustomMaterial` pipelines with `shader_clipped == false`. Under affine `PushTransform`, axis-aligned `PushClip` rects are transformed before intersection.
- **Balanced Overlap-Aware Batching**: Compact balanced R-tree `BoundsTree` (`MAX_CHILDREN = 12`, upward node splitting keeping `O(log N)` height even on ordered 10k grids/lists, capacity-preserving `clear()`) + permutation sort coalescing non-overlapping quads/sprites/glyphs/batchable materials by `(order, pipeline, texture_id)`.
- **Fast-path Opacity & Non-Goals**: Per-node `opacity` folds into primitive alpha at `extract_draw_list` (zero pass splits, works in 2D and `WorldSpace3D`). Isolated offscreen group opacity and live backdrop blur are NEVER attempted inside `render(&mut RenderPass)`; callers needing blurred glass feed their own blurred texture via `ExternalTexture`/`CustomMaterial`.
- **Explicit ban**: No speculative GPU chunk-reassembly cache or persistent GPU geometry allocator unless a frozen benchmark proves PCIe upload bandwidth is the bottleneck.

### 5. Optional `vello_gpu` Escape Hatch (M6)
Under an optional Cargo feature (`vello`), `fret-wgpu` exposes a **pre-pass offscreen layer renderer** operating on `&mut wgpu::CommandEncoder` that rasterizes dirty vector layers (SVG, diagrams, splines, isolated opacity layers) via `vello_gpu` into cached `wgpu::TextureView`s before the main pass, then composites them via standard `DrawCmd::ExternalTexture` (`ColorTransfer::Srgb`, `AlphaMode::Premultiplied`) — working identically across ScreenOverlay, Offscreen, and WorldSpace3D.

## Consequences

- `fret-wgpu` stays cleanly ≤ 6,000 LOC and ≤ 5 WGSL files while cleanly powering multi-window `dockspace`, MSAA 3D engines, HDR swapchains, and high-density custom canvases.
- Phase 1 gate: 10,000 visible nodes + 2,000 text nodes with 1 local update completes in **< 0.5ms CPU**, **< 10 draw calls**, and **0 steady-frame heap allocations**.
