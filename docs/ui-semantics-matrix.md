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
| **Inline Icons / Sprites in Wrapped Text (`InlineBox`)** | **L1/L2** `fret-core`, `fret-data` | Adopt | **W2 / W3** | Expose `NodeKind::RichText` inline child slots declaratively in `.fret` and auto-paint/hit-test them at Parley `InlineBox` rects. |

---

## 2. Surface Depth, Paint, Compositing & Vector Graphics

| Semantic / Capability | Owner Layer & Crates | Decision | Status | Contract & Invariant Notes |
| --- | --- | --- | --- | --- |
| **Multi-Shadow Stack & Sharp Inset Shadows (`BoxShadow[]`)** | **L1** `fret-render`, `fret-core`, `fret-wgpu` (`sdf_quad.wgsl`), `fret-data` | Adopt | **DONE (W1b)** | Replaces single signed blur + top-only `rim_color` with aux-buffered `SmallVec<[BoxShadow; 2]>` (`offset`, `blur`, `spread`, `color`, `inset`); supports sharp `blur == 0` inset bevels and removes forced 4-sided contact rings. |
| **`background-clip: border-box \| padding-box`** | **L1** `fret-render`, `fret-core`, `fret-wgpu` (`sdf_quad.wgsl`), `fret-data` | Adopt | **DONE (W1b)** | Single flag bit in `sdf_quad.wgsl`; `border-box` fixes translucent dark borders and dashed borders while `padding-box` keeps translucent light borders crisp. |
| **Multi-Stop Linear / Radial / Conic Gradients (`<= 8` stops, Linear/sRGB/Oklab)** | **L1** `fret-render`, `fret-core`, `fret-wgpu` (`sdf_quad.wgsl`), `fret-data` | Adopt | **DONE (W1b)** | Compact aux header + stop words in `fret_instances` (`0` overhead on solid quads); enables self-contained color-picker hue/alpha tracks. |
| **Unrestricted `backdrop-blur` (Including Offscreen & Normal Panels)** | **L1** `fret-core`, `fret-wgpu` | Adopt | **DONE (W1b)** | Lifts the overlay-only gate in `paint.rs` and enables `BackdropBlur` on `UiSurface::Offscreen`. |
| **Non-Rectangular Clipping & Subtree Alpha Masking** | **L1** `fret-render`, `fret-core`, `fret-wgpu`, `fret-data` | Adopt | **W2a** | Convex `clip-path` uses up to eight half-planes for single-pass AA. A nested `PushLayer` with `DstIn` alpha-masks earlier content in its parent isolation. No new `.wgsl` files. |
| **Extended `BlendMode` (`Darken`, `Lighten`, `Subtract`, `DstIn`)** | **L1** `fret-render`, `fret-wgpu`, `fret-data` | Adopt | **W2a** | Fixed-function GPU blend states with declarative `blend-mode` authoring. |
| **Hostless 2D Immediate Vector / Mesh Canvas (`Painter2D`)** | **L2** `fret-canvas` (optional crate) | Adapt | **W4** | Hostless command buffer (`Polyline`, `CubicBezier`, `Polygon`, `Grid`) bridged through `CustomMaterial` or `VelloLayerRenderer`, preserving core `<= 5` `.wgsl` cap. |
| **Modular `.wesl` Custom Materials & Vello Sparse Strips** | **L1** `fret-wgpu` (optional feature) | Defer | **Backlog** | Track 4 evolution on top of existing `MaterialId` WGSL seam. |

---

## 3. Transforms, Layout, Motion & Engine Embedding

| Semantic / Capability | Owner Layer & Crates | Decision | Status | Contract & Invariant Notes |
| --- | --- | --- | --- | --- |
| **2.5D Transforms (`skew-x/y`, `rotate-x/y`, `translate-z`, `perspective`) + Homography Hit-Test** | **L1** `fret-render`, `fret-core`, `fret-data` | Adopt | **W2a** | Retains the `Affine2d` fast path. Composes nested 4×4 transforms before inverting the node's planar `Homography2d` for hit testing. |
| **Single-Tree 3D Scene Interleaving (`DrawCmd::RenderSlot`)** | **L1** `fret-render`, `fret-core`, `fret-wgpu`, `fret-data` | Adopt | **W2a** | A batch barrier lets `render_screen_with_slots` or `render_with_projection_and_slots` insert caller draws between HUD batches without an extra render target. Slots are root-pass only. |
| **Pluggable `"protocol://"` Image URI Resolver (`asset://`, `rt://`, `ninepatch://`, `atlas://`)** | **L1/L2** `fret-data`, `fret-core` | Adopt | **W2** | Extends `ResourceUri` for scheme routing while keeping bare `@pkg/path` sandbox rules intact; supports zero-copy compressed BC7/ASTC engine textures and live `rt://` resize feedback. |
| **Alpha-Threshold Cutout Hit-Testing (`AlphaHitMask`) & Viewport Fit** | **L1/L2** `fret-render`, `fret-core`, `fret-data` | Adopt | **W2a** | Hosts pass the UV from `sprite_point_to_uv` or `viewport_point_to_uv` to a 1-bit `AlphaHitMask` in a `HitFilter`. Viewports use `TextureFit::{Fill, Contain, Cover}`. |
| **Full Taffy Grid & Flex (`grid-column/row`, `auto-fill/fit`, `flex-basis`, `min/max-content`)** | **L1** `fret-core`, `fret-data` | Adopt | **W2** | Exposes remaining Taffy 0.16 grid/flex fields using `SparseSecondaryMap` for cold placement properties to protect SoA density. |
| **CSS Subgrid** | **L1** `taffy` upstream | Defer | **Backlog** | Never re-implement layout outside `taffy`; adopt once upstream `taffy` supports Subgrid. |
| **`position: sticky`** | **L1** `fret-core`, `fret-data` | Adopt | **W2** | Sparse post-layout offset pass against nearest scroll ancestor, applied identically in paint and hit-testing. |
| **Smooth Collapsible Layout Height (`ClipReveal` + Measured `$self.*` Size)** | **L1/L2** `fret-core`, `fret-data` | Adopt | **W2** | `reveal-height`/`reveal-width` (`0..1`) clamps layout box with clip and zero child squashing; 1-pass cycle-safe `$self.width/height/content-height`. |
| **Entry/Exit `:starting` & `:ending` Transitions** | **L1/L2** `fret-core`, `fret-data` | Adopt | **W3** | 1-frame starting/ending state hooks enabling symmetric, mid-flight-reversible overlay transitions from a single `transition` rule. |
| **Dynamic Loop Stagger & Multi-Track Node Animations** | **L1/L2** `fret-core`, `fret-data` | Adopt | **W3** | Expression-bound `animation-delay` (e.g. `"{index * 35}ms"`) and multiple concurrent animation tracks per node. |
| **Scroll-Driven Progress Binding (`scroll-progress-x/y`)** | **L1/L2** `fret-core`, `fret-data` | Adapt | **Backlog** | Normalized `0..1` scroll progress driving motion/material uniforms at 120fps without layout re-runs. |
| **Scoped Container-Size Vars (`$container.width`)** | **L2** `fret-data` | Adapt | **Backlog** | Explicit opt-in single-node container metrics; never full ancestor query cascades. |

---

## 4. `.fret` Language, Styling Cascade, Color Algebra & Composition

| Semantic / Capability | Owner Layer & Crates | Decision | Status | Contract & Invariant Notes |
| --- | --- | --- | --- | --- |
| **Standard Specificity (No `state_priority` MSB) + `@layer`** | **L2** `fret-data` (`patch/style.rs`) | Adopt | **W3** | Replaces inverted `state_priority` MSB with `(layer, ids, classes+attrs+pseudos, tag\|part)` and deterministic caller-class precedence. |
| **O(1) Single-Node `:not(...)`, Patterned `data-*`, Runtime `StateAttrs` & `PseudoState` (`u32`)** | **L1/L2** `fret-core`, `fret-data` | Adopt | **W3** | Single-node forbidden bitmask + negated predicate (strictly O(1)); widens `PseudoState` from exhausted `u16` to `u32` plus sparse runtime `data-*` projection. |
| **Perceptual Color Algebra (`alpha` multiply, `with_alpha`, premultiplied OKLab `mix`, OKLCH `lighten`/`darken`)** | **L2** `fret-data` (`expr/ops.rs`) | Adopt | **W3** | Breaking fix: `alpha(color, factor)` multiplies `color.a * factor`; `with_alpha(color, abs)` sets absolute alpha; `mix()` interpolates premultiplied OKLab. |
| **Zero-Wrapper Element Merging (`slot ... merge-props`) & Class Concatenation** | **L2** `fret-data` (`patch/expand.rs`) | Adopt | **W3** | Accumulates `class` across multi-wrapper templates; merges trigger `role`/`aria-*`/`data-*`/`class`/`on` directly onto caller's single child element (zero double `<button>`s). |
| **Scoped Template Context (`provide`/`consume`) & Compound Namespaces** | **L2** `fret-data` (`patch/expand.rs`) | Adapt | **W3** | Generalizes `$self.checked` into O(1) compile-time-resolved context `PathId`s, compound template namespaces (`Dialog.Root`/`Trigger`/`Popup`), and `on` block forwarding across `use`. |
| **Unified Rebindable Virtualized Template Slots (`VirtualRowPool`)** | **L2** `fret-data`, `fret-base` | Adopt | **W3** | Keeps `K` persistent pooled sub-mounts and rebinds fixed local `PathId`s in place (`0` unmount/remount churn); eliminates prototype-box hacks across `TreeView`, `DataTable`, `DataGrid`, `Select`, `Combobox`, `LogConsole`. |
| **CSS Ancestor/Descendant/Sibling Combinators (`>`, `+`, `~`, `:has()`)** | Firewall | **Reject** | **Rejected** | Permanently excluded to guarantee O(1) single-node style resolution. |
| **Synthetic `::before` / `::after` Pseudo-Elements** | Firewall | **Reject** | **Rejected** | Permanently excluded; surface depth belongs on `SdfQuad` (`BoxShadow[]` + `BackgroundClip`). |

---

## 5. Headless Behavioral SDK, Input & Editor/Game Tooling

| Semantic / Capability | Owner Layer & Crates | Decision | Status | Contract & Invariant Notes |
| --- | --- | --- | --- | --- |
| **Modular Headless Split (`fret-base`, `fret-inspector`, `fret-devtools`, `fret-canvas`)** | **L2** Workspace Crates | Adopt | **W4** | Retires monolithic `fret-widgets` and the obsolete 12-primitive cap; cleanly separates pure unstyled behaviors (`fret-base`) from reflection/editor tools (`fret-inspector`, `fret-devtools`, `fret-canvas`) and styled `.fret` kits. |
| **Full Anchor Placement Projection (`side`, `align`, `ArrowLayout`, `--available-*`)** | **L1/L2** `fret-core`, `fret-data`, `fret-base` | Adopt | **W3** | Projects resolved `data-side`, `data-align`, `data-popup-open`, dynamic `transform-origin`, arrow offset, and available bounds back into `.fret`. |
| **Generalized Hover `SafeCorridor`** | **L1** `fret-core` (`input/submenu.rs`) | Adopt | **W2** | Safe polygon corridor decoupled from nested `LayerKind::Menu` for `HoverCard`, interactive `Tooltip`, `Popover`, and root `Menu`. |
| **One-Axis Wheel Delta Folding** | **L1** `fret-core` (`input/pointer.rs`) | Adopt | **W2** | Automatically folds discrete vertical wheel deltas onto horizontal-only scroll containers; fixes Shift+trackpad residual X axis checks. |
| **8-Way / Radial Gamepad Spatial Nav + Face/Shoulder `KeyCode`s** | **L1/L2** `fret-core`, `fret-data` | Adopt | **W2** | Stick-angle radial scoring + declarative `.fret` `keymap` support for `Gamepad{South, East, West, North, L1..R2, Start, Select}`. |
| **Form / Field Validation & Host Rejection Reasons** | **L2** `fret-data`, `fret-base`, `fret-inspector` | Adopt | **W4** | Tracks `dirty`/`touched`/`filled`/`valid`/`invalid`; `UiReflect` returns structured `WriteRejection { code, message }` preserving user drafts while surfacing inline field errors. |
| **Pluggable Inspector `TransactionSink`** | **L2** `fret-base`, `fret-inspector` | Adopt | **W4** | Decouples `BuiltInspector` from mandatory `&mut EditHistory<T>` so host engines route edits directly into their unified Undo stack while preserving `Begin`/`Live`/`Cancel` preview. |
| **Complete Headless Control Parity (`Form`/`Field`, `Combobox`, `Collapsible`/`Accordion`, `HoverCard`/rich `Tooltip`, `RadioGroup`/`ToggleGroup`/`CheckboxGroup`, `Tabs.Indicator`, Multi-Thumb `Slider`, Pro `DragNumber`, `ToastViewport` Deck, `Sheet`/`Drawer`, `ContextMenu`, `Meter`, Custom-Slot `TreeView` + `IndentGuides`)** | **L2** `fret-base` | Adopt | **W4** | Pure-Rust SoA finite state machines with `aria-activedescendant`, roving focus, swipe-to-dismiss, RMB-cancel/`Ctrl`-snap/log-scale/wheel-nudge on `DragNumber`, and full AccessKit semantics. |
| **Pro Editor Inspector & HDR ColorPicker** | **L2/L3** `fret-inspector`, `fret-canvas`, `@fret-ui/studio` | Adopt | **W4 / W5** | Collapsible persisted `InspectorSection`s, property search filter, inline `List`/`Optional` editing, HDR/EV + checkerboard + swatches + OKHSL `ColorPicker`. |
| **Closure-Heavy `Entity<V>` Trees & Hardcoded Rust Theme Enums** | Firewall | **Reject** | **Rejected** | Permanently excluded; retain flat SoA arenas, `PathId(u32)` bindings, and external `.fret` token themes. |
