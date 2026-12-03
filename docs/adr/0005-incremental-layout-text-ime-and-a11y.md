# ADR-0005: Incremental `taffy` Layout, Native `parley`, Responsive RTL, IME & A11y

- **Status**: Accepted
- **Date**: 2026-11-28
- **References**: `repo-ref/parley/`, `repo-ref/xilem/`, `repo-ref/accesskit/`, `repo-ref/godot/scene/gui/`

## Context

UI frameworks degrade in latency and maintainability when they wrap upstream layout or shaping engines with custom fallback solvers, bolt RTL and safe-area units on late, or rebuild full accessibility trees on every frame. Fret delegates layout and typography directly to `taffy` and `parley` while keeping invalidation strictly incremental and host-neutral.

## Decision

### 1. Incremental `taffy` Layout, Responsive Units & Logical RTL (`fret-core::layout`)
- Split authored `NodeStyle` into compact retained flags, layout, and visual columns with sparse edge, grid, and decoration data. Leaf nodes do not reserve child lists; dedicated setters mutate the affected column directly.
- Retain layout results keyed by `NodeId` and use sparse Taffy probe caches for nodes that need them. Resolve dirty styles once in `LayoutState::sync` and lend `&Style` references to Taffy's flex, grid, leaf, and positioning algorithms. The resolved-style arena stays on the solving thread and rebuilds transparently if a `UiTree` moves across threads.
- **Responsive `Length` & `ViewportMetrics`**:
  - Dimensions use a compact `Length` representation (`Auto`, `Px`, `Percent`, `Vw`, `Vh`, `Vmin`, `Vmax`, `Rem`, `SafeInset`, plus composite `calc`/`min`/`max`/`clamp` expressions).
  - `UiTree::layout(LayoutPass::new(metrics))` accepts `ViewportMetrics { size, safe_area, root_font_size }` and tracks a 1-byte `UnitFlags` column so viewport/safe-area/rem changes re-sync only nodes referencing those units.
- **Native RTL Layout**:
  - `LayoutDirection` (`Inherit | Ltr | Rtl`) resolves down from `UiTree::root_direction` directly into `taffy::Style::direction`.
  - Logical-aware 4-sided `EdgeInsets` (`start`, `end`, `top`, `bottom` + optional physical `left`/`right` overrides) resolve inside `to_taffy(resolved_dir, viewport)`.
- On `DirtyFlags::LAYOUT`, sync only dirty styles and re-solve from the nearest layout containment boundary. Publish only changed parent-relative rectangles.
- Compose layout position, scroll, and animation into one forward surface projection (inverting only for pointer picking). Scroll views track `overflow_x` and `overflow_y` independently, reclamping offsets after solve and propagating `scroll_into_view` through enclosing scrollers.
- **Explicit ban**: No custom fallback layout solver outside `taffy`.

### 2. Native `parley` Shaping, Optical Typography & Two-Tier Cache (`fret-core::text`)
- Retain reusable `parley::FontContext` and `parley::LayoutContext` scratch buffers (zero steady-frame allocations) and delegate line breaking (UAX#14), BiDi, font fallback, and alignment directly to `parley::Layout::break_all_lines`. **Never implement a custom line-wrapper.**
- Support `TextDirection` (`Auto | Inherit | Ltr | Rtl`) and BCP-47 `locale` wired into Parley and hashed into `TextKey`. Omitting `max_width` on unwrapped `Alignment::Start` text is valid only when `!layout.is_rtl()`.
- **Optical alignment & post-shaping reveal**:
  - Cache per-face `cap_height_ratio` for `TextBoxTrim` (`Auto | None | CapAlphabetic | CapBaseline`) and compute one physical-snapped logical text origin driving glyphs, caret, selection, hit-testing, UTF-16 ranges, IME rects, and Parley first-line baseline for Taffy `align-self: baseline`.
  - Post-shaping reveal (`visible_chars` / `visible_ratio`) reuses full-paragraph shaping so typewriter reveals never jump words across lines; selection and accessibility visibility follow the node's explicit reveal contract.
- **Pure-data rich text boundary**: Expose compact `RichText` (`Vec<TextSpan>` + `parley::InlineBox` slots) directly over `parley::RangedBuilder`. Markup parsers (Markdown, BBCode) and syntax highlighters stay strictly outside core.
- Separate lightweight intrinsic metric measurement from glyph emission so Taffy probe passes never construct glyph run vectors. Key `TextLayoutCache` by `(TreeId, NodeId)` with byte-budget LRU eviction; hosts may share one `TextLayoutCache` across multiple surfaces.
- Forward `parley/complex-scripts` through an opt-in Cargo feature `complex-scripts` (default OFF) for ICU4X dictionary segmentation.

### 3. UTF-16 IME, Host Query & Hostless Editing (`fret-core::text`)
- Keep UTF-8 grapheme/word boundaries, sparse `TextEditState`, editing Undo/Redo history, and UTF-16 platform IME query/replace methods (`Utf16Range`, `ImePurpose`) in `fret-core::text`.
- Secret text shapes the configured mask glyph per grapheme while keeping identical byte-boundary maps across paint, hit-test, selection, and UTF-16 geometry; secret fields suppress clipboard export.
- Reject conflicting accessibility text edits while IME preedit composition is active so CJK composition is never dropped or double-committed.
- Window deactivation preserves editor sessions and dims selection; focus transfer commits pending composition under the binding's commit policy; Escape cancels active composition first before triggering dialog dismissal.

### 4. Host-Neutral Incremental Semantics & AccessKit (`fret-core::semantics` + `fret-a11y`)
- `fret-core` never depends on `accesskit`; it stores a sparse `SemanticsNode` column (role, label, value, description, flags, action capabilities, numeric range, live priority, placeholder, orientation, popup kind, relationships, and logical collection position/size).
- Structural mutations mark `DirtyFlags::A11Y` on the modified parent. Accessibility deltas are tracked only while an `A11yCursor` is subscribed; each projection pulls unseen changes through `&UiTree` read-only and rebuilds from snapshot if lagged.
- Publish parent-local bounds with AccessKit scroll/transform nodes; 2.5D perspective subtrees project surface bounds and collapse behind-horizon nodes to empty bounds with incremental descendant invalidation.
- Use bit 63 for synthetic projection and `Role::TextRun` IDs (`<= 255` chars per run for `u8` word starts). Project the active modal branch while open and gate published focus on OS window activation.
- `fret-a11y` emits incremental `accesskit::TreeUpdate` patches, validates `ActionRequest`s against presented scope and capabilities, and hands `SemanticActionRequest`s to host controllers.

### 5. Font Discovery Strategy & Text Scope Boundary
- **UI typography scope (not an IDE/DTP kernel)**: Fret targets game HUDs, 3D/GPU studio workbenches, forms, multi-line inputs, and bounded inline rich text (`RichText`). Rope-backed multi-million-line code editors, full syntax-highlighting IDE buffers, and print/PDF publishing engines remain outside core scope.
- **Single native font stack (`parley` + `fontique`)**: System font discovery is gated behind the optional `system-fonts` Cargo feature (default ON in `fret-host`, optional in hostless embedding) and delegates directly to `parley`/`fontique` native platform providers (CoreText on macOS, DirectWrite on Windows, Fontconfig on Linux, system XML on Android) so layout, shaping, variable fonts, and script fallback share one font index without duplicating font databases in memory.
- **Zero-system-dependency deployment path**: `TextLayoutCache::register_font_blob` / `register_font_bytes` (plus optional `bundled-fonts` and bundled OFL UI fonts in `@fret-ui/app` & `@fret-ui/studio`) is a first-class deterministic path for `wasm32`, game asset paks, and minimal Linux containers lacking `libfontconfig`.

## Consequences

- `fret-core` remains hostless while delivering responsive safe-area/RTL layout, native Parley typography and IME, and incremental multi-surface AccessKit projection.
