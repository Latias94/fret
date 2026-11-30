# Plan `W10`: `.fret` Language, Expression Engine, Styling Cascade, Exit Animations, Resilient Hot-Reload/Assets, Localization & `fret-bindgen`

- **Status**: `[NEXT]`
- **Prerequisite**: `W9` (`[DONE]`)
- **Owning ADRs**: [ADR-0002](../adr/0002-three-tier-state-and-reactive-bindings.md), [ADR-0003](../adr/0003-fret-kdl-grammar-and-hot-reload.md), [ADR-0004](../adr/0004-drawlist-and-lean-wgpu-pipeline.md), [ADR-0008](../adr/0008-theming-i18n-assets-and-sandbox.md), [ADR-0009](../adr/0009-extension-boundaries-testing-macros-and-ecosystem.md), [ADR-0011](../adr/0011-design-system-ui-state-and-composability.md)
- **Reference Patterns**: `repo-ref/slint`, `repo-ref/RmlUi` (`DataViewDefault.cpp`, `DataExpression.cpp`, `ElementAnimation.cpp`), `repo-ref/tailwindcss`, `repo-ref/bevy_cobweb_ui`, `repo-ref/fluent-rs`

> [!IMPORTANT]
> Execute cleanly `Part 0 -> Part 4` on `main`, landing **one clean, independently verified commit per Part** (Part 0 closes all `[P0]`/`[P1]` findings from the `W9` adversarial review before beginning `.fret` language work).
> Hard invariant: built-in shaders in `crates/fret-wgpu/src/shaders/` MUST stay **`<= 5` `.wgsl` files** (`5 / 5` currently in use).

---

## Part 0: `W9` Adversarial Review Closure (`fret-host` + `fret-wgpu` + `fret-render` + `fret-core` + `fret-widgets` + `docs/`)

Close all verified `[P0]` blocking bugs (8) and `[P1]` high-severity regressions (24) found in the `5cf1098..cc20f5e` review before beginning Part 1:

1. **`[P0]` GPU Device-Lost & Shared-GPU Safety (`fret-host`)**:
   - **Recreate `wgpu::Surface`s & host-owned `Instance` during `HostSession::recover_gpu` (`crates/fret-host/src/session/gpu.rs:244-282`, `window.rs:318-325`)**: drop old `self.gpu` and old `window.surface`s BEFORE recreating host-owned `Instance` and calling `instance.create_surface(window.window.clone())` for every live window, then configure on the replacement `gpu.device` (eliminating Vulkan VUID UB/crash and permanent DX12 `DXGI_ERROR_DEVICE_REMOVED` bricking).
   - **Preserve engine device ownership for `HostSession::with_gpu` (`gpu.rs:96-107,149-170,213-282`, `mod.rs:372-379`)**: never silently fork a private `Device`/`Queue` on runtime loss or already-lost startup; add an explicit engine recovery hook (e.g. `HostApp::recover_shared_gpu(...) -> Option<SharedGpuConfig>` or external replacement path) and route already-lost startup through the same recovery + `on_gpu_recovered` contract.
   - **Harden recovery & DPI transitions (`driver.rs:429-432,774-788,861-900`, `window.rs:298-316,495`, `popup.rs:298-310`)**: add cooldown/backoff + consecutive-loss circuit breaker; skip `surface.configure` in `HostSession::open` when `gpu.errors.is_lost()`; check `gpu.errors.is_lost()` before `validation.pop()` in `redraw()`; skip `inner_size_writer.request_inner_size` for `NativePopup`s and only write it when clamping to `max_texture_dimension_2d`, and call `sync_popups` on owner DPI change.
2. **`[P0]` `NodeKind::Icon` Rendering & SVG Parser (`fret-wgpu`)**:
   - **Stop applying text gamma/contrast/sRGB-luminance edge warping to `NodeKind::Icon` masks (`crates/fret-wgpu/src/atlas/icon.rs:50`, `renderer.rs:1179-1185`, `shaders/glyph.wgsl:9-26,36-42`)**: mark vector icon masks in `params[2].y` and bypass `glyph_coverage` in `glyph.wgsl` while keeping icons batched inside `GlyphRun`.
   - **Fix `NodeKind::Icon` SVG path parsing (`crates/fret-wgpu/src/atlas/icon.rs:94-106,131-139`)**: replace `zeno::SvgCommands` with a strict SVG 1.1 path parser feeding `zeno::PathBuilder` directly so scientific notation (`1e-4`), `S`/`s`/`T`/`t` reflection after non-curve commands, zero-radius arcs (`rx == 0` / `ry == 0` -> straight `LineTo`), and truncated command rejection all work accurately for Lucide/SVGO icons.
3. **`[P0]` `BackdropBlur` Blending, Isolated Overlays & Smooth Blur Kernel (`fret-core` + `fret-render` + `fret-wgpu`)**:
   - **Fix `BackdropBlur` translucent double-blending & sharp-pixel leakage (`renderer/resources.rs:250-262`, `renderer.rs:1590-1595`, `shaders/external_texture.wgsl:34-36`)**: composite backdrop blur via coverage-weighted replacement `lerp(dst, blur, coverage)` rather than `PREMULTIPLIED_ALPHA_BLENDING` over sharp `dst`, and convert software-sRGB (`target_encoding == 2u`) backdrops through linear light before blurring (`backdrop.rs:113-119`).
   - **Fix `BackdropBlur` on isolated/fading floating overlays (`paint.rs:202-246,342-357`, `renderer/layers.rs:281-326,377-395`, `draw_list.rs:125-129`)**: capture the enclosing parent scene/backdrop (not the freshly cleared isolated layer!) and carry effective `opacity` on `DrawCmd::BackdropBlur` so fading glass modals/popovers/menus fade smoothly instead of blurring empty transparency or popping abruptly.
   - **Replace stretched 3×3 9-tap blur with smooth multi-pass Kawase/separable downsample+upsample blur (`shaders/external_texture.wgsl:9-24`, `renderer/backdrop.rs`, `layers.rs:451`)**: eliminate 9-copy ghosting at real frosted-glass radii (`12–32px` at `2×` DPI) while staying strictly within `<= 5` built-in `.wgsl` files.
4. **`[P0]` HDR `BlendMode::Screen`/`Multiply`, `GlyphAtlas` Budgeting/Gamma, Snapping, Clipping, `Isolation::Auto`, Thin-Quad AA & Packaging (`fret-core` + `fret-wgpu` + `docs/`)**:
   - **Fix HDR `BlendMode::Multiply` & `BlendMode::Screen` when `hdr_white_scale != 1.0` (`shaders/external_texture.wgsl:38,46-50`, `renderer/resources.rs:292-326,714-725`)**: compute blend-factor attenuation (`1 - S`, `Sa - S`) in unscaled SDR linear space before applying `hdr_white_scale` to the additive source term.
   - **Fix `glyph.wgsl` perceptual lightness & `SaveLayer` weight consistency (`shaders/glyph.wgsl:9-26`, `layers.rs:100-113`)**: use perceptual sRGB lightness (`linear_to_srgb(luminance)`) instead of linear `Y` so dark-mode text dimmer than `#BCBCBC` is thinned rather than bloated, and preserve display-space optical weight across linear `Rgba16Float` `SaveLayer` transitions.
   - **Fix `GlyphAtlas` Y-snapping & VRAM/RAM bounds (`atlas.rs:51-61,303-374,547-580`, `renderer.rs:1797-1815`)**: gate integer Y snapping on an explicit `snap: bool` (`!world_space && is_pure_translation && !resampled`), add a configurable page/byte budget with eviction/compaction fallback, and avoid retaining permanent full-page CPU `pixels: Vec<u8>` mirrors after upload.
   - **Fix rounded/oriented clip narrowing, snapping parity, hit-test corners & quad style polish (`clip.rs:26-59`, `renderer.rs:1044-1169,1307-1353,1750-1768`, `sdf_quad.wgsl:56-60,173-185,234-264`, `quad_style.rs:144-156`, `sprite.wgsl:9-20`, `paint.rs:202-214,314-330,358-429`, `isolation.rs:30-62`, `hit.rs:210-225`)**:
     - Intersect `ClipState::rect` with conservative transformed bounds for rounded/oriented `PushClip` so off-screen focus rings never ghost, culling works inside rounded `ScrollView`s, and `PushLayer`/`BoundsTree` stay tight;
     - Enforce `>= 1` physical pixel floor in `snap_quad` for positive thin quads (underlines/hairlines) and align `PushClip`/`BackdropBlur`/`Sprite`/`ExternalTexture`/`Icon` bounds with snapped parent boxes at fractional DPI;
     - Compute `sdf_quad.wgsl` AA pixel scale from smooth `dpdx(p)`/`dpdy(p)` along the analytical SDF normal (preventing medial-axis cancellation on `<= 2px` scrolled/rotated hairlines); fix zero-offset focus ring 0.75-alpha seam, contact shadow discontinuity, `quad_outset` non-finite guards, `NineSliceInsets` `NaN`/`Inf` sanitization, and rounded child clipping in `hit.rs`;
     - Include container self-paint and single-node multi-command overlap in `Isolation::Auto` (`box bg="#222" opacity=0.5 { text "Save" }` must isolate cleanly without double-blending!).
   - **Fix Vello scratch cache, crate packaging & docs (`crates/fret-wgpu/Cargo.toml`, `vello_layer/target.rs:94-124`, `docs/engine-integration.md:328-344`, `docs/adr/0004*`, `docs/fret-language-spec.md`)**: cache `TargetConversion::raster` by `Extent3d`; exclude `tests/` from `crates/fret-wgpu/Cargo.toml` so the 330 KB SIL OFL-1.1 test font is not packaged under `MIT OR Apache-2.0`; update the `VelloLayerRenderer` snippet in `docs/engine-integration.md` to compile against `VelloLayerOptions` + `TextureTransaction` + `uv_rect`, and sync `ADR-0004` (`5/5` WGSL) & `fret-language-spec.md` (W9 style properties).
5. **Residual W8 Input/Text/Inspector Closure (`fret-core` + `fret-widgets`)**:
   - Fix `DragNumber` false external conflict on `Inspector` `Vec2..4`/`Color`/`f32`-quantized fields when live-typing non-dyadic decimals (`"0.1"`, `"0.3"`, `"1.2"`) (`number.rs:240-247,543-569`, `inspector.rs:297-302,463-466,543-560`).
   - Align `TextLayoutCache::semantic_runs` on `tree.text_selection_visible(root, id)` (`text/cache.rs:526-538`); fix overflowing RTL `text_x[1]` upper `edit_scroll` clamp (`text/cache.rs:78-87`, `geometry.rs:155-178`); mark `DirtyFlags::LAYOUT` in `set_text_selectable` (`text/gestures.rs:27-44`); let `Shift+Home`/`Shift+End` extend selection on read-only selectable prose before `scroll_key` (`keyboard.rs:235-250`).
   - Stop `PointerDown(Touch)` on a disabled child inside an enabled `ScrollView` from setting `:active` up to `root` or dispatching spurious `PointerMove`/`PointerUp`/`:hover` (`pointer.rs:97-122,398-461,561-569`), and stop `route_touch_scroll`'s `routed_ancestors` drag scan at the enclosing scrollable container (`capture.rs:124-138`).
6. **Tests**: Focused regressions covering every item above (live-window GPU recovery recreating surfaces, `with_gpu` engine recovery hook, icon mask unaffected by sRGB `glyph_coverage`, SVG scientific notation/`S`/`T`/zero-radius arcs, translucent & isolated-overlay `BackdropBlur` + multi-pass smoothness at `radius=12, 2× DPI`, HDR `Screen`/`Multiply` at `hdr_white_scale = 2.0`, `#A1A1AA` dark-mode text weight, `Isolation::Auto` container-bg + child overlap, thin `0.5px` scrolled hairline AA, `Inspector` `Vec3` typing `"0.1"`, `cargo package --list -p fret-wgpu` excluding `atlas_cjk.otf`) plus all 3 headless showcases.

---

## Part 1: `.fret` Type Coercion, Cascade Correctness, Template `param` Defaults, Aliased Tokens & Rich Diagnostics (`fret-data` + `fret-core`)

1. **Fix dynamic color/length coercion & over-eager `state` coercion (`expand.rs`, `blueprint.rs`, `style.rs`)**:
   - Emit property-targeted coercion (or typed expression literals) on `PropertyValue::Bound` so `bg="{is_ready ? '#16a34a' : '#334155'}"`, `width="{compact ? '50%' : '100%'}"`, `font-size="{big ? '1.5rem' : '1rem'}"`, and `use "Badge" tone="#ff0000"` work cleanly at runtime!
   - Stop over-eager string coercion inside untyped `state` declarations so `state "channel" "#general"` and `state "pct" "50%"` parse cleanly as strings (supporting explicit KDL v2 type annotations like `(color)"#123456"`, `(pct)50`, `(ms)180` when typed values are intended).
   - Reject non-finite `#nan`/`#inf` KDL float literals in `blueprint.rs` (preventing endless `NaN != NaN` dirty loops).
2. **Fix reactive `Null` reset & inline vs pseudo-state cascade (`tree.rs`, `text/mod.rs`, `patch/expand.rs`, `patch/style.rs`)**:
   - Define explicit `UiValue::Null` reset semantics in `NodeStyle`, `TextStyle`, and `NodeKind` (and cascade fallback when a higher-tier binding resolves to `Null`) so `bg="{selected ? $accent.subtle : null}"` cleanly resets when `selected` turns `false`.
   - Wire declarative `selected="{...}"` and `checked="{...}"` to `PseudoState::{SELECTED, CHECKED}`; support declarative conditional classes `class:is-selected="{...}"` (finite static selector set, zero full-string re-matching!) and reject non-literal `class`/`id`/`key`/`fallback` instead of silently ignoring them.
   - Order base inline props *before* pseudo-state style rules (or give `:hover`/`:active`/`:focus-visible`/`:selected`/`:disabled` explicit state priority) and fix `Selector::specificity` inversion (`(ids, classes + pseudo_count, tag)`, with `:disabled` taking precedence over `:hover`) + comma-separated selector lists + logical edge overrides clearing prior physical edges (`padding-start` over `padding-left`).
3. **Component Composition & Extensibility: Container `<button>`, Template `param` Defaults, `...rest` Forwarding, Dynamic `class`/Attribute Selectors, Action Forwarding, Mixed Slots & `::part` (`blueprint.rs`, `patch/expand.rs`, `patch/style.rs`, `asset.rs`)**:
   - **Container `<button>`**: allow `button` with children (`button class="app-btn" { icon "save"; text "Save"; text "⌘S" class="kbd"; }`) to spawn a flex container while keeping `button "Save"` as shorthand (eliminating absolute-positioned overlay hacks!).
   - **Explicit template `param` defaults + `...rest` prop forwarding**: declare `param "variant" "default"; param "size" "md"; param "class" "";` inside `template`, bind omitted args to defaults instead of leaking to global `PathOrigin::Host` paths, reject unknown non-rest `use` arg typos, eliminate the `supplied_by_all` heuristic in `extract_manifest`, and support `...rest` forwarding (`use "Button" width="100%" disabled=#true`).
   - **Dynamic `class` interpolation, caller `class` auto-merging & attribute selectors**: evaluate `class="app-btn {class}"` and `class:is-open="{open}"`, auto-merge caller `use "Button" class="my-extra"` onto the template root (applied last so caller overrides win!), and support attribute selectors (`style ".app-btn[variant='outline'][size='sm']"`, `[data-open]`) for clean Coss/CVA-style variants without clobbering `:hover`/`:disabled`.
   - **Dynamic action forwarding (`on-click="{on_click}"`)**: allow `on-*` attributes to bind to string params so reusable components never hardcode a single global action name!
   - **Mixed named + default slots & `has_slot("name")`**: fix `Scope::project_slot` so direct children still project into `slot "default"` alongside named `slot "footer" { ... }` blocks (instead of silently dropping them!), and expose `has_slot("footer")` so compound cards/dialogs omit empty wrapper chrome cleanly.
   - **Cross-namespace `part="..."` / `::part(name)` styling + 2-tier dual-registry token coexistence (`ADR-0011`)**: allow `part="header"` annotations targeted via `::part(header)` across aliased imports; resolve `$token` lexically `[current_namespace::$token, root::$token]` so `import "@fret-ui/app/..." as="app"` and `import "@fret-ui/studio/..." as="studio"` coexist in **one window** keeping independent density/radius/surface tokens (`$app::*` 36px vs `$studio::*` 26–28px) while BOTH react to shared root `$env.color-scheme`; allow `import "themes/dark.fret"` inside `theme "dark" { ... }` (deduplicating diamond imports by canonical `AssetUri`).
4. **Authoring primitives & compiler diagnostics (`blueprint.rs`, `patch/style.rs`, `tree.rs`)**:
   - Expose per-side borders (`border-top-width`, `border-bottom-width`, `border-start-width`, `border-end-width`), per-corner radii (`radius-top-left`..`radius-bottom-right`), `padding-x`/`y` & `margin-x`/`y` shorthands, `align-self` & `grid-template-columns`/`rows`, `else` / `else-if` branches, `when "{$env.bp == 'sm'}"` responsive style blocks, and scoped slots (`slot "cell" item="{cell}"`).
   - Reserve `data-*` for custom host attributes and validate built-in tag names, style properties, and literal enum values at compile time with Levenshtein "did you mean ...?" diagnostics; format errors with `(uri, line, col)` + source snippet + caret + KDL `help` hints and accumulate multiple diagnostics.
5. **Tests**: Spec example `bg="{is_ready ? '#16a34a' : '#334155'}"` renders green/slate dynamically; `state "channel" "#general"` parses as `Str`; `bg="{sel ? $accent : null}"` clears back to transparent; inline `bg` does not clobber `:hover`; omitted `param` uses default without touching global host path or sandbox; `import ... as="ui"` resolves root `$accent.primary`; unknown prop typo emits `(file:line:col)` + hint.

---

## Part 2: Expression Engine Overhaul, Granular `for` Two-Way Bindings, Parameterized `on-*` & Lazy Hidden Subtrees (`fret-data`)

1. **Fix all 5 critical expression flaws & add core authoring primitives (`crates/fret-data/src/expr.rs`)**:
   - Fix `$token-4` lexing hijack (require alpha/underscore after `-` inside `$token` segments so `$font.size-md` works while `{$space.lg-4}` parses as subtraction!) and make kebab-case handling consistent with `import as=` / `state` names.
   - Support dimensioned `Length::Px` / `Length::Rem` arithmetic (`{$space.md * 3}` works whether `$space.md` is `12` or `"12px"`!).
   - Make `t(...)` a first-class expression node supporting nested calls (`{ready ? t('go') : t('wait')}`), full `arg=expr` arguments, and per-call `fallback='...'`.
   - Support `{{` and `}}` literal brace escaping in template strings.
   - Add short-circuit jump opcodes (`JumpIfFalse`, `Jump`) and make `Null` consistently falsy in `? :`, `!`, `&&`, `||` (commutative!).
   - Add `??` (null-coalescing), `len(x)`, `abs`/`floor`/`ceil`/`lerp`, format specifiers (`{val:.2}`, `{count:03}`), `alpha(color, a)` / `mix(c1, c2, t)`, `.x/.y/.z/.w` on `Vec2..4`, and bounds-checked `items[i]` + dotted `for key="meta.id"`.
2. **Granular `for` loops, two-way row bindings, parameterized `on-*` & visibility-aware laziness (`fret-data`)**:
   - Expose loop `index=i`, allow declarative two-way `bind:` on `for` row fields & nested paths, and reconcile single-row field edits without re-expanding untouched rows.
   - Support parameterized `on-*` handlers (`on-click="equip" arg="{row.id}"` + structured `UiAction::Trigger` payload carrying `payload: UiValue`, row key, and event metadata such as pointer button / wheel delta / key modifiers).
   - Defer `flush_bindings` and skip unreferenced `computed` recomputation for `Display::None` subtrees, parked `Tabs`, and closed layers (catching up immediately on reveal); fix `EditPhase::Cancel` on `Local` `CommitPolicy::Session` paths to restore the pre-session snapshot.
3. **Tests**: `{$space.lg-4}` subtracts 4; `{$space.md * 3}` works with `"12px"`; `{ready ? t('go') : t('wait')}` & `{{literal}}` & `??` & `{val:.2}` & `alpha($accent, 0.2)`; `null || true == true`; editable `for` row `bind:value="row.name"` mutates row 3 without re-expanding rows 0..2; `on-click` passes `row.id`; hidden `Display::None` skips binding flushes and catches up on reveal; `Local` `Session` cancel reverts live edits.

---

## Part 3: Exit / Unmount Animations, Real Velocity-Preserving `Spring` & Motion Overhaul (`fret-core/src/behaviors/motion.rs` + `fret-data/src/motion.rs`)

1. **Fix finished one-shot animation hijacking & `motion.active` leak**:
   - Respect `fill="none|forwards|backwards|both"` (default `none` releases property ownership and removes finished players from `self.motion.active`; `forwards` holds value only until superseded by a binding/style update, never permanently silencing `:hover` or reactive bindings!).
   - Prune empty `NodeMotion` entries in `set_animation(id, None)`, and drop finished/snapped reduced-motion spatial players immediately (zero CPU spin).
2. **Real physical velocity-preserving `Spring` + premultiplied color lerp + playback controls**:
   - Separate physical `SpringState { pos, vel, target }` from fixed-duration `0..1` curves: integrate in real seconds `dt`, preserve velocity across mid-flight `retarget`, settle naturally on `|pos - target| < eps && |vel| < eps` (no arbitrary `duration` hard-snap!), and allow omitting `duration` for `spring response damping` in `.fret`.
   - Premultiply RGB by alpha before color interpolation (eliminating dark grey fringes when fading from `TRANSPARENT`).
   - Support `delay`, `iterations`, `direction="alternate"`, `fill`, `origin-x`/`origin-y` (`Transform2d.origin`), and `$token` resolution inside `keyframes`/durations (re-resolving on theme switches).
3. **Declarative Exit / Unmount Animations & `on-animation-end` + opt-in FLIP (`fret-core` + `fret-data`)**:
   - Keep `if`/`for`/closing-layer nodes that declare an `exit` animation/transition alive in an inert (`pointer-events: none`, non-focusable) `Exiting` state until their exit track finishes, then remove/hide them automatically and emit `EventKind::AnimationEnd` / `TransitionEnd`!
   - Add an opt-in paint-only FLIP `layout-transition` helper interpolating `(old_bounds -> new_bounds)` via transform offset without triggering relayout loops.
4. **Tests**: Finished one-shot fade-in does NOT block subsequent reactive `opacity` bindings or `:hover` and drops from `motion.active`; interrupted `Spring` preserves velocity with continuous derivative and settles without hard-snap; transparent-to-white color lerp stays bright (zero dark fringe); closing `if`/`Modal` with `exit` animation plays to completion inertly then unmounts and emits `AnimationEnd`.

---

## Part 4: Resilient Hot-Reload, Non-Crashing Pending Assets, Localization & `fret-bindgen` (`fret-core` + `fret-data` + `fret-host` + `kits/`)

1. **Non-crashing pending/failed assets & `AssetProvider` lifecycle (`paint.rs`, `asset.rs`, `patch/`)**:
   - Treat unloaded `TextureId(0)` / `MaterialId(0)` (or `Option<TextureId>`) as pending in `paint.rs` — skip emitting the GPU draw command (allowing `bg` / `placeholder` / `fallback` to render cleanly!) instead of failing the entire UI frame with `RenderError::MissingTexture`.
   - Return `LoadOutcome::Pending { uris }` from `load_blueprint`, preserve partial dependency graphs on missing transitive imports so creating the missing file triggers hot-reload, support relative `..` resolution inside `AssetUri::resolve_relative` (sandbox-checked *after* canonicalization), and surface released `AssetUri` diffs on `MountedBlueprint::take_delta` / `unmount` + `AssetProvider::release`.
2. **Fix all 4 `[P0]` bugs in `FsAssetProvider` & atlas loader (`crates/fret-host/src/hot_reload/`)**:
   - Switch macOS `notify` backend from `macos_kqueue` (256-FD `EMFILE` bomb!) to FSEvents (or bounded directory-only watcher with explicit `unwatch()` on removal/symlink retarget);
   - Add short debounce + retry queue for Windows `ERROR_SHARING_VIOLATION` and transient 0-byte/`NotFound` atomic-save windows;
   - Fix symlink/atomic-rename TOCTOU race (`open` -> `fstat` -> bounded read with max-byte cap, case-insensitive path matching on macOS/Windows), deduplicate bursty watch events (`O(events + dirty)` not `O(assets * events)`), add `FsAssetProvider::evict`/`retain_active` & `mount_package("@fret-ui/app", path)`;
   - Support trimmed and 90°-rotated sprite atlas frames in `ResourceMap::from_tex_packer` (`hot_reload/atlas.rs`) and 3-slice cap-only sprites.
3. **Localization (`i18n.rs` + `kits/fret-fluent`) & RTL mirroring**:
   - Expose `DataStore::localizer()`, `localizer_mut()`, and `take_localizer()` (plus `.ftl` hot-reload helper);
   - Publish `$locale.dir` (`"ltr"`/`"rtl"`) and `$locale.tag` system tokens, add `:rtl` selector support, and add `mirror-rtl=#true` on `NodeKind::Sprite` (auto-flipping directional icon UVs in RTL);
   - In `kits/fret-fluent`: keep `i64` exact (no `f64` truncation above `2^53`), expose `set_use_isolating`, `add_resource_overriding`, `set_formatter`, and an `on_missing_key` diagnostic callback.
4. **Upgrade `kits/fret-bindgen` CLI & codegen**:
   - Add `--root <dir>`, `--package @pkg=<dir>`, `--entry <Template>`, and `--module` CLI flags;
   - Preserve exact `i32`/`f32` `PathKey` types, reject conflicting `extern`s across imports, distinguish read-only vs writable keys, keep `Paths::intern` signature stable, generate `pub enum Action` + `Actions::decode(&self, ActionId) -> Option<Action>`, emit `#[allow(dead_code)]`, generate `Templates`/`Themes`/`Slots`/`Assets` constants, avoid `$foo` vs `state "foo"` collisions, and return `Generated { code, dependencies }` for `build.rs` `rerun-if-changed`.
5. **Tests**: Unloaded `texture="pending.png"` renders placeholder with zero `MissingTexture` frame error; Windows sharing-violation retry recovers on retry; symlink retarget + eviction leak test; missing transitive import recovers when file is created; `mirror-rtl` flips sprite UVs; `fret-bindgen` resolves `@fret-ui/app/...` with `--package`, emits `enum Action::decode`, and compiles under `-D warnings`.

---

## Verification Gates

Run all workspace, `fret-a11y`, `vello`, `complex-scripts`, `clippy`, `rustdoc`, `wasm32` (including `-p fret-a11y`), `kits`, `benches/fret-bench`, and `python3 tools/check_boundaries.py` gates, then mark `W10` `[DONE]` in `docs/development-plan.md`.
