# Fret Built-In WGSL Shaders (Explicit Manifest, Zero Permutation Explosion)

Enforced by `tools/check_boundaries.py` (`BUILTIN_WGSL_MANIFEST`) and ADR-0022. Every built-in
`.wgsl` module must represent a universal renderer primitive, share the `@group(0)` ABI with zero
combinatorial variant generation, and compile optional pipelines lazily on first use.

## Bind Group ABI

Group 0 contains `FretGlobals` at binding 0 with a dynamic offset, `fret_instances` at binding 1,
and `fret_clips` at binding 2. The built-in shaders use group 1 for textures and samplers. Their
procedural quads share one packed instance stream and use four vertices per draw instance.

1. `sdf_quad.wgsl` paints analytical rounded rectangles, borders, rings, and shadows.
2. `sprite.wgsl` performs 9-slice UV mapping in one instance per sprite.
3. `glyph.wgsl` samples monochrome and color glyph pages and linear icon masks.
4. `external_texture.wgsl` samples zero-copy images and composites isolated layers and blurred backdrops.
5. `vello_resolve.wgsl` converts optional Vello targets and reduces their mip levels.

Custom materials use `QUAD_SHADER_PRELUDE` and can supply groups 1–3. Read the payload and subtree
opacity with `fret_material_payload_len`, `fret_material_payload_vec4`, and `fret_material_opacity`.
Call `fret_clip_coverage(input, item.clip)` before divergent fragment control flow and apply the
coverage to the premultiplied output. For vertex pulling, `fret_vertex` constructs `FretVertex`
from a point and the active transform. Use `fret_target_color` for HDR white scaling and output
transfer.
