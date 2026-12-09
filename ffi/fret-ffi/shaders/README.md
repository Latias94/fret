# Render packet execution

`fret_session_frame` returns a fresh snapshot of the canonical `DrawList`. The host can prepare a render graph from its ranges, then record the graph in order. Copy any CPU bytes or descriptors needed by deferred jobs before the next session mutation. Retain GPU upload buffers, textures, views, and descriptors until the submission completes. An empty packet has no graphics work.

1. Create or assign textures for the packet's atlas page IDs. Each page has one mip level. Upload each `FretAtlasOp` at its `origin` with its `extent`, using the interval in `atlas_staging`. Each row has the specified `row_pitch`. D3D12 needs the 256-byte pitch and a 512-byte-aligned source offset, including any offset of the frame within a ring buffer. The zero-filled gutters permit linear sampling. Public and private text use separate pages. The atlas is complete each frame, and the host can replay it with new pages.
2. Upload `instance_ssbo` once. Bind that same read-only storage buffer throughout the frame. The front contains `FRET_INSTANCE_STRIDE`-byte records. `auxiliary.start` is the byte offset of the paint and clip tail, measured from the start of the buffer. Supply a valid dummy texture and sampler for any unused bindings in pipelines that require them.
3. Allocate transient textures using their format, extent, and usage flags. Lifetime endpoints are inclusive indices into `passes`. Compatible resources can alias once the earlier last pass strictly precedes the later first pass and the backend has established the required aliasing barrier. `FRET_FORMAT_TARGET` takes the root texture format. Graphics passes clear a fresh transient to transparent or load existing color. They store the result. Preserve the root attachment and its depth/stencil contents across pass splits. Execute `FRET_PASS_COPY_RECT` outside graphics and transition the source and destination for the transfer. Both copy origins are local to their respective textures.
4. Set `FretShaderGlobals` for each graphics command. Use the current attachment's full-target pixel origin and reciprocal extent, `packet.scale`, `cmd.instances.start`, and `packet.auxiliary.start / 16`. For root passes use origin `[0, 0]`. Use premultiplied alpha mode for the bundled intermediates. For host textures set the mode from the registration. Intersect `cmd.scissor` with the attachment's full-target pixel rectangle and subtract its origin. Packet coordinates use top-left origin and positive Y down.
5. Read the commands in order. Built-in draws use a four-vertex triangle strip with first vertex and first instance both zero and culling disabled. Set the viewport to the full current attachment and disable depth testing and writes for built-in draws. `FRET_CMD_DRAW` blends linear premultiplied color with `ONE, ONE_MINUS_SRC_ALPHA` for color and alpha. `FRET_CMD_DRAW_REPLACE` writes all four channels with blending disabled. Bind `source`, `secondary_source`, and the appropriate sampler for each command. Use a single-mip linear clamp sampler for atlas pages. Host sprites and external textures take the host's sampler. Use hardware sRGB texture views for sRGB content so sampling and blending operate in linear light.
6. Execute `FRET_CMD_HOST_RENDER_SLOT` at its position inside the root graphics pass. The slot's `id`, local bounds, affine transform, clip chain and scissor describe the host draw. Host rendering can use the attached depth/stencil. Restore UI pipeline state, bindings, viewport, and scissor before the next built-in draw. Execute `FRET_CMD_CUSTOM_MATERIAL` with the host pipeline registered for `id`, using the packet's instance, vertex count, and exact byte range in `material_payloads`. The host implements the active clip chain when its slot or material requires accurate nonrectangular clipping.

## Modules and bindings

`build.rs` validates `packet.wgsl` with Naga. `fret_render_shader_module` returns process-lifetime HLSL source, SPIR-V 1.3 bytes, or MSL 2.3 source and the entry names for that format. The build also emits `fret_render_shaders.h`, `packet.hlsl`, `packet.spv`, and `packet.metal` under Cargo's `OUT_DIR`. The header embeds the same modules as compile-time arrays. Compile HLSL with DXC Shader Model 6.0 and MSL with the Metal compiler or runtime library API.

| Resource | Vulkan descriptor set 0 | HLSL registers, space 0 | Metal indices |
| --- | --- | --- | --- |
| `FretShaderGlobals` | Binding 0, uniform buffer | `b0` | Buffer 0 |
| Packet words | Binding 1, storage buffer | `t0`, raw buffer | Buffer 1 |
| `source` | Binding 2, sampled image | `t1` | Texture 0 |
| `secondary_source` | Binding 3, sampled image | `t2` | Texture 1 |
| Sampler | Binding 4, sampler | `s0` sampler table and `t3` sampler index buffer | Sampler 0 |
| Storage length in bytes | | | Buffer 2, one `uint`, bound for both stages |

Bind the HLSL sampler through Naga's 2,048-entry `s0` descriptor range. The `t3` structured buffer contains one `uint` selecting the populated sampler inside that range. A host can keep the descriptor table bound and select a different sampler by changing the bound index buffer view. The Vulkan module uses Naga's Y adjustment for a positive-height viewport. Other backends use the source clip-space orientation. Use positive-height viewports with the packet shaders as emitted.

## Storage layout

All fixed instances have eight 16-byte words and the fields described by `FretGpuInstance`. `refs` contains the instance kind, clip word offset, paint word offset, and instance flags. Offset references are relative to the first auxiliary word. `FRET_NO_AUX` terminates a clip chain and represents an absent paint record. Float and integer fields occupy the same four-byte lanes in GPU storage. The packet's auxiliary byte range and the raw material tape have independent bounds.

| Instance | `params` lanes starting at zero | `refs[3]` |
| --- | --- | --- |
| Quad | Opacity, ring width, ring offset | Zero |
| Sprite | Texture fit, nine-slice scale, radial fill fraction, radial start angle in radians | Horizontal stretch in bits 0–1, vertical stretch in bits 2–3, omit-center in bit 4, counterclockwise in bit 5 |
| External texture | Texture fit | Zero |
| Blur | Sigma in physical pixels, horizontal flag | Zero |
| Backdrop | Capture origin X and Y in physical pixels, saturation, opacity | Zero |
| Custom material | Opacity | Zero |

Texture fit values 0, 1, and 2 mean fill, contain, and cover. Nine-slice stretch values 0, 1, and 2 mean stretch, tile, and tile to fit. Mask, color-glyph, and layer instances use their `color` field for tint or opacity. A host render slot uses `bounds`, the two affine rows, and the clip head. The affine rows store `[m00, m01, tx, pad_x]` and `[m10, m11, ty, pad_y]`. The padding extends the built-in vertex positions around the original local bounds.

Clip records have two inverse affine rows, a local rectangle, corner radii in top-left through bottom-left order, `[parent, flags, packed_lr, packed_tb]`, and a header word with the polygon plane count in its first lane. Clip flags use bits 0 and 1 to close the local X and Y axes and bit 2 for elliptical padding radii. The packed widths contain two binary16 deductions each. Polygon planes follow as `[nx, ny, bias, 0]` with the interior on the nonpositive side. Walk the parent links and intersect the contours. Slot and custom material instances expose the same chain as built-in draws.

Quad paint begins with border widths `[left, right, top, bottom]`, border color, ring color, gradient parameters, and `[flags, gradient_kind, stop_count | (color_space << 16), shadow_count]`. Bits 0 and 1 select a dashed border and padding-box fill. Each gradient stop has a premultiplied color word and an offset in the next word's first lane. Each shadow then uses three words for `[dx, dy, sigma, 0]`, `[spread_x, spread_y, inset, 0]`, and straight linear color. For nine-sliced sprites the paint reference points to one word of texel widths. A layer color matrix has four coefficient rows and a final bias word.

## Rendering coverage

- The packet supports 2D affine transforms, rectangular and rounded box clips, open-axis and polygon clips, solid and decorated SDF quads, sprites, external textures, rasterized monochrome and color glyphs, SVG icons, and nested `SrcOver` isolated layers with color matrices. Crops include visible paint outside a layer's bounds hint. Glyph coverage comes from the shared Fret rasterizer. Atlas pages are 1,024 texels square, with raster content capped at 1,022 texels per side to leave gutters. Subpixel RGB glyph masks return `FRET_ERR_UNSUPPORTED`. Glyph residency is frame-local, and the text path is for screen-space rendering.
- The bundled blur path copies the current root color, records separable Gaussian passes, and replaces the covered region with an opacity-weighted result. It requires a single-sample copyable color attachment and supports a physical blur radius up to 64 pixels. Backdrop inside an isolated layer or after a visible inline host slot returns `FRET_ERR_UNSUPPORTED`. A host scene rendered before the packet can contribute to the capture.
- Projective or 3D transforms and isolated blend modes other than `SrcOver` return `FRET_ERR_UNSUPPORTED`. A `RenderSlot` inside an isolated layer also returns `FRET_ERR_UNSUPPORTED`. Preparing a text run requires its font to resolve before glyph ink bounds are known. A missing font or malformed draw-list state returns `FRET_ERR_INVALID_ARGUMENT`. Host textures, slot drawing, and custom materials require host-side registration. The built-in modules cover SDR linear blending and hardware sRGB transfer. The `fret-wgpu` renderer's HDR calibration, software color transfer, and damage reuse are outside this packet contract.
- Builder-owned arrays reuse capacity and take the session allocator when provided. Shared glyph and vector rasterizers use their own Rust scratch allocations. The packet emits all required atlas content on every successful frame.
