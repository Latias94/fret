# Plan `W9`: High-Fidelity Rendering, Compositing (`SaveLayer`), Rotated/3D AA, Dynamic `GlyphAtlas`, `BoundsTree`/`Vello` & Host GPU Resilience

- **Status**: `[NEXT]`
- **Prerequisite**: `W8` (`[DONE]`)
- **Owning ADRs**: [ADR-0001](../adr/0001-hostless-topology-and-budgets.md), [ADR-0004](../adr/0004-drawlist-and-lean-wgpu-pipeline.md), [ADR-0010](../adr/0010-performance-registries-and-non-goals.md), [ADR-0011](../adr/0011-design-system-ui-state-and-composability.md)
- **Reference Patterns**: `repo-ref/zed/crates/gpui_wgpu` (`wgpu_atlas.rs`, `wgpu_renderer.rs`, `shaders.wgsl`, `bounds_tree.rs`), `repo-ref/nara` (`ADR-003`, `examples/shared-viewport/`, `nara_render/src/gpu/`), `repo-ref/godot` (`control.cpp`), `repo-ref/RmlUi` (`Element.cpp`, `ComputeProperty.cpp`), `repo-ref/flutter` (`layer.dart`), `repo-ref/bevy` (`ui.wesl`, `gradient.rs`)

> [!IMPORTANT]
> Execute cleanly `Part 0 -> Part 4` on `main`, landing **one clean, independently verified commit per Part** (Part 0 closes all `[P0]`/`[P1]` findings from the `W8` adversarial review before starting `W9` rendering work).
> Hard invariant: built-in shaders in `crates/fret-wgpu/src/shaders/` MUST stay **`<= 5` `.wgsl` files**!

---

## Part 0: `W8` Adversarial Review Closure (`fret-core` + `fret-data` + `fret-a11y` + `fret-widgets` + `fret-host` + `kits/`)

Close all verified `[P0]` blocking bugs and `[P1]` edge-case regressions found in the `0188f69..03ec9d8` review before beginning Part 1:

1. **`[P0]` Blockers — `DragNumber` Live Typing, IME Blur Soft-Lock & `.fret` `style` A11y Parsing**:
   - **Restore `DragNumber` live typing (`crates/fret-widgets/src/primitives/number.rs:127-141,464-508`, fixing `editor --features vello -- --headless` panic at `crates/fret-host/examples/editor/headless.rs:515`)**: emit `EditPhase::Begin` (once) and `EditPhase::Live` whenever typed input parses validly to a new value, while preserving invalid/out-of-range drafts as `PseudoState::INVALID` without mutating the model, `EditPhase::Commit` on `Enter`/blur, and `EditPhase::Cancel` (restoring pre-edit value) on `Escape`. Also clear `number_drafts`/`PseudoState::INVALID`/feedback label in `cancel_interrupted_number` when disabled or made read-only mid-draft.
   - **Fix OS window blur during active IME preedit (`crates/fret-core/src/input/keyboard.rs:137-247`, `crates/fret-host/src/session/driver.rs:633-636`, `input.rs:42,103-122`)**: commit or cleanly end pending `edit.composition` on `WindowFocus(false)` before `disable_ime()` AND allow empty `ImePreedit { text, .. } if text.is_empty() && composing` even when `!window_has_focus(root)` so editors never soft-lock. Gate `KeyDown` and `clipboard_key` mutations on `window_has_focus(root)` so unfocused preserved sessions cannot be mutated by stray keys.
   - **Fix `.fret` `style` / `state` declarative A11y & string parsing (`crates/fret-data/src/blueprint.rs:246-251,348-361,406-409`, `crates/fret-core/src/tree.rs:245-247`)**: add `labelled-by`, `described-by`, `aria-label`, `role`, and `cursor` to `TEXT_FIELDS` (so `style "text_input:invalid" { described-by "#error"; }` and `#facade` / `"50%"` parse cleanly without hex-color/unit corruption), avoid hard-failing `#id` strings in `state`, add `min-width`/`max-width`/`min-height`/`max-height`/`line-height`/`letter-spacing` to `TYPED_FIELDS`, and support `aspect-ratio: "auto"` reset.
2. **Text Editing, `SECRET` Redaction, BiDi & Multi-Click Polish (`fret-core` + `fret-host`)**:
   - Include `line.metrics().offset` in `CachedTextLayout::text_x` (`crates/fret-core/src/text/cache.rs:77-86`, `geometry.rs:159-176`) so overflowing RTL / right-aligned `edit_scroll` pans and clamps cleanly.
   - Harden `SemanticsFlags::SECRET`: redact `UiTree::text_for_range_utf16` (`text/ime.rs:186-189`), disable word-boundary `Ctrl/Alt+Backspace`/`Delete`/`Arrow` on `SECRET` fields (`text/edit.rs:553,647`), and clear `EditHistory` on blur for `SECRET` fields (`edit.rs:275,462-489`).
   - Fix `grapheme_floor` caret trap on visual arrow moves (`text/edit.rs:564`) when Parley splits a `unicode-segmentation` grapheme across span/BiDi boundaries.
   - Sanitize `\n`, `\r`, `\u{2028}`, `\u{2029}`, `\u{0085}`, `\u{000B}`, `\u{000C}` on single-line inputs consistently across `paste_text`, `TextCommit`, `ImePreedit`, `replace_text_in_range_utf16`, and `edit_semantic_text_utf16` (`text/edit.rs:406-409`, `text/ime.rs:76-264`).
   - Fix selectable read-only `Text`/`RichText` (`keyboard.rs:118-122,197-243`, `text/gestures.rs:70-76`, `edit.rs:220`, `pointer.rs:485`, `layout.rs:644-649`): stop hijacking app `Keymap`s, `ScrollView` keys, and gamepad navigation; avoid selecting-to-end on first `Shift+click`; clear selection on blur; refresh geometry on click before first paint.
   - Fix multi-click, modifiers & caret blink (`input/pointer.rs:350-523`, `input/gestures.rs:88-133,189-194`, `input/mod.rs:567-568`, `text/edit.rs:534-614`, `text/cache.rs:814-819`): clear `last_click` on empty-space/disabled/backdrop/right/middle clicks; suppress `DoubleClick` on `Shift+click`; include `is_text_selectable` in `owns_activation`; reject unrecognized shortcut modifiers on editor arrow/delete keys; align `edit_scroll` gating across paint/IME/a11y; clear `last_reveal` on blur/begin; gate `blink_target()` on `can_interact_in(..., Interaction::Read)`.
3. **Input Modifiers, Surface/Layer Focus, Multi-Root & Disabled Cursors (`fret-core` + `fret-widgets` + `fret-host`)**:
   - Require `!stroke.modifiers.shortcut()` (plus `repeat: false` in `pick_input`) for `Escape` cancel in `is_cancel` (`controls.rs:684-696`), `VisualInspector::pick_input` (`inspector.rs:801-814`), and `driver.rs:919-924`.
   - Gate `keymap.pending.take()` and `switch_device` on `self.is_available(root)` (`keyboard.rs:94-107,164-187`).
   - Store `surface: Option<NodeId>` in `ReturnFocus` and rewrite return targets across surfaces in `layers.rs:48-52,192-208,321-378` so sub-root `Modal` focus restoration works whether the sub-root layer stays open or closes first.
   - Guard multi-root `PointerCancel` (`input/mod.rs:709-718`) so it never clears another surface's pointer position, hover, or button state.
   - Tighten `Right Alt + Shift + <digit/punct>` non-AltGr classification (`crates/fret-host/src/session/key.rs:67-76,126-140`, requiring `mods.ctrl` on Windows and avoiding Shift-only false positives on Linux).
   - Display `cursor` styles (e.g. `cursor: not-allowed`) when hovering `:disabled` elements (`hover.rs:195-198,227-263`) without activating `:hover` interaction.
4. **Leaf Text Clipping, Scroll Physics, Touch Routing & `NativePopup::measure` (`fret-core` + `fret-host`)**:
   - Enforce `overflow` / `overflow-x` / `overflow-y` clipping for non-editable `Text` and `RichText` leaf nodes (`paint.rs:81-85,166-208`, `text/cache.rs:821-831`).
   - Fix touch scroll routing & physics: prevent `route_touch_scroll` from hijacking child `DragNumber`, `SplitPane`, and `DragSource` touch drags (`pointer.rs:427-439`, `capture.rs:123-135`); allow wheel and touch scrolling over disabled descendants inside enabled `ScrollView`s (`pointer.rs:398-409`); fix touch overscroll zero-delta/reverse-drag teleport by unwinding overshoot before scrolling and preserving overshoot on zero delta (`layout/scroll.rs:180-191`); avoid phantom flick velocity from initial slop crossing (`capture.rs:16-35,171-189`); guard `scroll_into_view` against `Display::None`/`HIDDEN` targets and mask `delta` by `scroll_axes()` before stopping scroll motion (`scroll.rs:82-91`, `focus.rs:719-768`).
   - Call `ui.flush_mounts(app.frame_mounts(self.surface))` in `NativePopup::measure` (`crates/fret-host/src/session/popup.rs:42-64,289-305`) so OS popup windows size to flushed content.
5. **AccessKit Projection, `fret-table`, Roving Focus & WAI-ARIA Primitives (`fret-core` + `fret-a11y` + `fret-widgets` + `kits/`)**:
   - Fix `fret-table` / `NodePool` AccessKit `size_of_set` (`kits/fret-table/src/mount.rs:290-312`, `crates/fret-widgets/src/virtual_list.rs:475-498`, `crates/fret-a11y/src/lib.rs:982-990`): place `size_of_set` on containers (`Table` = `row_count`, `Row` = `column_count`, virtual list container = `item_count`) instead of publishing `row_count` onto `Row` where `Cell::size_of_set_from_container()` inherits it.
   - Split visually non-adjacent same-direction BiDi runs in `shape_runs` (`crates/fret-core/src/text/semantics.rs:89-94,176-193`) so AccessKit `character_positions` remain monotonic and bounding rects never invert (`x1 < x0`).
   - Include `self.is_modal_container(id)` in pointer focus resolution (`input/pointer.rs:450-460`) and `walk_tab` (`behaviors/focus.rs:544-589`) so clicking inside a 0-focusable-children `Modal` does not blur focus or strand `Tab`.
   - Wire hover-to-open and hover-sibling-to-close for nested `Menu` submenus (`crates/fret-widgets/src/primitives/menu.rs`, `controls.rs:425-478`) using `fret-core`'s safe-triangle `submenu_hover`.
   - Fix roving `FocusScope` edge cases (`tabs.rs:353-380`, `focus.rs:497-508,548-632`): closing the last enabled tab must not select a disabled tab or trap `restore_focus` inside `strip`, and `walk_tab` must advance cleanly when focus sits on a non-member focusable descendant inside a roving scope.
   - Fix `SplitPane` (`crates/fret-widgets/src/primitives/range.rs:203-263,486-493,820-847,932-959,1033-1038`): compute `Split::extent()` from container inner extent minus divider and avoid empty gaps at `ratio == 0.0` / `1.0` with finite opposing `max_size`; call `set_control_activation(..., true)` on `SplitPane` / `Slider` / `ScrollBar`.
6. **Tests**: Focused regressions covering every item above PLUS mandatory execution of `cargo run -p fret-host --example editor --features vello -- --headless`, `cargo run -p fret-wgpu --example embedded_3d_sandbox -- --headless`, and `cargo run --release -p fret-host --example live_hud -- --headless`.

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
