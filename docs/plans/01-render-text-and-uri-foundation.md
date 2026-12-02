# Plan 01: Render Zero-Alloc Streams, Filters, Sprite/NineSlice, Parley Typography & Pluggable Resource URIs

- **Priority**: P0 (Foundation Spine 1/4 — Serial)
- **Status**: In Progress
- **Owning ADRs**: [ADR-0004](../adr/0004-drawlist-and-lean-wgpu-pipeline.md), [ADR-0005](../adr/0005-incremental-layout-text-ime-and-a11y.md), [ADR-0008](../adr/0008-theming-i18n-assets-and-sandbox.md)
- **Crates**: `fret-render`, `fret-wgpu`, `fret-core` (`text/`, `paint.rs`, `surface`), `fret-data` (`asset.rs`, `blueprint.rs`, `schema.rs`, `sandbox.rs`, `patch/style.rs`)

---

## 1. Zero-Alloc `DrawList` Side-Tables & Shared `SurfaceMapping`
1. **Flatten `BoxShadow` & `GradientStop` storage inside `DrawList`**:
   - Add reusable `box_shadows: Vec<BoxShadow>` and `gradient_stops: Vec<GradientStop>` side-tables inside `DrawList` (`clear()` retains backing capacity).
   - Store a compact `Copy` `QuadDecorationRecord` referencing `(shadow_start, shadow_count)` and `(stop_start, stop_count)` so `extract_draw_list` never calls `QuadDecoration::clone()` or allocates on quads with `3..=8` shadows or `5..=8` gradient stops.
   - Provide slice/view accessors for `fret-wgpu` geometry packing.
2. **Share pure-data `SurfaceMapping` from `fret-render`**:
   - Sink pure coordinate-mapping data (`SurfaceMapping`) into `fret-render` and re-export from `fret-core` so `fret-core`, `fret-wgpu`, and `fret-a11y` share one source of truth.

## 2. GPU Renderer Extensions (Strictly `<= 5` Built-In `.wgsl` Files)
1. **Device-supported MSAA (`1 | 2 | 4 | 8`)**:
   - Validate `PassTargetKey::with_sample_count` against actual device/format `MULTISAMPLE_X2`/`X4`/`X8` feature flags instead of hardcoding `{1, 4}`.
2. **`TextureSamplerDesc::anisotropy_clamp: u16`**:
   - Add `anisotropy_clamp` (default `1`), validated/clamped safely to WebGPU/wgpu constraints (`1..=16`, forced to `1` unless linear filtering + mipmapping are enabled).
3. **4×5 `ColorMatrix` Layer Filter & `BackdropBlur` Saturation (`external_texture.wgsl`)**:
   - Add `ColorMatrix { rows: [[f32; 5]; 4] }` in `fret-render` with `IDENTITY`, `grayscale`, `saturate`, `brightness`, `contrast`, `hue_rotate`, `sepia`, and `concat`.
   - Store `color_matrices: Vec<ColorMatrix>` in `DrawList` referenced by optional `ColorMatrixId(NonZeroU32)` on `DrawCmd::PushLayer` (keeping `size_of::<DrawCmd>() <= 64`), and sparse `color_matrix` on `UiTree` (isolating non-identity layers).
   - Apply the 4×5 matrix in linear unpremultiplied space inside `external_texture.wgsl` (unpremultiply -> multiply + bias -> clamp non-negative alpha -> re-premultiply).
   - Add `saturation: f32` (default `1.0`) to `DrawCmd::BackdropBlur` and apply linear Rec. 709 saturation adjustment directly in `fs_backdrop` / `fs_backdrop_source` (`0` extra passes).
   - Author `.fret` `backdrop-saturation` and `filter` (`grayscale()`, `saturate()`, `brightness()`, `contrast()`, `hue-rotate()`, `sepia()`, `none`).
4. **`Sprite` Radial Cooldown Fill & `NineSlice` Axis Stretch Modes (`sprite.rs`, `sprite.wgsl`)**:
   - Add `AxisStretchMode::{Stretch, Tile, TileFit}` independently for X/Y and `omit_center: bool` for 9-slice sprites.
   - Add sparse `SpriteRadialFill { amount: f32, start_angle: f32, clockwise: bool }` packed into `TexturePaint` / `sprite.wgsl` aux records (`size_of::<NodeKind>() <= 48` preserved).
   - Mirror exact stretch/tile, `omit_center`, and radial-fill sector math identically in `fret_render::sprite::map_sprite_local_to_uv` (returning `None` for omitted center or outside sector so `AlphaHitMask` picking matches GPU pixels 1:1) and `sprite.wgsl`.
   - Author `.fret` `nine-slice-x`, `nine-slice-y`, `omit-center`, `radial-fill`, `radial-start-angle`, `radial-clockwise`.

## 3. Parley Typography, Typewriter Reveal, `TextEffect`, Enriched `TextSpan` & Themeable Editor Colors
1. **Parley typography properties**: Expose `overflow-wrap`, `word-break`, `white-space`, `word-spacing`, and `font-width` across `TextStyle`, `ResolvedTextStyle`, `TextLayoutCache`, and `.fret` schema/style.
2. **`TextOverflow::MiddleEllipsis`**: Single-line grapheme-safe middle truncation preserving prefix and suffix (e.g. file paths and extensions).
3. **Post-shaping typewriter reveal**: Add `VisibleCharsMode::{AfterShaping, BeforeShaping}` (default `AfterShaping`), `visible_chars: Option<u32>`, and `visible_ratio: Option<f32>` so dialogue reveals reuse full-paragraph line breaking without mid-word line-wrap jumps.
4. **Compact data-driven `TextEffect`**: `Wave`, `Shake`, `Pulse`, `Fade`, `Rainbow`, `Jitter` (deterministic hash on `(glyph_index, quantized_time)` with zero closures, zero RNG state, zero `Instant::now()`, neutral static fallback under `reduced_motion`, authorable via `.fret` `text-effect`).
5. **Enriched `TextSpan` & link hit-testing**: Add `font_family`, `font_style`, `background_color` (painted behind span glyph runs for fuzzy-match highlights), and `link_id` with `UiTree::text_link_at`.
6. **Themeable editor colors**: Add `caret_color`, `selection_color`, and `placeholder_color` to `TextStyle` and `.fret` schema/styles (replacing hardcoded `0.55` placeholder alpha in `TextLayoutCache::paint`, preserving sensible fallbacks when unset).
7. **Extended `TextEditConfig` & `ImePurpose`**:
   - `TextEditConfig`: `select_all_on_focus`, `deselect_on_focus_loss`, `max_length` (Unicode scalar count enforced across typing/paste/IME), `middle_mouse_paste`, `caret_blink_interval_ms`.
   - `ImePurpose`: add `Number`, `Decimal`, `Email`, `Url`, `Phone`, `Search`.

## 4. Pluggable `protocol://` Resource URIs & Tag-Aware Asset Parsing Fix
1. **Fix `crates/fret-data/src/blueprint.rs:618`**: Pass the element's `tag` into `PropSchema::lookup(tag, field)` so `texture="..."` on `sprite`/`nine_slice`/`viewport` parses cleanly as `PropExpr::Asset`, and audit/clean unused general `Asset` props in `schema.rs`.
2. **Pluggable `protocol://` `AssetUri`**: Accept valid lowercase ASCII schemes (`asset://`, `rt://`, `ninepatch://`, `atlas://`, `http://`, etc.) with safe path validation alongside canonical `@org/pkg/path` module imports; enforce fail-closed `SandboxPolicy::allow_scheme(...)`.
3. **Async `ResourceStatus::{Loading, Ready, Error}` & fallback contract**: Surface loading/ready/error status cleanly with deterministic fallback fill/texture without crashing frames.

## Acceptance Criteria
- Steady-frame zero-alloc unit test for `DrawList` reuse with `>= 5` shadows and `>= 6` gradient stops.
- Metal GPU `pixel_tests` verifying `ColorMatrix` (`grayscale`/`brightness`), `BackdropBlur` `saturation = 0.0`, `NineSlice` `Tile`/`TileFit`/`omit_center`, and `SpriteRadialFill` (CW & CCW) plus CPU `map_sprite_local_to_uv` parity.
- Unit tests for all Parley properties, `MiddleEllipsis`, `AfterShaping` `visible_chars` wrap stability, deterministic `TextEffect` + `reduced_motion`, enriched `TextSpan` highlight quads & `text_link_at`, themeable editor colors, `TextEditConfig`, `ImePurpose`, tag-aware `texture="asset://..."` parsing, `SandboxPolicy` scheme denial/allowlist, and `ResourceStatus` fallback.
- `B1` (`0` allocs, `<= 2` draws), `authored_tree_heap <= 8.35 MB`, `<= 5` WGSL, `wasm32-unknown-unknown` clean, `check_boundaries.py` green.
