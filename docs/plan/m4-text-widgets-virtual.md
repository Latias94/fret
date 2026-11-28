# Plan `M4`: Text Editing / UTF-16 CJK IME, Pure-Data `RichText`, Typed DnD, All 12 Primitives, Fenwick `VirtualAxis` & `UiReflect` Inspector

- **Status**: `[PENDING]`
- **Owning ADRs**: [ADR-0002](../adr/0002-three-tier-state-and-reactive-bindings.md), [ADR-0005](../adr/0005-incremental-layout-text-ime-and-a11y.md), [ADR-0006](../adr/0006-headless-behaviors-widgets-and-reflection.md), [ADR-0007](../adr/0007-unified-input-focus-keymaps-and-dnd.md), [ADR-0009](../adr/0009-extension-boundaries-testing-macros-and-ecosystem.md)
- **Target Files**:
  - `crates/fret-core/src/{text.rs,input.rs,tree.rs,paint.rs}`
  - `crates/fret-widgets/src/{primitives.rs,inspector.rs,virtual_list.rs}`

---

## Deliverables

### 1. Text Editing, UTF-16 CJK IME & Pure-Data `RichText` (`fret-core::text`)
- UTF-8 grapheme/word/line navigation (`unicode-segmentation`).
- Sparse `SecondaryMap<NodeId, TextEditState>` (draft buffer, selection/caret, IME `marked_range`, `is_editing`).
- Platform-neutral UTF-16 IME query/mutation contract (`selected_range_utf16`, `marked_range_utf16`, `text_for_range`, `bounds_for_range`, `char_index_for_point`, `replace_text_in_range_utf16`).
- Read-gating so incoming `DataStore` updates never clobber active typing, plus rejection of conflicting a11y edits while IME preedit is active.
- **Pure-data `RichText` (`TextSpan` + `parley::InlineBox`)**: Support per-range color/weight/size/underline spans and inline box placeholders (for inline controller prompts `[A]` or currency icons) over `parley::RangedBuilder`. Keep Markdown, BBCode, and syntax-highlighting parsers strictly outside core.

### 2. Host-Neutral Transfer Drag-and-Drop (`fret-core::input`)
- `DragKindId`, `DragPayload { kind, handle, text }`, `DropZone::{Inside, Before, After}`, sparse `drag_sources`/`drop_targets`, top-layer `PointerEvents::None` drag preview, `UiAction::DragDrop`, and detachable `take_drag_session` / `resume_drag_session` for `M5` cross-window handoff.

### 3. All 12 Canonical Primitives (`fret-widgets::primitives`)
- Complete interaction + state wiring for strictly ≤ 12 orthogonal primitives: `Box`, `Text`, `Sprite` (9-slice), `Button`, `TextInput`, `ScrollView`, `DragNumber` (Unity-style pointer-locked drag-scrubbing numeric control), `Toggle`, `Dropdown`, `TreeView`, `Tabs`, and `Viewport` (with explicit `uv` + letterbox/content sub-rect input mapping).
- Zero hardcoded shadcn/Material 3 design-system bloat; style via the 36-token Canonical Semantic Token Contract.

### 4. Composable 100k+ Virtualization (`fret-widgets::virtual_list`)
- Pure-math `VirtualAxis`: `SizeModel::Uniform` `O(1)` + `SizeModel::Variable(FenwickTree<f64>)` `O(log N)` point-resize/prefix/lookup, `lanes`, `sticky_headers` push-off planner, `pinned_indices`, and `ScrollAnchor::End` + same-frame resize/prepend `scroll_delta` compensation.
- Keyed `NodePool<K>` preserving surviving `NodeId`s across scrolls in a fixed `visible + 2*overscan*lanes + pinned` pool, with selection/fold state stored externally in `SelectionModel` (composable into downstream 2D grids, multi-column TreeTables, sticky section lists, and reverse chat/logs).

### 5. Full `UiReflect` Inspector (`fret-widgets::inspector`)
- Collapsible categories + typed editors (`Bool` → `Toggle`, `Int`/`Float`/`Vec3` → `DragNumber`, `Enum` → `Dropdown`, `String` → `TextInput`, `Color` → swatch/fields), emitting `UiAction::SetPath` with `EditPhase::{Begin, Live, Commit, Cancel}` for single-step Undo/Redo coalescing.

---

## Acceptance Gate
1. Unit tests for CJK IME preedit/commit/cancel, emoji/grapheme cursor motion, `RichText` span colors + `InlineBox` placement, typed `DragSession` reparenting & cancel, 100k-row `VirtualAxis`/`NodePool` constant pool count + sticky header + reverse-anchor stability, `DragNumber` `Begin..Live..Commit` Undo coalescing, and `UiReflect` round-trip edits.
2. All 4 required checks + `wasm32-unknown-unknown` pass cleanly.
