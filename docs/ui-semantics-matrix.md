# Fret UI Semantics & Layer Boundary Matrix

This specification catalogs Fret's core UI semantics, runtime infrastructure capabilities, explicit crate-layer ownership, architectural decisions (**Adopt** / **Adapt** / **Defer** / **Reject**), and active implementation status.

Every capability MUST obey Fret's core architecture invariants ([`AGENTS.md`](../AGENTS.md), [`docs/architecture.md`](./architecture.md), [`docs/contracts.md`](./contracts.md)):
- **Unidirectional hostless core**: Core UI, layout, text, data, and headless behavioral SDK crates never depend on `wgpu`, `winit`, `accesskit`, OS windowing SDKs, or game engines. Boundaries are enforced mechanically by `tools/check_boundaries.py`.
- **Safe & lean**: `unsafe_code = "forbid"`, zero core proc-macros, strictly `<= 5` built-in `.wgsl` files, compact SoA arenas, and zero-alloc steady-state frames.
- **Anti-HTML/CSS Firewall**: Single-node O(1) selectors only (no ancestor/descendant/sibling combinators or synthetic pseudo-elements).

Legend:
- **Decision**: `Adopt` (direct native support) | `Adapt` (Fret-native O(1)/SoA equivalent) | `Defer` (later track / upstream gated) | `Reject` (permanently excluded by core invariants)
- **Status**: `DONE` | `W1b`..`W6` (active refactor waves) | `Backlog` | `Rejected`

---

## 1. Typography & Text Rendering

| Semantic / Capability | Owner Layer & Crates | Decision | Status | Contract & Invariant Notes |
| --- | --- | --- | --- | --- |
| **Optical Cap-Height Trim (`text-box-trim: cap-alphabetic \| cap-baseline \| auto \| none`)** | **L1** `fret-core` (`text/`), `fret-data` | Adopt | **DONE (W1a)** | Caches per-face `cap_height_ratio` once; removes overflow clamp on centered single-line controls while preserving multiline scroll reachability and descender visibility on auto-height single-line inputs. |
| **Platform Glyph Gamma & Stem Darkening** | **L1** `fret-wgpu` (`glyph.wgsl`), `fret-host` | Adopt | **DONE (W1a)** | 4-term `gamma_ratios` + `glyph_contrast` in `FretGlobals`; neutral identity `GammaParams::default()` for deterministic headless tests and calibrated `GammaParams::platform_default()` on desktop hosts. |
| **Text Shadow & Text Stroke (Outline)** | **L1** `fret-render`, `fret-core`, `fret-wgpu`, `fret-data` | Adopt | **DONE (W1a)** | Zero-duplication `DrawCmd::GlyphRun` pass reuse (`offset`, `stroke_width`, `tint_color_glyphs`); Swash stroked outlines cached in existing monochrome atlas pages (`0` new `.wgsl` files); color emoji shadows render tinted alpha silhouettes. |
| **Full `text-decoration` (`underline`, `line-through`, `overline`, color, thickness, offset)** | **L1** `fret-core`, `fret-data` | Adopt | **DONE (W1a)** | Plumbed directly through Parley shaping and run paint marks (both `TextStyle` and `TextSpan`). |
| **OpenType Features, Variable Font Axes & `oblique <deg>`** | **L1** `fret-core`, `fret-data` | Adopt | **DONE (W1a)** | `font-features`, `font-variations`, and angled `font-style: oblique` routed straight to Parley/Swash with zero layout re-implementation. |
| **Inline Icons / Sprites in Wrapped Text (`InlineBox`)** | **L1/L2** `fret-core`, `fret-data` | Adopt | **W2b / W3** | Expose `NodeKind::RichText` inline child slots declaratively in `.fret` and auto-paint/hit-test them at Parley `InlineBox` rects. |
| **Parley Wrap/Break/White-Space/Width, `MiddleEllipsis`, Enriched `TextSpan` & Themeable Editor Colors** | **L1/L2** `fret-core`, `fret-data` | Adopt | **DONE (Plan 01)** | Exposes `overflow-wrap`, `word-break`, `white-space`, `word-spacing`, `font-width`, `TextOverflow::MiddleEllipsis`, per-span `font_family`/`font_style`/`background_color`/link IDs, themeable caret/selection/placeholder colors, and extended `TextEditConfig`/`ImePurpose`. |
| **Post-Shaping Reveal (`visible_chars`/`visible_ratio`) & Data-Driven `TextEffect`** | **L1/L2** `fret-core`, `fret-data` | Adopt | **DONE (Plan 01)** | Post-shape reveal eliminates mid-word line-wrap jumps in dialogue typewriters; compact per-glyph effects (`Wave`, `Shake`, `Pulse`, `Fade`, `Rainbow`, `Jitter`) evaluate in paint extraction with `0` new `.wgsl` files. |

---

## 2. Surface Depth, Paint, Compositing & Vector Graphics

| Semantic / Capability | Owner Layer & Crates | Decision | Status | Contract & Invariant Notes |
| --- | --- | --- | --- | --- |
| **Multi-Shadow Stack & Sharp Inset Shadows (`BoxShadow[]`)** | **L1** `fret-render`, `fret-core`, `fret-wgpu` (`sdf_quad.wgsl`), `fret-data` | Adopt | **DONE (W1b)** | Replaces single signed blur + top-only `rim_color` with aux-buffered `BoxShadow` stacks (`offset`, `blur`, `spread`, `color`, `inset`); supports sharp `blur == 0` inset bevels and removes forced 4-sided contact rings. |
| **`background-clip: border-box \| padding-box`** | **L1** `fret-render`, `fret-core`, `fret-wgpu` (`sdf_quad.wgsl`), `fret-data` | Adopt | **DONE (W1b)** | Single flag bit in `sdf_quad.wgsl`; `border-box` fixes translucent dark borders and dashed borders while `padding-box` keeps translucent light borders crisp. |
| **Multi-Stop Linear / Radial / Conic Gradients (`<= 8` stops, Linear/sRGB/Oklab)** | **L1** `fret-render`, `fret-core`, `fret-wgpu` (`sdf_quad.wgsl`), `fret-data` | Adopt | **DONE (W1b)** | Compact aux header + stop words in `fret_instances` (`0` overhead on solid quads); enables self-contained color-picker hue/alpha tracks. |
| **Unrestricted `backdrop-blur` (Including Offscreen & Normal Panels)** | **L1** `fret-core`, `fret-wgpu` | Adopt | **DONE (W1b)** | Lifts the overlay-only gate in `paint.rs` and enables `BackdropBlur` on `UiSurface::Offscreen`. |
| **Non-Rectangular Clipping & Subtree Alpha Masking** | **L1** `fret-render`, `fret-core`, `fret-wgpu`, `fret-data` | Adopt | **DONE (W2a)** | Convex `clip-path` uses up to eight half-planes for single-pass AA. A nested `PushLayer` with `DstIn` alpha-masks earlier content in its parent isolation (with 2-pass underlay restore inside scene-backed backdrop layers). No new `.wgsl` files. |
| **Extended `BlendMode` (`Darken`, `Lighten`, `Subtract`, `DstIn`)** | **L1** `fret-render`, `fret-wgpu`, `fret-data` | Adopt | **DONE (W2a)** | Fixed-function GPU blend states with declarative `blend-mode` authoring. |
| **Zero-Alloc `DrawList` Side-Tables, `1\|2\|4\|8` MSAA, `anisotropy_clamp`, 4×5 `ColorMatrix`, Radial `Sprite` Fill & `NineSlice` Tile Modes** | **L1** `fret-render`, `fret-core`, `fret-wgpu`, `fret-data` | Adopt | **DONE (Plan 01)** | Flattens shadow/gradient stops into reusable `DrawList` side-tables (`0` allocs on `>2` shadows/`>4` stops); adds `ColorMatrix` + backdrop saturation in `external_texture.wgsl`, radial cooldown sweep, and `NineSlice` `Stretch`/`Tile`/`TileFit`/`omit_center` (`0` new `.wgsl` files). |
| **Hostless 2D Immediate Vector / Mesh Canvas (`Painter2D` + `ViewPanner`)** | **L1/L2** `fret-canvas` | Adapt | **W4** | Hostless 2D vector painter (`Polyline`, `CubicBezier`, `Polygon`, `Grid`, `Arc`) + reusable pan/cursor-zoom/grid-snap `ViewPanner`, targeting `CustomMaterial` or `VelloLayerRenderer` (`<= 5` `.wgsl` intact). |
| **Modular `.wesl` Custom Materials & Vello Sparse Strips** | **L1** `fret-wgpu` (optional feature) | Defer | **Backlog** | Track 4 evolution on top of existing `MaterialId` WGSL seam. |

---

## 3. Transforms, Layout, Motion & Engine Embedding

| Semantic / Capability | Owner Layer & Crates | Decision | Status | Contract & Invariant Notes |
| --- | --- | --- | --- | --- |
| **2.5D Transforms (`skew-x/y`, `rotate-x/y`, `translate-z`, `perspective`) + Homography Hit-Test & Projected A11y** | **L1** `fret-render`, `fret-core`, `fret-data`, `fret-a11y` | Adopt | **DONE (W2a)** | Retains the `Affine2d` fast path. Composes nested 4×4 transforms before inverting planar `Homography2d` for picking and projecting AccessKit bounds (clearing behind-horizon nodes). |
| **Single-Tree 3D Scene Interleaving (`DrawCmd::RenderSlot`)** | **L1** `fret-render`, `fret-core`, `fret-wgpu`, `fret-data` | Adopt | **DONE (W2a)** | A batch barrier lets `render_screen_with_slots` or `render_with_projection_and_slots` insert caller draws between HUD batches without an extra render target (preserving rotated `WorldSpace3D` slots until projection). Slots are root-pass only. |
| **Alpha-Threshold Cutout Hit-Testing (`AlphaHitMask`) & Viewport Fit** | **L1/L2** `fret-render`, `fret-core`, `fret-data` | Adopt | **DONE (W2a)** | Hosts pass the UV from `sprite_point_to_uv` or `viewport_point_to_uv` to a 1-bit `AlphaHitMask` in a `HitFilter`. Viewports use `TextureFit::{Fill, Contain, Cover}`. |
| **Pluggable `"protocol://"` Image URI Resolver (`asset://`, `rt://`, `ninepatch://`, `atlas://`, `http://`)** | **L1/L2** `fret-data`, `fret-core` | Adopt | **DONE (Plan 01)** | Extends `ResourceUri` with tag-aware asset parsing and async `loading`/`error`/`fallback` status while keeping bare `@pkg/path` sandbox rules intact; supports zero-copy compressed engine textures and live `rt://` resize feedback. |
| **Full Taffy Grid & Flex + `calc()`/`min()`/`max()`/`clamp()` Composite Lengths** | **L1** `fret-core`, `fret-data` | Adopt | **DONE (Plan 02a)** | Exposes remaining Taffy grid/flex fields (`flex-basis`, `grid-column`/`row`, `auto-fill`/`auto-fit`, `min/max-content`, `justify-items/self`, `align-content`, `"16 / 9"` `aspect-ratio`, `inset-x`/`y`) in `SparseSecondaryMap` plus Taffy composite length math. |
| **CSS Subgrid** | **L1** `taffy` upstream | Defer | **Backlog** | Never re-implement layout outside `taffy`; adopt once upstream `taffy` supports Subgrid. |
| **`position: sticky`, `ScrollMode::Reserve`, `overflow-anchor`, `Viewport::stretch_shrink` & `drain_resized_nodes`** | **L1** `fret-core`, `fret-data` | Adopt | **DONE (Plan 02a)** | Sparse post-layout sticky offsets (paint + hit + a11y parity), permanent scrollbar gutter reservation, content-anchor preservation on prepend, viewport shrink factor, and opt-in resize notifications. |
| **Smooth Collapsible Layout Height (`ClipReveal` + Measured `$self.*` Size)** | **L1/L2** `fret-core`, `fret-data` | Adopt | **DONE (Plan 02a)** | `reveal-height`/`reveal-width` (`0..1`) clamps layout box with clip and zero child squashing; 1-pass cycle-safe `$self.width/height/content-height`. |
| **Entry/Exit `:starting` & `:ending` Transitions** | **L1/L2** `fret-core`, `fret-data` | Adopt | **W3** | 1-frame starting/ending state hooks enabling symmetric, mid-flight-reversible overlay transitions from a single `transition` rule. |
| **Dynamic Loop Stagger, Multi-Track Node Animations & Playback Controls** | **L1/L2** `fret-core`, `fret-data` | Adopt | **W3** | Expression-bound `animation-delay` (e.g. `"{index * 35}ms"`), multiple concurrent animation tracks per node, and `pause`/`resume`/`seek`/`playback_rate`. |
| **Deterministic-Clock WASM (`wasm32-unknown-unknown` + WebGPU) Core** | **L0–L2** All Hostless & GPU Crates | Adopt | **W4** | Zero `Instant::now()` / `std::fs` / OS window assumptions across hostless + `fret-wgpu` crates; WebGPU primary target (`RenderError::UnsupportedDevice` on WebGL2). |
| **Scroll-Driven Progress Binding (`scroll-progress-x/y`)** | **L1/L2** `fret-core`, `fret-data` | Adapt | **Backlog** | Normalized `0..1` scroll progress driving motion/material uniforms at 120fps without layout re-runs. |
| **Scoped Container-Size Vars (`$container.width`)** | **L2** `fret-data` | Adapt | **Backlog** | Explicit opt-in single-node container metrics; never full ancestor query cascades. |

---

## 4. `.fret` Language, Styling Cascade, Color Algebra & Composition

| Semantic / Capability | Owner Layer & Crates | Decision | Status | Contract & Invariant Notes |
| --- | --- | --- | --- | --- |
| **Standard Specificity (No `state_priority` MSB) + `@layer`** | **L2** `fret-data` (`patch/style.rs`) | Adopt | **DONE (Plan 03a)** | Replaces inverted `state_priority` MSB with `(layer, ids, classes+attrs+pseudos, tag\|part)` and deterministic caller-class precedence. |
| **O(1) Single-Node `:not(...)`, Patterned `data-*`, Runtime `StateAttrs` & `PseudoState` (`u32`)** | **L1/L2** `fret-core`, `fret-data` | Adopt | **DONE (Plan 03a)** | Single-node forbidden bitmask + negated predicate (strictly O(1)); widens `PseudoState` from exhausted `u16` to `u32` plus sparse runtime `data-*` projection. |
| **Perceptual Color Algebra (`alpha` multiply, `with_alpha`, premultiplied OKLab `mix`, OKLCH `lighten`/`darken`)** | **L2** `fret-data` (`expr/ops.rs`) | Adopt | **DONE (Plan 03a)** | Breaking fix: `alpha(color, factor)` multiplies `color.a * factor`; `with_alpha(color, abs)` sets absolute alpha; `mix()` interpolates premultiplied OKLab. |
| **Zero-Wrapper Element Merging (`slot ... merge-props`) & Class Concatenation** | **L2** `fret-data` (`patch/expand.rs`) | Adopt | **W3** | Accumulates `class` across multi-wrapper templates; merges trigger `role`/`aria-*`/`data-*`/`class`/`on` directly onto caller's single child element (zero double `<button>`s). |
| **Scoped Template Context (`provide`/`consume`), Compound Namespaces, `on` Forwarding, Template `computed` & Static Checks** | **L2** `fret-data` (`patch/expand.rs`) | Adapt | **W3** | Generalizes `$self.checked` into O(1) compile-time-resolved context `PathId`s, compound template namespaces (`Dialog.Root`/`Trigger`/`Popup`), `on` forwarding, template-scoped `computed`, and static `for`/`required`/`slot` checks. |
| **Unified Rebindable Virtualized Template Slots (`VirtualRowPool`)** | **L2** `fret-data`, `fret-base` | Adopt | **W3** | Keeps `K` persistent pooled sub-mounts and rebinds fixed local `PathId`s in place (`0` unmount/remount churn); eliminates prototype-box hacks across `TreeView`, `DataTable`, `DataGrid`, `Select`, `Combobox`, `LogConsole`. |
| **Host-Configurable `$env.bp`, `serde` `PatchOp`, Prefix `SandboxPolicy`, `DataStore` Snapshot/Hydrate & i18n/Fuzz Tooling** | **L2** `fret-data`, `kits/fret-cli`, `fuzz/` | Adopt | **W3 / W4** | Configurable breakpoints, serializable `PatchOp`, prefix allowlists + `CustomTagSpec::sandbox_tag`, `DataStore` snapshot/hydrate, `PseudoLocalizer`, `fret l10n`, and parser/sandbox fuzz targets. |
| **CSS Ancestor/Descendant/Sibling Combinators (`>`, `+`, `~`, `:has()`)** | Firewall | **Reject** | **Rejected** | Permanently excluded to guarantee O(1) single-node style resolution. |
| **Synthetic `::before` / `::after` Pseudo-Elements** | Firewall | **Reject** | **Rejected** | Permanently excluded; surface depth belongs on `SdfQuad` (`BoxShadow[]` + `BackgroundClip`). |

---

## 5. Headless Behavioral SDK, Input, Windowing & Editor/Game Tooling

| Semantic / Capability | Owner Layer & Crates | Decision | Status | Contract & Invariant Notes |
| --- | --- | --- | --- | --- |
| **Modular Skin-Agnostic Layering (`fret-dock`, `fret-canvas`, `fret-base`, `fret-inspector`, `fret-devtools`) & Lean `kits/fret-bindgen` / `kits/fret-cli`** | **L0–L2** Workspace Crates | Adopt | **W4** | Replaces monolithic `fret-widgets` with focused hostless crates that never hardcode App/Studio skins; keeps `kits/fret-bindgen` lean for `[build-dependencies]`. |
| **Passive Scroll Passthrough, One-Axis Wheel Folding, Generalized `SafeCorridor`, Drag-Edge Auto-Scroll & Capture Transfer** | **L1** `fret-core` (`input/`) | Adopt | **DONE (Plan 02b)** | `PointerFilter::Stop` stops clicks without truncating passive scroll bubbling; folds vertical wheel onto horizontal scrollers; decouples `SafeCorridor` from `LayerKind::Menu`; adds general drag-edge auto-scroll and `transfer_pointer_capture`. |
| **Multi-Modal Input (`Pinch`/`Rotate`/`DoubleTap`, `Numpad*`/`Media*`/`Gamepad*`, `CapsLock`/`NumLock`, Analog Axes, 8-Way Spatial Nav, 4-Way `FocusMode`, Hostless Clipboard & `LockOwner`, Full `CursorIcon`)** | **L1** `fret-core`, `fret-host` | Adopt | **DONE (Plan 02b)** | Wires trackpad gestures, full keyboard/lock modifiers, analog stick/trigger axes, radial spatial nav, `FocusMode::{None, Click, All, Accessibility}`, `FocusScope` `return_focus`/`trap_pointer`, and moves clipboard edit intents + `LockOwner` into hostless `fret-core`. |
| **Keyed Scoped `CommandContext`, `CommandAvailability::Disabled { reason }`, Hover-Then-Focus Routing & Workspace Fallback Context** | **L1/L2** `fret-core`, `fret-dock`, `fret-inspector` | Adopt | **DONE (Plan 02c)** | Replaces single untyped `entity` shadowing with sparse keyed context slots (`"document"`, `"target"`, `"pane"`, `"field"`), optional host fallback layers for detached floating windows, disabled reasons for menus/palettes, and opt-in hover-then-focus shortcuts while keeping document semantics strictly in the host. |
| **Full Anchor Placement Projection (`side`, `align`, `ArrowLayout`, `--available-*`)** | **L1/L2** `fret-core`, `fret-data`, `fret-base` | Adopt | **W3** | Projects resolved `data-side`, `data-align`, `data-popup-open`, dynamic `transform-origin`, arrow offset, and available bounds back into `.fret`. |
| **Form / Field Validation & Host Rejection Reasons** | **L2** `fret-data`, `fret-base`, `fret-inspector` | Adopt | **W4** | Tracks `dirty`/`touched`/`filled`/`valid`/`invalid`; `UiReflect` returns structured `WriteRejection { code, message }` preserving user drafts while surfacing inline field errors. |
| **Pluggable Inspector `TransactionSink`, `InspectorPin` & Inline `Optional`/`List`/`Map`** | **L2** `fret-base`, `fret-inspector` | Adopt | **W4** | Decouples `BuiltInspector` from `&mut EditHistory<T>`, supports target pinning (`FollowSelection \| Pinned(TargetId)` writing scoped context slots), collapsible persisted sections, property filter, and inline `Optional`/`List`/`Map` with stable draft IDs. |
| **Complete Headless Control Parity (`Form`/`Field`, `Combobox`, `Collapsible`/`Accordion`, `HoverCard`/rich `Tooltip`, `RadioGroup`/`ToggleGroup`/`CheckboxGroup`, `Tabs.Indicator`, Multi-Thumb `Slider`, Pro `DragNumber`, `ToastViewport` Deck, `Sheet`/`Drawer`, `MenuBar`/`Toolbar`/`ContextMenu`, `CommandPalette`, `Meter`, `RadialMenu`, `HoldButton`, Custom-Slot `TreeView` + `IndentGuides` + Inline `F2`)** | **L2** `fret-base` | Adopt | **W4** | Pure-Rust SoA finite state machines with `aria-activedescendant`, roving focus, swipe-to-dismiss, soft/hard-range + RMB-cancel/`Ctrl`-snap/log-scale/wheel-nudge on `DragNumber`, and full AccessKit semantics. |
| **Hostless Docking, Shared `HostSession` `TextLayoutCache`, CSD Window Commands, OS Accessibility/Prefs & Complete `SemanticsRole`s** | **L0/L2/L3** `fret-dock`, `fret-host`, `fret-a11y` | Adopt | **W4** | Hostless docking with 5-way guides + `ContainedFloating` + native tear-out; shared font cache across surfaces; runtime CSD window commands; Linux XDG Portal/`reduced-transparency`/`font-scale`; missing ARIA roles + imperative `announce` + zero-copy `node_scrolls`/`node_clips_children`. |
| **Pro Editor Inspector, HDR/OKHSL `ColorPicker`, Curve/Gradient Canvas & On-Demand 5-Tab `fret-devtools`** | **L2/L3** `fret-inspector`, `fret-canvas`, `fret-devtools`, `@fret-ui/studio` | Adopt | **W4 / W5** | Skin-agnostic reflection inspector, linear-RGBA + `2^EV` + OKHSL color picker, interactive 1D curve & multi-stop gradient ramp, and zero-idle-cost Elements/Cascade/Store+DAG/Events/Perf devtools. |
| **Closure-Heavy `Entity<V>` Trees & Hardcoded Rust Theme Enums** | Firewall | **Reject** | **Rejected** | Permanently excluded; retain flat SoA arenas, `PathId(u32)` bindings, and external `.fret` token themes. |
