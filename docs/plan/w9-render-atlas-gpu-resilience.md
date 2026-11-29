# Plan `W9`: High-Fidelity Rendering, Dynamic `GlyphAtlas`, Rounded / Oriented Clipping & Host GPU Resilience

- **Status**: `[PLANNED]`
- **Prerequisite**: `W8` (`[DONE]`)
- **Owning ADRs**: [ADR-0001](../adr/0001-hostless-topology-and-budgets.md), [ADR-0004](../adr/0004-drawlist-and-lean-wgpu-pipeline.md), [ADR-0010](../adr/0010-performance-registries-and-non-goals.md)
- **Reference Patterns**: `repo-ref/zed/crates/gpui_wgpu` (`wgpu_atlas.rs`, `wgpu_renderer.rs`, `shaders.wgsl`), `repo-ref/nara` (`ADR-003`, `examples/shared-viewport/`, `nara_render/src/gpu/`), `repo-ref/godot` (`control.cpp`), `repo-ref/RmlUi` (`Element.cpp`, `ComputeProperty.cpp`)

> [!IMPORTANT]
> Execute cleanly `Part 1 -> Part 3` on `main`, landing **one clean, independently verified commit per Part**.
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

## Part 3: Fractional-DPI Pixel Snapping, Rounded & Oriented Clipping, Rich Shadows & Samplers (`fret-render` + `fret-core` + `fret-wgpu`)

1. **Edge-matched physical-pixel snapping at fractional DPI (125% / 150%)**:
   - For unrotated `ScreenOverlay` quads, 1px borders, dividers, carets, and underlines, compute edge-matched physical pixel alignment (`bottom_right.round() - top_left.round()`, clamping positive border widths to `>= 1` physical pixel) so fractional DPI & flex splits never blur 1px hairlines or open seams between adjacent panels.
   - Keep `WorldSpace3D` and animated/rotated transforms un-snapped so smooth subpixel motion stays jitter-free.
2. **Rounded-rect child & texture clipping + true oriented/rotated clip planes**:
   - Extend `DrawCmd::PushClip` / per-instance clip descriptors with optional `corners: [f32; 4]` (rounded-rect SDF clip mask in `sdf_quad.wgsl`, `glyph.wgsl`, `sprite.wgsl`, `external_texture.wgsl`), and add `corners: [f32; 4]` to `Sprite` & `ExternalTexture` so rounded cards, rounded scroll lists, rounded popovers, and rounded avatars/viewports clip cleanly without custom materials.
   - Replace `transformed_bounds` AABB inflation for rotated/projective `PushClip` with true oriented clip-space coordinates (passing local clip inverse/planes per clipped instance or scoped transform clip), fixing both rotated-clip leakage and projective `PushClip` silently turning into a no-op!
3. **Rich `SdfQuad` shadows, HiDPI 9-slice scale & extended texture samplers**:
   - Extend `SdfQuad` shadow parameters from scalar `shadow_blur` to compact `(shadow_offset: [f32; 2], shadow_spread: f32, shadow_blur: f32, shadow_color: Color)` (supporting elevation drop shadows, spread rings, and colored focus glows in `sdf_quad.wgsl`).
   - Add optional `inset_scale: f32` (default `1.0`) on `NineSliceInsets` so 2x/HiDPI sprite atlases render 9-slice borders at exact logical thickness.
   - Support `Repeat` address mode and `Linear` mipmap filtering options on `Sprite` / `ExternalTexture` descriptors for tiled backgrounds and downscaled asset thumbnails.
4. **GPU Pixel Tests (`crates/fret-wgpu/tests/pixel_tests.rs`)**:
   - 125% and 150% DPI 1px border & adjacent panel seam pixel tests;
   - Rounded container clipping child quads, text, and `ExternalTexture` inside corner radius (zero corner bleed);
   - Rotated `45°` clip container clipping children strictly along the rotated edges (not the inflated AABB);
   - Offset colored drop shadow, 2x HiDPI 9-slice border thickness, and repeating texture tiling pixel tests.

---

## Verification Gates

Run all standard workspace, `fret-a11y`, `vello`, `complex-scripts`, `clippy`, `rustdoc`, `wasm32`, `kits`, `benches/fret-bench`, and `python3 tools/check_boundaries.py` (`WGSL <= 5`) gates, then mark `W9` `[DONE]` in `docs/development-plan.md`.
