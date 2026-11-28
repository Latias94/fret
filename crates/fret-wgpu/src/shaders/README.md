# Fret Built-In WGSL Shaders (Hard Cap: ≤ 5 Files)

Enforced by `tools/check_boundaries.py` (`ADR-0004`).

## Bind Group ABI
- `@group(0)`: Uniform globals (`view_proj: mat4x4<f32>`, `viewport_size: vec2<f32>`, `premultiplied_alpha`, `GammaParams`).
- `@group(1)`: Single grow-only `STORAGE | COPY_DST` instance buffer (procedural `TriangleStrip` `0..4`, zero vertex buffers).
- `@group(2)`: Texture + sampler (atlas page or zero-copy external `wgpu::TextureView`).

## Planned Built-In Files (`P1-U4`)
1. `sdf_quad.wgsl` — analytical rounded rect, border, `SIMPLE_PRIMITIVE_FLAG` fast path, `erf7` single-pass shadow, shader `clip_rect`.
2. `sprite.wgsl` — atlas sprite with fragment-shader 9-slice UV remapping (1 instance instead of 9 quads) and shader `clip_rect`.
3. `glyph.wgsl` — `R8Unorm` gamma/contrast mask + `Rgba8Unorm` color emoji + shader `clip_rect`.
4. `external_texture.wgsl` — zero-copy `wgpu::TextureView` viewport / offscreen vector layer quad.

Custom game UI shaders belong strictly to caller-registered `MaterialId` pipelines.
