# Plan `W9`: High-Fidelity Rendering, Compositing (`SaveLayer`), Rotated/3D AA, Dynamic `GlyphAtlas`, `BoundsTree`/`Vello` & Host GPU Resilience

- **Status**: `[PLANNED]`
- **Prerequisite**: `W8` (`[DONE]`)
- **Owning ADRs**: [ADR-0001](../adr/0001-hostless-topology-and-budgets.md), [ADR-0004](../adr/0004-drawlist-and-lean-wgpu-pipeline.md), [ADR-0010](../adr/0010-performance-registries-and-non-goals.md)
- **Reference Patterns**: `repo-ref/zed/crates/gpui_wgpu` (`wgpu_atlas.rs`, `wgpu_renderer.rs`, `shaders.wgsl`, `bounds_tree.rs`), `repo-ref/nara` (`ADR-003`, `examples/shared-viewport/`, `nara_render/src/gpu/`), `repo-ref/godot` (`control.cpp`), `repo-ref/RmlUi` (`Element.cpp`, `ComputeProperty.cpp`), `repo-ref/flutter` (`layer.dart`), `repo-ref/bevy` (`ui.wesl`, `gradient.rs`)

> [!IMPORTANT]
> Execute cleanly `Part 1 -> Part 4` on `main`, landing **one clean, independently verified commit per Part**.
> Hard invariant: built-in shaders in `crates/fret-wgpu/src/shaders/` MUST stay **`<= 5` `.wgsl` files**!

---

## Part 1: `fret-host` Color Correctness, Shared-GPU Engine Injection & Device-Lost Recovery (`fret-host` + `fret-wgpu`)

1. **Fix `fret-host` sRGB swapchain mismatch, `ScaleFactorChanged` & `max_texture_dimension_2d`**:
   - Select an `is_srgb()` surface format when available in `HostSession::open` (and if only a non-sRGB format is available, explicitly set `ColorTransfer::Srgb` on `UiPassState` so linear RGB is NEVER written raw to an sRGB surface!).
   - Honor `WindowEvent::ScaleFactorChanged { scale_factor, inner_size_writer }` payload directly instead of discarding it and reading stale cached values.
   - Clamp surface configuration dimensions to `device.limits().max_texture_dimension_2d` in both `HostSession::open` and `NativeWindow::resize`.
2. **Coordinated GPU Device-Lost recovery (`fret-host`)**:
   - Ignore `wgpu::DeviceLostReason::Destroyed` during normal shutdown (do not emit false `GpuError`!).
   - On unexpected device loss (Windows TDR, driver reset, sleep/resume), trigger coordinated recovery recreating the `wgpu::Adapter`/`Device`/`Queue`, `WgpuUiRenderer`, `UiPassState`s, `VelloLayerRenderer`, and window `wgpu::Surface` configurations, plus a `HostApp::on_gpu_recovered` hook so caller-owned textures/materials re-register cleanly.
3. **External shared-GPU injection into `HostSession` (`fret-host`)**:
   - Expose a public `SharedGpuConfig` / `HostSession::with_gpu(...)` constructor allowing an embedding engine (like Nara) to supply its own `wgpu::Instance`, `Adapter`, `Device`, `Queue`, required `Features`/`Limits`, and shared error observer rather than forcing private `Default::default()` device creation.
4. **Tests**: Non-sRGB surface format configures `ColorTransfer::Srgb` and matches sRGB pixel golden; `ScaleFactorChanged` updates coordinates & scale accurately; swapchain clamps oversized dimensions to `max_texture_dimension_2d`; normal shutdown produces zero `GpuError`; simulated device-lost recovery rebuilds renderer and presents valid pixels.

---

## Part 2: Dynamic-Page `GlyphAtlas` (Zero `GlyphAtlasFull`), X-Only Subpixel Binning & Luminance-Aware Text Blending (`fret-wgpu`)

1. **Eliminate `GlyphAtlasFull` hard frame drops**:
   - Upgrade `GlyphAtlas` page size from `512×512` to `1024×1024` (clamped to device `max_texture_dimension_2d`) with **dynamic on-demand page allocation** and refcounted empty-page reclamation (reclaim unused pages when all entries drop to `strong_count == 1`), so heavy HiDPI CJK, multi-window editors, and large color emoji NEVER blank a frame with `RenderError::GlyphAtlasFull`.
2. **X-only subpixel binning (integer Y baseline)**:
   - Snap Y glyph baseline to integer physical pixels and apply quarter-pixel subpixel binning on the **X axis only** (4 variants/glyph max instead of 16), cutting glyph atlas memory pressure 4x AND keeping horizontal stems razor-sharp with Swash vertical hinting at 11–14px editor sizes.
3. **Foreground-luminance-aware text gamma/contrast (`crates/fret-wgpu/src/shaders/glyph.wgsl`)**:
   - Add DirectWrite/GPUI-style foreground-luminance-aware contrast & gamma adjustment inside `glyph.wgsl` (still 1 built-in glyph shader, `<= 5` total `.wgsl` files!) so dark-on-light and light-on-dark text achieve uniform optical weight with zero halos.
4. **GPU Tests (`crates/fret-wgpu/tests/pixel_tests.rs`)**:
   - Stress-render 1,500+ unique HiDPI CJK/emoji glyphs across multiple surfaces sharing one `WgpuUiRenderer` with zero `GlyphAtlasFull` errors and clean empty-page reclamation after surfaces close;
   - Pixel-verify dark-on-light vs light-on-dark optical weight balance and crisp 12px horizontal stems.

---

## Part 3: Fractional-DPI Pixel Snapping, Rounded & Oriented Clipping, Rich Shadows, Gradients & Samplers (`fret-render` + `fret-core` + `fret-wgpu`)

1. **Edge-matched physical-pixel snapping at fractional DPI (125% / 150%)**:
   - For unrotated `ScreenOverlay` quads, 1px borders, dividers, carets, and underlines, compute edge-matched physical pixel alignment (`bottom_right.round() - top_left.round()`, clamping positive border widths to `>= 1` physical pixel) so fractional DPI & flex splits never blur 1px hairlines or open seams between adjacent panels.
   - Keep `WorldSpace3D` and animated/rotated transforms un-snapped so smooth subpixel motion stays jitter-free.
2. **Rounded-rect child & texture clipping + true oriented/rotated clip planes**:
   - Extend `DrawCmd::PushClip` / per-instance clip descriptors with optional `corners: [f32; 4]` (rounded-rect SDF clip mask in `sdf_quad.wgsl`, `glyph.wgsl`, `sprite.wgsl`, `external_texture.wgsl`), and add `corners: [f32; 4]` to `Sprite` & `ExternalTexture` so rounded cards, rounded scroll lists, rounded popovers, and rounded avatars/viewports clip cleanly without custom materials.
   - Replace `transformed_bounds` AABB inflation for rotated/projective `PushClip` with true oriented clip-space coordinates (passing local clip inverse/planes per clipped instance or scoped transform clip), fixing both rotated-clip leakage and projective `PushClip` silently turning into a no-op!
3. **Rich `SdfQuad` Coss/Studio polish (shadows, `rim_color`, focus `ring`, `padding-box` borders, linear gradients), lightweight vector `Icon` via `GlyphAtlas`, selective backdrop blur, HiDPI 9-slice & samplers**:
   - Extend `SdfQuad` & `sdf_quad.wgsl` (keeping total built-in WGSL files `<= 5`, **0 extra nodes and 0 extra draw calls** per [`docs/design-system.md`](../design-system.md)):
     - **`padding-box` translucent borders** (stop fill from muddying `rgba(255,255,255,0.10)` hairlines) + **`border_style: Solid | Dashed`** (1-bit flag in `sdf_quad.wgsl` for empty asset reference slots & drop insertion lines);
     - **`rim_color: Color`** (`1px` top inner edge highlight reproducing Coss UI's tactile lighting inside the same quad);
     - **`ring_width: f32` + `ring_offset: f32` + `ring_color: Color`** (non-layout-shifting outer focus/selection halo with `1px` breathing gap, remaining visible even over red `:invalid` borders!);
     - **Analytical dual shadow** (tight 1px contact shadow + `(shadow_offset: [f32; 2], shadow_spread: f32, shadow_blur: f32, shadow_color: Color)`);
     - Compact 2-stop **`LinearGradient { angle, start, end }`**.
   - **Lightweight Vector `NodeKind::Icon` via `GlyphAtlas`**: rasterize Lucide-compatible 24×24 SVG stroke/fill path data directly into `GlyphAtlas` alpha pages at exact physical DPI and batch directly into `DrawCmd::GlyphRun` (**0 new WGSL shaders, 0 extra draw calls**, full `color` tinting — replacing ASCII `-`/`+`/`x` and jagged rotated chevron hacks!).
   - **Optional Overlay Backdrop Blur**: expose an opt-in pre-pass backdrop blur (`backdrop_blur: f32`) strictly for floating overlays (`Dialog` scrim, `CommandPalette`, glass `Popover` — zero cost when unused!).
   - Add optional `inset_scale: f32` (default `1.0`) on `NineSliceInsets` so 2x/HiDPI sprite atlases render 9-slice borders at exact logical thickness, and support `Repeat` address mode + `Linear` mipmap filtering on `Sprite`/`ExternalTexture`.
4. **GPU Pixel Tests (`crates/fret-wgpu/tests/pixel_tests.rs`)**:
   - 125% and 150% DPI 1px border & adjacent panel seam pixel tests;
   - Rounded container clipping child quads, text, and `ExternalTexture` inside corner radius (zero corner bleed);
   - Rotated `45°` clip container clipping children strictly along rotated edges;
   - Coss-style `padding-box` translucent hairline + `rim_color` top highlight + `ring_width` focus halo + offset colored dual shadow + built-in linear gradient;
   - `NodeKind::Icon` SVG vector rendering at 1x and 2x DPI batched inside `GlyphRun` with `color` tinting, 2x HiDPI 9-slice border thickness, and repeating texture tiling pixel tests.

---

## Part 4: Compositing Correctness (`SaveLayer`), Rotated/3D AA, `BoundsTree` & `VelloLayerRenderer` Hardening (`fret-render` + `fret-core` + `fret-wgpu` + `fret-host`)

1. **Fix single-quad border/fill opacity double-blending & rotated/3D outer-edge AA (`crates/fret-wgpu/src/shaders/sdf_quad.wgsl`, `renderer.rs`)**:
   - **Single-quad opacity bug (`sdf_quad.wgsl:71-86`)**: Composite `border` over `fill` using un-faded alphas first, THEN multiply the final quad coverage/color by `quad_opacity`, so an opaque white box with an opaque black border at `opacity = 0.5` renders black at 50% alpha (NOT washed-out gray at 75% alpha!).
   - **Rotated/3D outer-edge AA (`sdf_quad.wgsl:3-7,62-69`, `renderer.rs:893-896`)**:
     - Disable `SIMPLE_PRIMITIVE_FLAG` whenever `transform != 0` or `pass.signature.world_space` is active;
     - Expand vertex bounds by `>= 1.5` physical pixels (even when `shadow_blur == 0.0`) on transformed/3D quads so hardware rasterization never clips the outer `0.5 -> 0.0` SDF AA ramp (fixing rotated chevrons in `select.fret` and tilted 3D diegetic panels at `sample_count == 1`!);
     - Use directional gradient `length(vec2(dpdx(distance), dpdy(distance)))` instead of isotropic `max(dxy.x, dxy.y)` so grazing 3D panels stay crisp.
2. **Pre-pass Isolated Group Opacity (`SaveLayer`) & Blend Modes (`fret-render` + `fret-core` + `fret-wgpu`)**:
   - Add an opt-in isolated group compositing seam (`DrawCmd::PushLayer { opacity, blend_mode, bounds }` / `PopLayer`, emitted automatically when a container has `opacity < 1.0` with >1 overlapping child or explicit `isolation: Isolate` / non-`SrcOver` `BlendMode::{Multiply, Screen, Additive}`).
   - Render isolated groups in a pre-pass (`WgpuUiRenderer::prepare_layers(&mut encoder, ...)` — zero cost when a frame has zero isolated layers, keeping the single-pass fast path 100% intact and staying `<= 5` `.wgsl` files!), then composite the resulting layer texture in the main pass with zero child-overlap double-blending!
   - Also allow `hdr_white_scale` on `Rgb10a2Unorm` / `Rgba32Float` in addition to `Rgba16Float`.
3. **Fix `BoundsTree` & Batcher `[P0]`/`[P1]` bugs (`crates/fret-wgpu/src/{batch.rs,renderer.rs}`)**:
   - Remove the hard global `barrier` from `Pipeline::External(_)` (`batch.rs:363`) so `ExternalTexture`s batch identically to `Sprite`s without shattering all surrounding `Quad`/`Glyph` batching (and two non-overlapping instances of the same `ExternalTexture` batch into 1 draw call!).
   - Fix fractional-DPI `pixel_extent` hardware-scissor truncation (`renderer.rs:728,1177,1224`): use `ceil()` clamped to actual attachment size (or pass attachment pixel extent cleanly) so resetting scissor never clips the rightmost/bottom pixel!
   - Harden `Bounds` (`batch.rs:15-66`) against `f32` overflow (`f64` or clamped half-perimeter/area), `NaN`, and inverted rects (`min > max`); pre-filter `max_overlap` children by `child.max_key > best && bounds.overlaps(child.bounds)` (preventing `O(N^2)` stack blowup) and fall back to min-edge/max-edge split when centers coincide (fixing concentric layout degeneration); deduplicate `IDENTITY` and identical `PushTransform` matrices in `geometry.transforms` to eliminate spurious `TransformChange` barriers.
4. **Fix `VelloLayerRenderer` `[P0]`/`[P1]` bugs (`crates/fret-wgpu/src/vello_layer.rs`, `crates/fret-host/src/session/`)**:
   - Expose `VelloPrepass::remove(id)` (and `HostSession` layer eviction) so dynamic vector layers release their `wgpu::Texture` VRAM cleanly;
   - Restore `self.renderer.backend` cleanly via RAII / error recovery on any render error or dropped `VelloPrepass`, and defer `WgpuUiRenderer` texture swaps until `prepass.submitted(...)` (or roll back on failure) so failed frames never bind unrendered blank textures;
   - Guard against Cargo feature unification of `vello_gpu/text` breaking encoder transactionality (handle or reject cleanly);
   - Expose `VelloLayerRenderer::reset_and_shrink()` / `clear()`, use bucketed/padded backing textures with sub-`UvRect` to eliminate 1px resize churn, and support configurable `Rgba8UnormSrgb` / `Rgba16Float` / optional depth-buffer & mipmapped 3D sampling.
5. **GPU Pixel & Regression Tests (`crates/fret-wgpu/tests/pixel_tests.rs`)**:
   - Opaque white box + opaque black border at `opacity = 0.5` has exact 50% black border pixels (zero gray bleed);
   - Isolated group opacity (`PushLayer { opacity: 0.5 }`) over two overlapping colored children produces exact uniform 50% composited alpha (zero double-blend seam);
   - Rotated `45°` quad and tilted 3D panel at `sample_count == 1` show smooth antialiased outer edge pixels;
   - Two non-overlapping `ExternalTexture`s between `Quad`s do NOT shatter `Quad` batching;
   - Degenerate concentric & huge-coord `BoundsTree` stress test + `VelloPrepass` drop/error recovery & `remove(id)` test.

---

## Verification Gates

Run all workspace, `fret-a11y`, `vello`, `complex-scripts`, `clippy`, `rustdoc`, `wasm32` (including `-p fret-a11y`), `kits`, `benches/fret-bench`, and `python3 tools/check_boundaries.py` (`WGSL <= 5`) gates, then mark `W9` `[DONE]` in `docs/development-plan.md`.
