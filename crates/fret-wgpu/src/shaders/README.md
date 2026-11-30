# Fret Built-In WGSL Shaders (Hard Cap: ≤ 5 Files)

Enforced by `tools/check_boundaries.py` (`ADR-0004`).

## Bind Group ABI
- `@group(0)`: Projection, local transform, logical viewport and physical attachment dimensions, scale factor, glyph gamma and contrast, target encoding (`0` linear, `1` hardware sRGB, `2` shader sRGB), and HDR white scale.
- `@group(1)`: Per-surface grow-only `STORAGE | COPY_DST` instance buffer. Built-in shaders use a procedural `TriangleStrip` with four vertices and zero vertex buffers.
- `@group(2)`: Built-in texture and sampler or an optional caller-supplied material bind group.

## Built-In Shaders

1. `sdf_quad.wgsl` — analytical rounded rect, border, `SIMPLE_PRIMITIVE_FLAG` fast path, `erf7` single-pass shadow, shader `clip_rect`.
2. `sprite.wgsl` — atlas sprite with fragment-shader 9-slice UV remapping (1 instance instead of 9 quads) and shader `clip_rect`.
3. `glyph.wgsl` — `R8Unorm` gamma/contrast mask, `Rgba8UnormSrgb` color emoji, and shader `clip_rect`.
4. `external_texture.wgsl` — zero-copy viewport, isolated layer compositing, and optional backdrop sampling.
5. `vello_resolve.wgsl` — optional `vello` pre-pass conversion, padded-extent sampling, and mip reduction. This shader uses its own source texture and resolve parameters.

Custom materials can use `QUAD_SHADER_PRELUDE`. The first four `params` vectors hold the 64-byte payload. `params[4].x` is its length and `params[4].y` is the effective subtree opacity. With `shader_clipped`, call `clip_coverage(input, item)` before divergent control flow and multiply the premultiplied output by its return value. Vertex-pulled materials pass the full homogeneous `surface_position` to `QuadVertex`. Apply `target_color` to linear premultiplied output for the target's HDR white scale and encoding. Pipelines define their own blend state and can pull arbitrary vertex counts from group 2.
