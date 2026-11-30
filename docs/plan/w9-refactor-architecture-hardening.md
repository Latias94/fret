# Plan `W9-Refactor`: Fearless Mid-Layer Architecture Hardening (`fret-host` GPU Ownership, `fret-wgpu` Explicit Render Contracts, `fret-core` Invariant Hubs)

- **Status**: `[NEXT]`
- **Prerequisite**: `W9` (`[DONE]`)
- **Owning ADRs**: [ADR-0001](../adr/0001-hostless-topology-and-budgets.md), [ADR-0004](../adr/0004-drawlist-and-lean-wgpu-pipeline.md), [ADR-0005](../adr/0005-incremental-layout-text-ime-and-a11y.md), [ADR-0007](../adr/0007-unified-input-focus-keymaps-and-dnd.md), [ADR-0009](../adr/0009-extension-boundaries-testing-macros-and-ecosystem.md), [ADR-0011](../adr/0011-design-system-ui-state-and-composability.md)

> [!IMPORTANT]
> **Scope & Philosophy**: Keep Fret's validated 7-crate hostless topology, SoA `slotmap` core, `PathId` DAG, `DrawList` boundary, `<= 5` built-in `.wgsl` shader cap (`5 / 5` currently in use), `<= 12` orthogonal primitives, `unsafe_code = "forbid"`, and zero core proc-macros completely intact. Refactor fearlessly *inside* `fret-host`, `fret-wgpu`, `fret-render`, and `fret-core` with zero backwards-compatibility shims to eliminate the three structural causes behind recurring `[P0]`/`[P1]` bugs before `W10` and `W11`.
>
> Execute cleanly **`Part 1 -> Part 3`** on `main`, landing **one clean, independently verified commit per Part**.

---

## Part 1: `fret-host` Explicit GPU Ownership & Safe Device-Lost Lifecycle (`fret-host`)

Root cause eliminated: conflating Fret-owned GPUs with engine-injected shared GPUs (`HostSession::with_gpu`) and reconfiguring stale `wgpu::Surface`s on a replacement `wgpu::Device`.

1. **Explicit GPU Ownership Model (`crates/fret-host/src/session/gpu.rs`, `mod.rs`, `driver.rs`)**:
   - Split GPU lifecycle management into an explicit ownership policy (`GpuOwnership::Owned(GpuRequirements)` vs `GpuOwnership::External`), preserving `HostSession::with_gpu(...)` ergonomics for embedding engines (e.g., Nara) while guaranteeing **whoever creates the `wgpu::Device` owns its recovery**:
     - For `Owned`: `HostSession` creates/recreates `wgpu::Instance`, `Adapter`, `Device`, `Queue`, and owns `on_uncaptured_error` / `set_device_lost_callback`.
     - For `External`: `HostSession` **never** silently forks a private `Device`/`Queue` on runtime loss or already-lost startup. Expose an explicit engine recovery hook (e.g. `HostApp::recover_shared_gpu(&mut self, ...) -> Option<SharedGpuConfig>` or equivalent replacement API) and route already-lost startup through the same recovery + `HostApp::on_gpu_recovered` contract rather than silently running on a split device.
2. **Strict Vulkan / DX12 / Metal Safe Surface & Instance Recreation (`gpu.rs:244-282`, `window.rs:318-325,495`, `driver.rs:429-432,774-788,861-891`)**:
   - Follow the strict drop-before-recreate sequence during recovery:
     1. Drop all old `window.surface`s, old `VelloLayerRenderer`, old `WgpuUiRenderer`, and old `self.gpu` **first** (so DXGI releases flip-model swapchains and Vulkan never passes an old-device `VkSwapchainKHR` to a new `VkDevice`);
     2. Recreate `self.instance` (when `Owned`) or request replacement `SharedGpuConfig` from the host engine (when `External`);
     3. Recreate every live window's (and live native popup's) `wgpu::Surface` via `instance.create_surface(window.window.clone())` before calling `surface.configure(&new_gpu.device, &config)`;
     4. Rebuild `WgpuUiRenderer`, `VelloLayerRenderer`, and per-window `UiPassState`s, then notify `HostApp::on_gpu_recovered`.
   - Guard against recovery storms and mid-loss races:
     - Add exponential backoff cooldown and a consecutive immediate-loss circuit breaker in `Driver::recover_gpu` (do not immediately loop infinitely if a replacement device dies inside `on_gpu_recovered` or the very next `redraw`);
     - Skip `surface.configure` in `HostSession::open` when `gpu.errors.is_lost()` (matching `NativeWindow::resize`);
     - Check `gpu.errors.is_lost()` **before** `validation.pop()` in `redraw()` so a mid-frame device loss does not spuriously close open `NativePopup`s or abort pending dock transfers;
     - Recover poisoned locks via `unwrap_or_else(PoisonError::into_inner)` in `DeviceErrorState`.
3. **Fix `ScaleFactorChanged` & Standalone `live_hud` Parity (`window.rs:298-316`, `popup.rs:298-310`, `driver.rs:897-900`, `examples/live_hud/{gpu,window}.rs`)**:
   - In `NativeWindow::scale_factor_changed`, skip `inner_size_writer.request_inner_size` when `self.popup.is_some()` and only invoke `request_inner_size` when the platform-proposed size actually exceeds `max_texture_dimension_2d` (preventing `NativePopup` size desync, Windows fullscreen-exit double-scaling, and fractional-DPI ±1px drift); call `self.sync_popups(event_loop, id)` on owner DPI change.
   - Align standalone `examples/live_hud` with `ColorTransfer::Srgb` fallback on non-sRGB swapchains, `max_texture_dimension_2d` clamping, and `ScaleFactorChanged` payload handling.
4. **Tests**:
   - Live-surface recovery test exercising non-empty `windows` (verifying old surfaces are dropped before new `Instance`/surfaces are created and configured, and post-recovery frames present valid pixels);
   - `HostSession::with_gpu` runtime loss & already-lost startup tests verifying Fret never forks a private device and cleanly adopts the engine-provided replacement via the recovery hook + `on_gpu_recovered`;
   - Consecutive-loss backoff/circuit-breaker test, mid-frame loss preserving open popups/dock state, and `ScaleFactorChanged` `NativePopup` + fullscreen-exit regression tests.

---

## Part 2: `fret-wgpu` & `fret-render` Explicit Render Contracts & `renderer.rs` Modular Split (`fret-render` + `fret-core` + `fret-wgpu` + `docs/`)

Root cause eliminated: implicit bit/pipeline overloading across `glyph.wgsl`, `external_texture.wgsl`, `sdf_quad.wgsl`, `PixelSnap`, and a `1,947 LOC` monolithic `renderer.rs`.
**Hard invariant**: `crates/fret-wgpu/src/shaders/` MUST remain strictly **`<= 5` `.wgsl` files** (`5 / 5` — use multiple `@fragment` entry points inside existing `.wgsl` files where needed, never add a 6th `.wgsl` file!). Keep `fret_render::QUAD_SHADER_PRELUDE` (and `fret_wgpu::renderer::QUAD_SHADER_PRELUDE` re-export) in exact byte-for-byte sync with `Globals` and `QuadInstance`.

1. **Split `crates/fret-wgpu/src/renderer.rs` (`1,947 LOC`) into Cohesive Submodules**:
   - Decompose `renderer.rs` into clean focused internal modules (each target `<= 600 LOC`), e.g., `renderer/mod.rs` (public types & thin facade), `renderer/prepare.rs` (draw-list traversal, geometry & batch preparation), `renderer/record.rs` (render pass recording & staging), and `renderer/snap.rs` (unified screen-space snapping & transform/clip math), keeping all existing public APIs clean and concise.
2. **Explicit `GlyphMaskKind`, Perceptual sRGB Text Weight, Bounded `GlyphAtlas` & Strict SVG 1.1 Icon Parser (`atlas.rs`, `atlas/icon.rs`, `shaders/glyph.wgsl`, `renderer/layers.rs`)**:
   - Introduce an explicit mask-kind encoding (`MonochromeText` vs `ColorBitmap` vs `LinearIcon`) in `QuadInstance` (`params[2]`) so `NodeKind::Icon` masks **bypass `glyph_coverage` completely** in `glyph.wgsl` (eliminating white-icon erosion to `0.214` and dark-icon +57% bloat on sRGB swapchains while staying batched in `GlyphRun`).
   - Fix `glyph.wgsl` monochrome text optical weight: convert foreground luminance to **perceptual sRGB lightness** (`linear_to_srgb(luminance)`) instead of raw linear `Y` so dark-mode text dimmer than `#BCBCBC` (`#A1A1AA`, `#60A5FA`, `#F87171`) thins cleanly instead of bloating; propagate sRGB display-intent into linear `Rgba16Float` `SaveLayer` targets so text weight never pops when opacity crosses `1.0`.
   - Fix `GlyphAtlas::tile`: gate integer Y snapping on an explicit `snap: bool` (`!world_space && is_pure_translation && !resampled`) so zoomed, oversized, rotated, projective, and `WorldSpace3D` text never suffers vertical staircase jitter.
   - Bound `GlyphAtlas` memory: add a configurable page/VRAM budget with eviction/compaction fallback (avoiding unbounded VRAM exhaustion when transient glyphs share pages with long-lived UI chrome), drop permanent full-page CPU `pixels: Vec<u8>` mirrors after GPU upload, and clear `state.glyph_pins` on `UnsupportedColorFormat` error paths.
   - Replace `zeno::SvgCommands` in `crates/fret-wgpu/src/atlas/icon.rs` with a small, strict, spec-compliant SVG 1.1 path parser feeding `zeno::PathBuilder` directly — supporting scientific notation (`1e-4`), proper `S`/`s`/`T`/`t` reflection after non-curve commands (using `cur_point` per SVG 1.1 §8.3.6/§8.3.7), zero-radius arcs (`rx == 0` / `ry == 0` -> straight `LineTo` per SVG §F.6.2), and rejecting truncated commands cleanly.
3. **Production `BackdropBlur` (Multi-Pass Smooth Blur, Coverage Replacement & Parent-Scene Capture for Isolated Overlays) (`fret-render`, `fret-core/src/paint.rs`, `renderer/{backdrop.rs,layers.rs,resources.rs}`, `shaders/external_texture.wgsl`)**:
   - Add `opacity: f32` to `DrawCmd::BackdropBlur` and emit/capture overlay `BackdropBlur` against the **enclosing parent scene/backdrop** (never inside the freshly cleared transparent isolated `SaveLayer`!), so fading glass `Modal` / `Popover` / `Menu` overlays blur the actual scene behind them and fade smoothly with `opacity`.
   - Replace `PREMULTIPLIED_ALPHA_BLENDING` on `BatchResources::Backdrop` with coverage-weighted replacement `lerp(dst, blur, coverage)` so translucent backdrops neither double-blend nor leak sharp unblurred pixels; linearize software-sRGB (`target_encoding == 2u`) backdrops before blurring and re-encode cleanly.
   - Replace the stretched 3×3 9-tap `blur_at` with a smooth multi-pass Kawase / separable downsample+upsample pre-pass (using additional `@fragment` entry points inside `external_texture.wgsl` — **0 new `.wgsl` files**!) so real frosted-glass radii (`12–32px` at `2×` DPI) render smoothly with zero 9-copy ghosting.
   - Also validate `texture.dimension() == TextureDimension::D2` and record `attachment_size` in `BackdropState`.
4. **HDR `BlendMode::Screen`/`Multiply`, Unified `ScreenSnapContext`, Clip Narrowing, Thin-Quad AA & `Isolation::Auto` (`fret-core/src/paint*`, `renderer/{clip.rs,quad_style.rs,resources.rs}`, `shaders/{external_texture.wgsl,sdf_quad.wgsl,sprite.wgsl}`)**:
   - **HDR Blend Modes**: compute `BlendMode::Screen` and `BlendMode::Multiply` attenuation factors (`1 - S`, `Sa - S`) in **unscaled SDR linear space** before applying `globals.hdr_white_scale` to the additive/emissive source term (eliminating pitch-black white-over-white `Screen` and doubled-brightness `Multiply` at `hdr_white_scale != 1.0`).
   - **Unified Screen-Space Snapping & Clip Narrowing**:
     - Introduce a unified `ScreenSnapContext` using translation-invariant rounding (`(v * scale + 0.5).floor() / scale`) that preserves a **`>= 1` physical pixel floor** for positive thin quads (preventing `0.7px` Parley underlines and `0.5px` hairlines from vanishing at `125%` DPI) AND consistently snaps axis-aligned `SdfQuad`, `PushClip`, `BackdropBlur`, `Sprite`, `ExternalTexture`, and `Icon` bounds (eliminating 1px bleed/gap desync at `125%`/`150%` DPI);
     - Intersect `ClipState::rect` with conservative transformed bounds inside `clip_shape` for rounded and oriented `PushClip`s (eliminating ghost focus rings on scrolled-off inputs, restoring CPU culling inside rounded `ScrollView`s, tightening `PushLayer` texture bounds, and eliminating false `BoundsTree` overlaps), and check `surface.w <= 0.0` in `outside_clip` (syncing `fret_render::QUAD_SHADER_PRELUDE`!).
   - **`sdf_quad.wgsl` Thin-Line AA & Style Polish**:
     - Compute SDF AA pixel scale from smooth `dpdx(p)` / `dpdy(p)` projected along the analytical SDF normal (eliminating medial-axis derivative cancellation on `<= 2px` scrolled/rotated hairlines);
     - Fix zero-offset focus ring 0.75-alpha seam (disjoint coverage addition at `ring_offset == 0.0`), make contact shadow rules continuous (no pop-in when alpha changes from `0.5` to `0.49` or when `spread < 0` hides the caster), sanitize `quad_outset` decoration fields (`paint.rs:314-330`) and `NineSliceInsets.{left,right,top,bottom}` (`renderer.rs:1125-1138`) against `NaN`/`Inf`, and avoid uploading dead clip auxiliary records for culled textures.
   - **`Isolation::Auto` Self-Paint & Single-Node Multi-Command Overlap (`paint.rs:202-214,358-429`, `paint/isolation.rs:30-62`)**:
     - Include a container's own painted background/border footprint when checking overlap with 1+ children (so `box bg="#222" opacity=0.5 { text "Save" }` and `box bg="#222" opacity=0.5 { icon; text }` isolate cleanly instead of double-blending!), AND isolate a single leaf node emitting 2+ overlapping commands (`Text`/`RichText`/`Icon`/`Sprite`/`Viewport`/`Custom` with non-transparent background/border and `opacity < 1.0`).
     - Skip allocating/clearing `Rgba16Float` textures for empty or `opacity <= 0.0` `PushLayer` scopes.
5. **Vello Scratch Pool, Staging Warm-Hit, Crate Packaging & Docs (`crates/fret-wgpu/Cargo.toml`, `vello_layer/target.rs`, `renderer.rs`, `docs/`)**:
   - Cache `TargetConversion::raster` by `wgpu::Extent3d` (cleared on `reset_and_shrink`) so multiple dirty Vello layers of differing bucket sizes do not thrash GPU allocations per frame;
   - Avoid marking `awaiting_staging_submission = true` on 0-byte warm cache hits in `prepare_with_staging`;
   - Add `exclude = ["tests/"]` to `crates/fret-wgpu/Cargo.toml` so the 330 KB SIL OFL-1.1 test font (`tests/fixtures/atlas_cjk.otf`) is never packaged inside the `MIT OR Apache-2.0` published crate;
   - Fix the non-compiling `VelloLayerRenderer` integration snippet in `docs/engine-integration.md` (use `VelloLayerOptions`, `VelloPrepass::stage_registry`, `TextureTransaction`, and `uv_rect`), and sync `docs/adr/0004-drawlist-and-lean-wgpu-pipeline.md` (`5 / 5` WGSL slots) and `docs/fret-language-spec.md` (W9 style properties).
6. **Non-Ideal GPU Rendering Matrix Tests (`crates/fret-wgpu/tests/`)**:
   - sRGB swapchain (`Bgra8UnormSrgb`) tests: white & black `NodeKind::Icon` AA edges match linear expectations (zero gamma warping); dark-mode mid-gray text (`#A1A1AA`, `#60A5FA`) thins accurately relative to linear blend and holds uniform weight across `opacity = 1.0` <-> `0.95` `SaveLayer`;
   - SVG 1.1 parser tests: scientific notation (`1e-4`), `S`/`s`/`T`/`t` after `M`/`L`/`H`/`V`/`Z`, zero-radius arcs (`rx=0`), and truncated command rejection;
   - `BackdropBlur` matrix: translucent backdrop (`alpha = 0.5`) has zero double-blending or sharp-edge leak; isolated fading overlay (`opacity = 0.5` + overlapping children) blurs parent scene and fades smoothly; `radius = 12.0` at `2×` DPI on fine grid/text produces smooth blur with zero 9-copy ghosting; software-sRGB (`ColorTransfer::Srgb`) backdrop blurs linearly;
   - HDR `BlendMode::Screen` & `BlendMode::Multiply` at `hdr_white_scale = 2.0` and `0.5` on `Rgba16Float` (white-over-white `Screen` stays bright `2.0`, not `0.0`; `Multiply` by white preserves `D`);
   - Fractional `125%` / `150%` DPI matrix: `0.7px` underline & `0.5px` divider survive `snap_quad` as `1` physical pixel; `SdfQuad` + `PushClip` + `Sprite` + `BackdropBlur` share exact edges with zero 1px bleed/gap; scrolled-off input inside rounded `ScrollView` emits zero ghost focus ring; `0.5px` scrolled hairline remains visible with smooth AA;
   - `Isolation::Auto` on `box bg="#222" opacity=0.5 { text "Save" }` and `text bg="#222" opacity=0.5` produces exact single-pass opacity (zero double-blending);
   - `cargo package --list -p fret-wgpu` confirms `tests/fixtures/atlas_cjk.otf` is excluded.

---

## Part 3: `fret-core` Invariant Hubs, Residual `W8` Closure & Adversarial Interaction Matrix (`fret-core` + `fret-widgets` + `fret-a11y`)

Root cause eliminated: 71 scattered `Display::None` / `HIDDEN` / `DISABLED` / `is_available` / `can_interact` checks across 27 `impl UiTree` files and fragmented manual cleanup of focus, IME, captures, drags, hovers, layers, scroll motion, and click sequences.

1. **Centralized Node Eligibility Hub (`crates/fret-core/src/state.rs` or `eligibility.rs`)**:
   - Consolidate all visibility, availability, disabled, read-only, layer-scope, and surface-root gating into one authoritative `NodeEligibility` / query module with explicit named capabilities (`is_painted`, `is_pointer_hittable`, `is_cursor_visible`, `is_focus_eligible`, `is_scroll_passthrough`, `is_a11y_projected`, `is_text_selection_visible`).
   - Route `hit.rs`, `pointer.rs`, `keyboard.rs`, `hover.rs`, `paint.rs`, `layout/scroll.rs`, `semantics.rs`, `text/cache.rs` (including **`TextLayoutCache::semantic_runs`** at `text/cache.rs:526-538`!), and `fret-a11y` through this single hub — eliminating parallel drift across subsystems.
   - Wire **rounded child clipping (`overflow_clip` + `style.corners`)** into `hit.rs` (`hit.rs:210-225`) using the same clip geometry helpers as `paint.rs` so clicks in visually clipped rounded corners never hit invisible children.
2. **Centralized Lifecycle Transition Hub (`UiTree::on_lifecycle_transition`)**:
   - Consolidate all cross-cutting state retirement (focus, multi-seat `:focus-within`, IME composition, pointer captures, drags, hovers, open anchored/descendant layers, scroll inertia tracks, multi-click sequences, pending key chords) behind one structured transition handler covering `NodeHidden`, `NodeDisabled`, `NodeReadOnly`, `NodeReparented`, `NodeRemoved`, `WindowBlurred`, and `ModalOpened`.
   - Ensure `reparent` also stops unheld scroll inertia tracks on detached subtrees (`tree.rs:668-708`), and verify zero state leaks across all transitions in single-root and multi-root `UiTree`s.
3. **Close All 7 Residual `W8` `[P1]` Edge Cases**:
   - **`Inspector` `DragNumber` `f32` echo false conflict (`crates/fret-widgets/src/primitives/number.rs:240-247,543-569`, `crates/fret-widgets/src/inspector.rs:297-302,463-466,543-560`)**: do not treat canonical `f32`/snapped/clamped round-trip echoes during `EditPhase::Live` (e.g. typing `"0.1"`, `"0.3"`, `"1.2"` into `Vec2`/`Vec3`/`Vec4`/`Color`) as external conflicts or corrupt the pre-edit cancel baseline.
   - **Overflowing RTL / right-aligned `CachedTextLayout::text_x[1]` (`crates/fret-core/src/text/cache.rs:78-87`, `geometry.rs:155-178`)**: compute `text_x` from actual per-line visual intervals (`[m.offset + m.inline_min_coord, m.offset + m.inline_max_coord]` / advance) instead of seeding `hi` with `layout.full_width() / scale`, so upper `edit_scroll[0]` clamping never strands RTL text in blank void.
   - **Touch on disabled descendant inside enabled `ScrollView` (`crates/fret-core/src/input/pointer.rs:97-122,398-461,561-569`)**: do not run `set_press_state` up to `root` when `press.owner` is a disabled descendant (no spurious `:active` on ancestors), and do not apply `:hover` or bubble `PointerMove`/`PointerUp` on `ScrollView` when `PointerDown` was never dispatched to it.
   - **Nested `ScrollView` inside `DragSource` (`crates/fret-core/src/input/capture.rs:124-138`)**: stop `route_touch_scroll`'s `routed_ancestors` drag scan at the enclosing scrollable container so touch scrolling works inside `ScrollView`s nested inside draggable cards/tiles.
   - **`set_text_selectable` layout dirtying (`crates/fret-core/src/text/gestures.rs:27-44`)**: mark `DirtyFlags::LAYOUT` (matching `set_text_input`) so enabling selectability after initial layout populates `viewport.geometry` before first paint.
   - **`Shift+Home`/`Shift+End` on read-only selectable prose (`crates/fret-core/src/input/keyboard.rs:235-250`, `control.rs:90-127`)**: prioritize selection extension over horizontal `scroll_key` when a selectable text node holds focus inside a `ScrollView`.
   - Also close minor polish from `W9 Part 0` review where trivial: `clipboard_key` paste/cut notifying `DragNumber` draft state (`session/input.rs:99-124`), `READ_ONLY` mid-scrub immediate capture cancel (`number.rs:162-174`), `SECRET` `EditHistory` clear on `Enter` commit (`edit.rs:267-320`), and clicking a hover-opened `Menu` submenu not immediately toggling it shut (`menu.rs:278-286`).
4. **Adversarial Interaction Matrix Tests (`crates/fret-core/tests/`, `crates/fret-widgets/tests/`, `crates/fret-a11y/tests/`)**:
   - Single-source invariant matrix verifying that hiding/disabling/making-read-only/reparenting/removing a node or blurring a window consistently updates hit-test, pointer, keyboard, hover/cursor, IME, paint, scroll motion, and AccessKit in lockstep;
   - Focused regressions for all 7 residual `W8` `[P1]` items (`Inspector` `Vec3` typing `"0.1"` + `Escape` cancel + `Enter` commit, `semantic_runs` behind `block_shortcuts` popover, RTL `text_x[1]` clamp on LTR->RTL switch, touch tap on disabled child inside `ScrollView`, `ScrollView` inside `DragSource`, `set_text_selectable` after layout, `Shift+Home/End` inside `ScrollView`, and rounded-corner clipped child hit-test rejection).

---

## Verification Gates

Run ALL of the following gates cleanly before marking `W9-Refactor` `[DONE]` in `docs/development-plan.md` and `docs/plan/w9-refactor-architecture-hardening.md`:

```bash
cargo fmt --all -- --check
cargo fmt --manifest-path kits/Cargo.toml --all -- --check
cargo test --workspace
cargo test -p fret-data --features atlas
cargo test -p fret-wgpu --features vello
cargo test -p fret-host --features vello
cargo test -p fret-core --features complex-scripts
cargo clippy --workspace --all-targets -- -D warnings
cargo clippy -p fret-data --all-targets --features atlas -- -D warnings
cargo clippy -p fret-wgpu --all-targets --features vello -- -D warnings
cargo clippy -p fret-host --all-targets --features vello -- -D warnings
RUSTDOCFLAGS="-D warnings" cargo doc --workspace --no-deps
cargo check --target wasm32-unknown-unknown -p fret-render -p fret-core -p fret-a11y -p fret-data -p fret-wgpu -p fret-widgets
cargo check --target wasm32-unknown-unknown -p fret-data --features atlas
RUSTFLAGS="-D warnings" cargo check --target wasm32-unknown-unknown -p fret-wgpu --example embedded_3d_sandbox
cargo check --target wasm32-unknown-unknown -p fret-wgpu --features vello
cargo test --manifest-path kits/Cargo.toml --workspace
cargo test --manifest-path kits/Cargo.toml --no-default-features --features golden -p fret-test
cargo clippy --manifest-path kits/Cargo.toml --workspace --all-targets -- -D warnings
cargo run -p fret-wgpu --example embedded_3d_sandbox -- --headless
cargo run -p fret-host --example editor --features vello -- --headless
cargo run --release -p fret-host --example live_hud -- --headless
cargo package --list -p fret-wgpu
python3 tools/check_boundaries.py
```
