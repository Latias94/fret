# ADR-0005: Incremental `taffy` Layout, Native `parley`, IME & A11y

- **Status**: Accepted
- **Date**: 2026-11-28
- **References**: `repo-ref/parley/`, `repo-ref/xilem/`

## Context

UI frameworks frequently degrade in both latency and maintainability when they wrap upstream layout/shaping engines with custom fallback solvers or rebuild full accessibility trees on every frame. Fret delegates layout and typography directly to `taffy` and `parley` while keeping invalidation strictly incremental.

## Decision

### 1. Incremental `taffy` Layout Bridge (`fret-core::layout`)
- Maintain a persistent 1:1 `TaffyTree<NodeId>` mirrored to `UiTree`'s `SlotMap<NodeId, _>` via `SecondaryMap<NodeId, taffy::NodeId>`, paired with subtree dirty counters.
- On `DirtyFlags::LAYOUT`, sync only dirty Taffy styles/children and re-solve from the nearest layout containment boundary (viewport or fixed-size scroll/clip container) rather than invalidating the whole window.
- Cache leaf text measurements per solve keyed by `(NodeId, known_size_bits, avail_space_key)` invalidated by a node content+font-revision fingerprint.
- **Explicit ban**: No custom fallback layout solver outside `taffy`.

### 2. Native `parley` Shaping & Two-Tier Cache (`fret-core::text`)
- Retain one `parley::FontContext` and one reusable `parley::LayoutContext` scratch buffer (zero steady-frame allocations).
- Delegate line breaking (UAX#14), bidi, font fallback, and alignment directly to `parley::Layout::break_all_lines(max_width)`. **Never implement a custom text line-wrapper.**
- Store per-node `CachedTextLayout` keyed by `(text_hash, style_hash, font_db_rev, max_width_bits, scale_bits)` (omitting `max_width` when wrapping is disabled and start-aligned).
- Separate lightweight intrinsic metric measurement (`min_content` / `max_content`) from glyph emission so Taffy probe passes never construct glyph run vectors.

### 3. UTF-16 IME & Grapheme Navigation (`fret-core::text`)
- Implement compact UTF-8/grapheme/word-boundary navigation (~400–500 LOC) directly in `fret-core::text`.
- Store editing state in a sparse `SecondaryMap<NodeId, TextEditState>` column exposing the standard platform IME contract (`selected_range_utf16`, `marked_range_utf16`, `text_for_range`, `bounds_for_range`, `char_index_for_point`, `replace_text_in_range_utf16`).
- Reject conflicting accessibility text edits while IME preedit composition is active so CJK composition is never dropped or double-committed.

### 4. Host-Neutral Incremental Semantics & AccessKit (`fret-core::semantics` + `fret-host::a11y`)
- `fret-core` NEVER depends on `accesskit`. It stores a sparse `SemanticsNode` column (role, label, value, focusable/checked/expanded/disabled flags, text-run offsets) and marks `DirtyFlags::A11Y` on mutation.
- `fret-host::a11y` consumes ONLY `DirtyFlags::A11Y` dirty nodes to emit incremental `accesskit::TreeUpdate` patches and maps AccessKit actions back into standard `UiAction`s with `ChangeSource::Programmatic`.

## Consequences

- `fret-core` stays hostless and ≤ 6,000 LOC while delivering editor-grade CJK IME, crisp text caching, and incremental desktop accessibility.
