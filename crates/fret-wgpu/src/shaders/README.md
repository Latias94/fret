# Fret WGSL Shaders

`BUILTIN_WGSL_MANIFEST` in `tools/check_boundaries.py` enumerates the `.wgsl` and `.wesl` sources
shipped by this backend.
Add entries by renderer responsibility, including reusable modules that support a universal
primitive. The manifest is an ownership check under ADR-0022. Optional pipelines compile lazily
on first use and are keyed by pass compatibility. Application effects belong in custom materials.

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

## Modular Materials

Supply `.wgsl` or `.wesl` text from `include_str!`, a host asset provider, or a build step.
Give each module a stable path such as `hud::common`. Compose one source per material at
registration or build time and use that source to create its `wgpu::ShaderModule`.

```wgsl
import fret::prelude;
import hud::common::{halftone, tint};
@if(scanlines) import hud::scanlines::{scanline_gain};
@if(!scanlines) fn scanline_gain(row: f32) -> f32 { return 1.0; }
```

Pass the entry path and a `ShaderFeatureFlags` set to `fret_render::ShaderComposer::compose`.
The composer handles named imports, `@if(feature)` and `@if(!feature)` on module declarations
and imports, and braces grouping multiple guarded items. Unlisted features evaluate to false.
`fret::prelude` supplies the material ABI exactly once across a dependency diamond. Imported
declarations bring referenced helpers with them. The resulting WGSL uses one global namespace,
so use distinct helper names across linked modules. Aliases and qualified symbol references
require a full WESL compiler. The GPU shader compiler validates the resulting WGSL.

Built-ins can use `import fret::frame;` to compose the `FRAME_SHADER_PRELUDE` variant with its
private trailing globals. Compose those shaders at build time and register their sources in the
manifest. Animate uniform data in the 64-byte material
payload, for example `material-param.float.0` and `material-param.vec4.16`. Preparing subsequent
frames consumes that data with the same compiled pipeline.
