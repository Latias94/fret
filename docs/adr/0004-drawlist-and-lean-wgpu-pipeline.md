# ADR-0004: Unified `DrawList`, Lean `fret-wgpu` & `vello_gpu` Seam

- **Status**: Accepted
- **Date**: 2026-11-28
- **References**: `repo-ref/zed/crates/gpui_wgpu/src/{wgpu_renderer.rs,wgpu_atlas.rs,shaders.wgsl}`, `repo-ref/zed/crates/gpui/src/{bounds_tree.rs,scene.rs}`, `repo-ref/vello/vello_gpu/src/render/wgpu/mod.rs`, `repo-ref/vello/glifo/src/atlas/cache.rs`

## Context

Game engines and 3D tools need a compact, predictable `wgpu` UI renderer supporting zero-copy external viewport textures, 9-slice sprite atlases (`tex-packer`), custom WGSL UI materials, 3D world-space rendering inside an existing `wgpu::RenderPass`, and WASM/WebGPU compatibility — without exploding into dozens of WGSL shader permutations or speculative GPU chunk caches.

## Decision

### 1. Hostless Extract → Prepare → Render Contract
- Callers own `wgpu::Device`, `wgpu::Queue`, surfaces, and `wgpu::RenderPass`.
- `DrawList` stores flat commands and positioned glyphs in capacity-retaining `Vec`s (`clear()` preserves allocations → **0 steady-frame heap allocations**).
- `WgpuUiRenderer::prepare(device, queue, draw_list, surface)` builds sorted instance batches and uploads into **one grow-only `STORAGE | COPY_DST` buffer** (zero vertex buffers; unit quads generated procedurally from `vertex_index` `0..4` as `TriangleStrip`, per `gpui_wgpu`).
- `WgpuUiRenderer::render(&self, render_pass, view_proj)` records all UI draw calls directly into the caller's active `RenderPass`.
- **Single shader set for all 3 `UiSurface` modes**: `@group(0)` uniform holds `view_proj: mat4x4<f32>`, `viewport_size`, `premultiplied_alpha`, and text `GammaParams`. `ScreenOverlay`, `Offscreen`, and `WorldSpace3D` share identical WGSL; cache at most 2 pipeline variants per primitive (2D depthless vs 3D depth-tested `CompareFunction::LessEqual`, `depth_write_enabled: false`).

### 2. Built-In Pipelines (Hard Cap: ≤ 5 WGSL Files)
1. **`SdfQuad`**: Analytical rounded rect + per-side border + `SIMPLE_PRIMITIVE_FLAG` fast path + Raph Levien's analytical `erf7` `blurred_rounded_rect` single-draw drop/inset shadow (no multi-pass blur render targets).
2. **`Sprite` (`tex-packer` + 9-Slice)**: Fragment-shader 9-slice UV remapping from per-instance `uv_rect` + `NineSliceInsets` + `tint` (**1 instance instead of 9 quads**).
3. **`Glyph`**: `R8Unorm` monochrome mask with contrast/gamma correction + `Rgba8Unorm` color emoji (+ optional `dual_source_blending` subpixel variant gated on adapter features), backed by `etagere::BucketedAtlasAllocator`, 1px transparent padding, q4 subpixel binning, batched `queue.write_texture` flush, and frame-serial LRU eviction.
4. **`ExternalTexture`**: Zero-copy textured quad sampling caller-registered `wgpu::TextureView`s (`@group(2)`).
5. **`CustomMaterial` ABI**: Callers register custom `wgpu::RenderPipeline`s conforming to `@group(0)` globals + `@group(1)` instance storage (64-byte inline uniform payload per instance).

### 3. Batching & Clipping (< 10 Draw Calls Gate)
- **Shader-level clipping**: Every instance carries `clip_rect: vec4<f32>`. Ordinary `PushClip`/`PopClip` updates the active clip rect without triggering hardware `set_scissor_rect` splits; hardware scissors change only on explicit `CustomMaterial` or non-axis-aligned barriers.
- **Overlap-aware non-adjacent batching**: Run a compact GPUI-style R-tree (`bounds_tree.rs`, `MAX_CHILDREN = 12`, capacity-preserving `clear()`) + permutation sort in `prepare()` to coalesce non-overlapping quads/sprites/glyphs by `(order, pipeline, texture_id)` while respecting barriers at `CustomMaterial` and `ExternalTexture`.
- **Explicit ban**: No speculative GPU chunk-reassembly cache or persistent GPU geometry allocator unless a frozen benchmark proves PCIe upload bandwidth is the bottleneck.

### 4. Optional `vello_gpu` Escape Hatch (Phase 4)
Because `vello_gpu::Renderer::render` operates on `&mut wgpu::CommandEncoder` and opens internal passes, it cannot run inside an already-open `wgpu::RenderPass`. Under an optional Cargo feature (`vello`), `fret-wgpu` exposes a **pre-pass offscreen layer renderer** that rasterizes dirty vector layers (SVG, diagrams, splines) via `vello_gpu` into cached `wgpu::TextureView`s before the main pass, then composites them via standard `DrawCmd::ExternalTexture` — working identically across ScreenOverlay, Offscreen, and WorldSpace3D.

## Consequences

- `fret-wgpu` stays cleanly ≤ 6,000 LOC and ≤ 5 WGSL files.
- Phase 1 gate: 10,000 visible nodes + 2,000 text nodes with 1 local update completes in **< 0.5ms CPU**, **< 10 draw calls**, and **0 steady-frame heap allocations**.
