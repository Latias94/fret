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
  - **`UiPassState`** owns a grow-only `STORAGE | COPY_DST` instance buffer, `Batcher`, and frame transforms per target. Its prepare key includes draw list identity, revision, and font scope, plus logical size, scale, 2D/3D mode, and pass target. Reuse checks only the texture and material revisions referenced by that surface and the atlas generation when the state has glyph instances. An unchanged state reports **0 instance and atlas upload bytes**.
- `DrawList` stores flat commands and positioned glyphs in capacity-retaining `Vec`s (`clear()` preserves allocations → **0 steady-frame heap allocations**) and tracks a monotonic `revision: u64` bumped on extraction/mutation.
- Each `TextLayoutCache` assigns local font IDs in its own `font_namespace`. Extraction stamps `(font_namespace, font_db_rev)` on the list. Manual `DrawList`s receive their own namespaces from the same allocator and can use `fret_render::next_font_namespace()` to share a database explicitly. Supply fonts by local ID and advance the scope revision after changing their data. Prepared and recorded passes pin live glyph atlas pages through GPU completion. Reclamation and whitespace cache resets preserve pinned instances. `clear_glyph_atlas` advances the atlas generation and resets the rasterizer.
- Procedural `TriangleStrip 0..4` quads (zero vertex buffers) read packed `QuadInstance` records from the single storage buffer.
- `prepare_with_resolver` resolves missing faces through the render-neutral `FontResolver` trait. `render_screen` uses a prepared screen or offscreen extent. `render_with_projection` accepts the camera matrix for world-space passes. Both draw inside the caller's active pass, and projection, world model, pixels-per-unit, gamma, HDR white scale, and target encoding preserve instance storage.

### 2. Explicit Color Space, HDR/EDR & Zero-Copy Texture Lease Contract
- **`Color` (`fret-render`)**: Stores linear RGBA internally with explicit constructors (`Color::from_srgb8`, `Color::from_srgb`, `Color::from_linear`).
- **Target encoding & HDR**: `@group(0)` `Globals` carries `target_encoding` (`Linear` vs `SrgbEncoded`) and `hdr_white_scale: f32` (default `1.0`, allowing post-tonemap SDR white scaling on `Rgba16Float`, `Rgb10a2Unorm`, and `Rgba32Float` targets). Float32 targets require `FLOAT32_BLENDABLE`.
- **Color emoji atlas**: `GlyphAtlas` allocates color pages as **`Rgba8UnormSrgb`** (avoiding lossy 8-bit linear quantization/dark-channel banding).
- **Per-texture `ExternalTextureDesc` (replaces global `premultiplied_alpha: bool`)**:
  - `ExternalTextureDesc { view, transfer, alpha, sampler, owner }` carries a filterable view and a `TextureSamplerDesc` with independent U/V addressing and minification, magnification, and mipmap filters. `from_texture` owns a texture and samples its default view. Leases may own thread-local resources on WebGPU.
  - `update_external_texture(id, desc)` replaces the shared binding when alpha and transfer match, so view, sampler, and lease changes upload no instances. Mode changes and unregistering invalidate only dependent states on prepare. Each recorded pass retains its sampled view's lease through GPU completion.

### 3. Built-In Pipelines (Hard Cap: ≤ 5 WGSL Files) & Batchable `CustomMaterial`

The built-in shader directory uses all five slots. The four primary shaders below share the quad
prelude. The fifth resolves optional Vello targets. Blur and layer compositing use entry points in
the external texture shader.

1. **`SdfQuad`**: Analytical rounded rect, padding-box border, rim, outline ring, two-stop gradient, and analytical shadows. Plain quads use the fast path. Decorated quads reference frame-local paint data in the draw list, and the GPU decoration records share the instance storage stream. Axis-aligned screen draw and clip bounds share the same pixel snapping, with a one-pixel minimum for positive extents.
2. **`Sprite` (`tex-packer` + 9-Slice)**. Fragment-shader UV remapping uses one instance per sprite. Source edge widths remain in texels and the destination edge widths use those insets divided by `inset_scale`.
3. **`Glyph`**: `R8Unorm` masks and `Rgba8UnormSrgb` color emoji use a shared, page-budgeted atlas backed by `etagere::BucketedAtlasAllocator`. Text uses padded quarter-pixel X bins and snaps baselines for unresampled 2D translations. Perceptual text contrast and gamma apply to text masks. Vector icon masks retain their raster coverage. Prepared and in-flight passes pin pages until release.
4. **`ExternalTexture`**: Zero-copy textured quad sampling caller-registered `ExternalTextureDesc` (`@group(2)`). Backdrop passes capture the preceding scene, downsample as needed, and convolve a separable Gaussian in linear light. The draw replaces the captured pixel by the blur according to clip coverage and opacity.
5. **`CustomMaterial` ABI.** Register `MaterialDesc { target, pipeline, shader_clipped, batchable, extra_layout }`. Groups 0 and 1 supply globals and instance storage with a 64-byte inline payload. The caller can update group 2 through `set_material_bind_group` with zero instance uploads. Pipeline replacement and unregistering invalidate prepares that use the affected registration. Consecutive or non-overlapping four-vertex instances of a batchable material can coalesce into one draw call.

### 4. Batching, Clipping, Transforms & Opacity
- **Shader-level clipping**. `PushClip(ClipShape { bounds, corners })` captures the active transform. Conservative transformed bounds narrow the instance's `clip_rect` for culling and batching. Rounded and oriented clips retain their inverse clip spaces, and visible draws reference their shared clip records through the shader's `auxiliary.x`. Sprite and external texture corners join the same chain. Custom fragments use `clip_coverage(input, item)` before divergent control flow and apply it to their premultiplied output. Hardware-scissored custom materials require axis-aligned clips without radii.
- **Balanced overlap-aware batching.** A compact balanced R-tree `BoundsTree` (`MAX_CHILDREN = 12`) and permutation sort coalesce non-overlapping quads, sprites, glyphs, external textures, and batchable materials by `(order, pipeline, texture_id)`. The tree uses finite split scores, maintains logarithmic height for ordered and concentric layouts, and retains capacity across prepares. Identical local transform products share batch keys. Hardware scissors use the caller's actual attachment extent at record time.
- **Quad opacity and anti-aliasing.** The shader builds the premultiplied quad, then applies its effective opacity once. Transformed and world-space quads expand in attachment pixels before rasterization. The shader projects the local coordinate derivatives along the analytical contour normal to retain coverage on thin quads.
- **Isolated opacity and blending.** Faded groups with overlapping paint footprints, explicit isolation, and non-default blend modes emit `PushLayer`/`PopLayer`. `prepare_layers` renders nested scopes into cropped linear `Rgba16Float` textures and composites them in paint order. SrcOver, Multiply, Screen, and Additive reuse the external texture shader. Screen and Multiply attenuate the destination using the SDR source before scaling the additive contribution for HDR. Backdrop-bearing scopes start from their parent's paint-order scene and interpolate their completed result at group opacity. World-space composites are projected as part of the UI plane. Ordinary lists retain the single-pass path.
- **Explicit ban**: No speculative GPU chunk-reassembly cache or persistent GPU geometry allocator unless a frozen benchmark proves PCIe upload bandwidth is the bottleneck.

### 5. Optional `vello_gpu` Escape Hatch (M6)
Under the optional `vello` feature, `fret-wgpu` rasterizes dirty vector layers into cached textures before the main pass and composites them through `DrawCmd::ExternalTexture`. Bucketed backing sizes use a per-layer `UvRect`. Choose native encoded UNORM, sRGB, or half-float output, with optional depth and mipmaps. A scoped texture registry binds candidates for the current encoder and publishes them after successful submission. Dropping a failed frame preserves the committed views and resets any unsubmitted Vello upload state.

## Consequences

- `fret-wgpu` stays cleanly ≤ 6,000 LOC and ≤ 5 WGSL files while cleanly powering multi-window `dockspace`, MSAA 3D engines, HDR swapchains, and high-density custom canvases.
- Phase 1 gate: 10,000 visible nodes + 2,000 text nodes with 1 local update completes in **< 0.5ms CPU**, **< 10 draw calls**, and **0 steady-frame heap allocations**.
