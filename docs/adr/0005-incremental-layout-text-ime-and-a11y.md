# ADR-0005: Incremental `taffy` Layout, Native `parley`, Responsive RTL, IME & A11y

- **Status**: Extended by [ADR-0014](./0014-declarative-cascade-color-algebra-rendering-and-scoped-context.md) (optical typography & 2.5D accessibility projection)
- **Date**: 2026-11-28
- **References**: `repo-ref/parley/`, `repo-ref/xilem/`, `repo-ref/accesskit/`, `repo-ref/godot/scene/gui/`

## Context

UI frameworks frequently degrade in both latency and maintainability when they wrap upstream layout/shaping engines with custom fallback solvers, ignore RTL/safe-area units until after widgets ship, or rebuild full accessibility trees on every frame. Fret delegates layout and typography directly to `taffy` and `parley` while keeping invalidation strictly incremental and host-neutral.

## Decision

### 1. Incremental `taffy` Layout, Responsive Units & Logical RTL (`fret-core::layout`)
- Split authored `NodeStyle` into compact retained flags, layout, and visual columns with sparse edge, grid, and decoration data. Leaf nodes don't reserve child lists. Dedicated setters update the affected column directly.
- Retain layout results keyed by `NodeId` and use sparse Taffy probe caches for nodes that need them. Fixed boxes share equal final results after measurement. Resolve dirty styles once in `LayoutState::sync` and lend references to Taffy's flex, grid, leaf, and positioning algorithms. The resolved-style arena stays on the solving thread because Taffy's pointer-tagged styles are not transferable. Moving a `UiTree` between threads rebuilds only that projection at its next solve.
- **Responsive `Length` & `ViewportMetrics`**:
  - Replace raw pixel-only layout dimensions with a compact `Copy` `Length` enum: `Auto | Px(f32) | Percent(f32) | Vw(f32) | Vh(f32) | Vmin(f32) | Vmax(f32) | Rem(f32) | SafeInset(SafeEdge, f32)`.
  - `Length::Percent(50.0)` represents `50%`, in the same units as the viewport-relative variants.
  - `NodeStyle` applies min and max dimensions and aspect ratio through Taffy. A contained incremental solve uses the outer size already assigned by its parent.
  - `UiTree::layout(LayoutPass::new(metrics))` uses `ViewportMetrics { size: [f32; 2], safe_area: Edges<f32>, root_font_size: f32 }` for logical size, mobile notches, TV overscan, and root font scaling. `UiTree::node_mut(id)` borrows a live node for fallible style and geometry edits.
  - Track a 1-byte `UnitFlags` column on `UiTree` so viewport/safe-area/rem changes re-sync ONLY nodes using viewport-relative units.
- **Native RTL Layout**:
  - `NodeStyle::direction: LayoutDirection` (`Inherit | Ltr | Rtl`) resolves down from `UiTree::root_direction` and passes directly into `taffy::Style::direction` (`taffy 0.16` natively mirrors Flex Row, Grid alignment, and scroll gutters).
  - Store logical-aware 4-sided `EdgeInsets` (`start`, `end`, `top`, `bottom` + optional physical overrides `left`, `right` for non-mirroring HUD elements like minimaps/compasses) and resolve to physical `taffy::Rect` inside `to_taffy(resolved_dir, viewport)`.
- On `DirtyFlags::LAYOUT`, sync only dirty Taffy styles and re-solve from the nearest layout containment boundary (viewport or fixed-size scroll/clip container). Publish only changed parent-relative rectangles. Descendants do not need to be republished when an ancestor moves.
- Compose layout position, scroll, and animation into one forward surface projection. Invert it only for mapping pointer coordinates. Paint and hit testing use the same child clip shape, and candidate geometry uses the accumulated surface clip.
- Scroll views track `overflow_x` and `overflow_y` independently. Each solve reclamps affected scroll offsets to the current content range. `scroll_into_view` propagates through enclosing scrollers up to the supplied surface.
- Cache leaf text measurements per solve keyed by `(NodeId, known_size_bits, avail_space_key)` invalidated by a node content+font-revision fingerprint.
- **Explicit ban**: No custom fallback layout solver outside `taffy`.

### 2. Native `parley` Shaping, Locale/BiDi & Two-Tier Cache (`fret-core::text`)
- Retain one `parley::FontContext` and one reusable `parley::LayoutContext` scratch buffer (zero steady-frame allocations).
- Delegate line breaking (UAX#14), bidi, font fallback, and alignment directly to `parley::Layout::break_all_lines(max_width)`. **Never implement a custom text line-wrapper.**
- Extend `TextStyle` with `direction: TextDirection` (`Auto | Inherit | Ltr | Rtl`) and `locale: Option<SmolStr>` (BCP-47, e.g. `"zh-Hans"`, `"ja-JP"`, `"ar-SA"`), wired to `parley` `builder.set_base_direction(...)` and `StyleProperty::Locale(...)` and hashed into `TextKey`.
- **RTL width-key invariant**: Omitting `max_width` on unwrapped `Alignment::Start` text is valid ONLY when `!layout.is_rtl()` (in RTL, `Start` right-aligns against the container width).
- **Pure-Data Rich Text Boundary (M4)**: Expose a compact data-only `RichText` (`Vec<TextSpan>` for per-range color/weight/size/underline + `parley::InlineBox` slots for inline game button/currency icons) directly over `parley::RangedBuilder`. Markup parsers (Markdown, BBCode, game dialogue tags) and syntax highlighters (`tree-sitter`/`syntect`) stay strictly outside core and feed `Vec<TextSpan>` into Fret.
- Separate lightweight intrinsic metric measurement (`min_content` / `max_content`) from glyph emission so Taffy probe passes never construct glyph run vectors.
- The reusable `TextLayoutCache` keys entries by `(TreeId, NodeId)` and evicts layouts by an estimated byte budget. Shaped ellipses are shared. Editor geometry is installed only with mutable tree access, while paint, IME queries, and accessibility can project it without mutating the retained edit.
- `LayoutPass::with_text` invalidates measurements when the font scope or scale changes. `LayoutPass::with_measure` can supply non-text measurements during the same solve. Editor geometry, inline boxes, and semantic lines resolve on demand at the computed content width. Extraction stamps the text cache's namespace and font revision on the `DrawList`. [ADR-0004](./0004-drawlist-and-lean-wgpu-pipeline.md)
- Forward `parley/complex-scripts` through an opt-in Cargo feature `complex-scripts` on `fret-core` (re-exported by `fret-data`/`fret-widgets`/`fret-host`, default OFF) so CJK/SEA hosts enable ICU4X dictionary segmentation through Fret's dependency surface without depending on `parley` directly.

### 3. UTF-16 IME, Host Query & Clipboard Helpers (`fret-core::text`)
- Keep UTF-8 grapheme and word boundaries in `fret-core::text`. Parley resolves visual movement and affinity at soft wraps. Vertical and page movements keep the preferred column across short lines.
- Store editing state in a sparse `SecondaryMap<NodeId, TextEditState>` column. The platform IME methods (`selected_range_utf16`, `marked_range_utf16`, `text_for_range_utf16`, `bounds_for_range_utf16`, `char_index_for_point_utf16`, `replace_text_in_range_utf16`) use UTF-16 indices and `Utf16Range` for half-open ranges.
  - `TextEditConfig` selects single-line or multiline editing. A multiline editor accepts Enter and can submit on Primary+Enter. A single-line paste removes CR and LF.
  - Secret text shapes the configured replacement glyph for each grapheme. The same byte-boundary map drives paint, hit-testing, selections, and UTF-16 candidate geometry. `UiTree::ime_query(root, &mut text)` reports `ImePurpose::Password` for secret editors.
  - An editor pans inside its content box to reveal the caret. Focusing a node or moving an active caret also reveals it in enclosing scroll views.
  - The focused editor owns Undo and Redo. It retains bounded text deltas with selection and affinity, coalescing adjacent typed graphemes and consecutive deletions. Pasting and committing composition each form their own edit.
  - Window deactivation preserves the editor session and dims its selection. Changing the focused node commits pending composition under the binding's commit policy. Escape cancels the composition and restores its replaced text and selection. Native IME updates are sent when the effective purpose, enablement, or cursor area changes.
  - `tick_caret(dt)` advances the virtual caret and multi-click clock. An active caret blinks unless reduced motion is enabled. Selectable plain or rich prose exposes selection and copy without a write session.
  - `copy_selection`, `cut_selection`, and `paste_text` take the surface root and enforce the current interaction scope, editing eligibility, and active preedit rules. Secret fields suppress clipboard export.
- Reject conflicting accessibility text edits while IME preedit composition is active so CJK composition is never dropped or double-committed.

### 4. Host-Neutral Incremental Semantics & AccessKit (`fret-core::semantics` + `fret-a11y`)
- `fret-core` NEVER depends on `accesskit`. It stores a sparse `SemanticsNode` column with the role, label, value, description, flags, action capabilities, numeric range, live priority, placeholder, orientation, popup kind, relationships, and source information. Virtualized items keep their one-based logical position and full collection size as their retained nodes enter and leave the viewport.
- **Incremental A11y Invariants**:
  - Structural mutations (`append_child`, `remove_subtree`) MUST mark `DirtyFlags::A11Y` on the modified `parent` so AccessKit always receives updated child lists.
- Track accessibility changes only while an `A11yCursor` is subscribed. Each projection independently pulls unseen changes through `&UiTree`. Geometry updates cover scroll, transform, and origin changes. Full updates cover topology, size, and semantic properties. A lagging subscriber rebuilds from the current snapshot.
- Publish parent-local bounds and compose each scroll or local transform through AccessKit. A scroll viewport exposes its logical offset and range and owns a fixed-size transform node above its child list. Scrolling updates the viewport and its transform without rebuilding descendant nodes or text runs.
- Use bit 63 for synthetic projection nodes and `Role::TextRun` IDs. Reuse each projected line's run IDs while editing it. Directional runs carry Parley's character advances and local bounds and contain at most 255 characters so AccessKit's `u8` word starts remain valid. Preserve both sides of a soft-wrap boundary and publish an empty caret run after a trailing hard break.
- Project the active modal branch and its overlays while it is open. Gate published focus on OS window activation, preserving Fret's internal focus and editor state across window blur.
- `fret-a11y` emits incremental `accesskit::TreeUpdate` patches without clearing shared state. It validates `ActionRequest`s against the presented input scope and node capabilities, then routes native edits or hands `SemanticActionRequest` to the application's controllers. `GraftTarget` supplies the logical tree ID and scale. Window hosts deliver the updates in order to their platform adapter. [ADR-0009](./0009-extension-boundaries-testing-macros-and-ecosystem.md)

## Consequences

- `fret-core` stays hostless while delivering responsive safe-area layout, native RTL/CJK locale typography, and editor-grade IME. The same semantics feed AccessKit, the Visual Inspector, and headless semantic tests.
