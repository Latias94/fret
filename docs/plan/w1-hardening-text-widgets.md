# Plan `W1` (`M3-Fix + M4`): M3 Hardening, Core Compression, Text/IME/RichText, Typed DnD, All 12 Primitives, Fenwick `VirtualAxis` & `UiReflect`

- **Status**: `[DONE]`
- **Owning ADRs**: [ADR-0001](../adr/0001-hostless-topology-and-budgets.md), [ADR-0002](../adr/0002-three-tier-state-and-reactive-bindings.md), [ADR-0004](../adr/0004-drawlist-and-lean-wgpu-pipeline.md), [ADR-0005](../adr/0005-incremental-layout-text-ime-and-a11y.md), [ADR-0006](../adr/0006-headless-behaviors-widgets-and-reflection.md), [ADR-0007](../adr/0007-unified-input-focus-keymaps-and-dnd.md), [ADR-0009](../adr/0009-extension-boundaries-testing-macros-and-ecosystem.md)
- **Target Files**:
  - `crates/fret-core/src/{input.rs,behaviors.rs,tree.rs,layout.rs,text.rs,paint.rs,observe.rs}`
  - `crates/fret-core/tests/`
  - `crates/fret-data/src/{blueprint.rs,expr.rs,store.rs,patch.rs,motion.rs,macros.rs}`
  - `crates/fret-wgpu/src/{renderer.rs,renderer/resources.rs,atlas.rs,batch.rs,shaders/*.wgsl}`
  - `crates/fret-wgpu/tests/pixel_tests.rs` (moved out of `src/renderer/pixel_tests.rs`)
  - `crates/fret-host/src/hot_reload/{fs.rs,atlas.rs}`, `examples/hud_glow.wgsl`
  - `crates/fret-widgets/src/{primitives.rs,virtual_list.rs,inspector.rs}`, `crates/fret-widgets/tests/`

---

## Why This Combined Wave

1. **`M3` review uncovered 6 `[P0]` bugs and a hard LOC bottleneck (`fret-core` at `5,979 / 6,000` LOC)** that directly block `M4`'s interactive controls (`TextInput`, `DragNumber`, `Dropdown`, `TreeView`, `Viewport`) and `M4`/`M5` core code room.
2. Fixing `M3` + compressing core crates first, then implementing `M4` in the same cohesive wave delivers the **entire hostless, WASM-ready UI & widget runtime** end-to-end with zero intermediate churn.

Refactor fearlessly with zero backwards-compatibility shims.

---

## Part A: M3 Hardening (All 6 `[P0]` + `[P1]` Fixes) & LOC Compression

### A1. Fix All 6 `[P0]` Bugs
1. **Viewport children clickable (`crates/fret-core/src/input.rs:1047-1114`)**: Only treat `target` itself (not its ancestor chain `path`) as an interactive `Viewport` hit so HUD buttons/toolbars parented under a `Viewport` receive press/capture/click/cursor normally without leaking `viewport_hit`.
2. **Non-trapping `FocusScope { trap: false }` must not trap focus (`crates/fret-core/src/behaviors.rs:643-649, 728-799`)**: Restrict hard `navigation_scope` boundaries in `tab_focus` and `spatial_focus` to trapping scopes (`trap: true`) and `layers.trap()`. Non-trapping scopes only supply local `remember_last`/`tab_order` and allow navigation to exit cleanly.
3. **Modal `shield` capture cancel & `suppressed` hygiene (`crates/fret-core/src/input.rs:659-669, 973-1035`)**: Return immediately (`consumed: true`) when `shield` cancels an active capture (no fall-through into overlay hover/press/re-capture); deduplicate `suppressed`; remove `capture.id` from `suppressed` inside `capture_pointer()`; only swallow post-cancel `Move`/`Wheel` while the button is actually held (still consuming matching `PointerUp` for non-leakage).
4. **Cap zoomed glyph raster size & geometric zoom binning (`crates/fret-wgpu/src/{renderer.rs:1046-1049, atlas.rs:260-265, 389-440}`)**: Cap rasterized `key.size_px_q4` in `atlas.rs` to an atlas-safe ceiling strictly `< PAGE_SIZE - 2` (e.g., `MAX_GLYPH_PX = 128` or `256`) so GPU bilinear scaling handles huge zooms without ever hitting irreversible `GlyphAtlasFull` or 64 MB pages; replace linear `1/16` zoom binning with geometric/octave binning (e.g., 4 steps/octave clamped to `[0.25, max_zoom]`).
5. **Windows nested `AssetUri` in `FsAssetProvider` (`crates/fret-host/src/hot_reload/fs.rs:112, 208, 38, 173`)**: Join URI segments individually (`uri.as_str().split('/').fold(self.root.clone(), PathBuf::join)`) so Win32 `\\?\` verbatim paths never contain `/` and always match `notify` paths.
6. **macOS `kqueue` atomic-save rewatch & burst multi-file creation (`crates/fret-host/src/hot_reload/fs.rs:147-192`)**: Treat directory `Create`/`Remove`/`Modify(Name)` events as affecting tracked assets in that parent directory; re-watch `resolved` whenever a tracked asset's symlink target/inode changes or transitions from missing/error back to `Ready` (fixing internal symlinks, Vim/Emacs two-step rename saves, and `tex-packer` `atlas.png` + `atlas.json` burst writes).

### A2. Fix High-Priority `[P1]` Findings
- **`fret-core`**:
  - `PointerUp` (`input.rs:1026-1032`): re-hit-test hover for non-touch pointers (`Mouse`/`Pen`/`Ray`) instead of unconditionally clearing `:hover`; track captured/pressed `PointerButton` so right-click `PointerUp` never aborts an active LMB drag.
  - `Affine2::inverse` (`tree.rs:1175-1189`): reject `det.abs() < 1e-6`; `ray_plane_to_ui_point` (`input.rs:458-500`): use scale-invariant epsilon `denom.abs() > 1e-6 * (normal_sq * dir_sq).sqrt()` (supporting small diegetic VR quads).
  - Layer & focus edge cases (`tree.rs:567-580`, `behaviors.rs:367-398, 553-560`): close open layers in a removed subtree *before* `recover_focus` so `Menu`/`Popover` `return_focus` is preserved; respect nested trapping `FocusScope` inside an active `Modal`.
  - `Keymap`/`dispatch_keys` (`input.rs:1178-1298`): keep `Modal` focus valid when a non-focusing `Popover` opens above it; change `editing || self.bubble(...)` to `self.bubble(...) || editing` so text-editing nodes receive `"key-down"`; aborting a pending chord on `Escape` must not leak `"cancel"`; ignore empty `ImePreedit { text: "", .. }` so OS composition clear never wedges keyboard input.
  - Motion & transforms (`behaviors.rs:1234-1317`, `tree.rs:1264-1276`): clamp `MotionProperty::Opacity` targets to `0.0..=1.0`; apply `reduced_motion` snapping to non-looping spatial `keyframes` animations; defer `refresh_affines()` via a dirty flag (eliminating `O(T² × depth)` recomputation during `tick_animations`).
  - Also sanitize non-finite `scroll_by` deltas (`tree.rs:1317`) and `SpatialNav::score` / `compute_placement` / `Curve::sample` NaN edge cases, and add `SelectionModel::{iter, len, is_empty, anchor}` getters.
- **`fret-wgpu`**:
  - Wire `Globals::target_encoding` in `target_color(...)` (software sRGB encode when rendering linear UI to an `SrgbEncoded` non-sRGB swapchain like default WebGPU `bgra8unorm`, or explicitly distinguish `Linear` vs `SrgbEncoded` in `PassTargetKey`), and wrap `examples/hud_glow.wgsl:32` in `target_color(...)` + guard zero-base `pow` at line `25`.
  - Guard `sampled_color()` premultiplied-sRGB path (`resources.rs:413`) with `if texel.a > 0.0 { rgb = srgb_to_linear(min(rgb / texel.a, vec3<f32>(1.0))) * texel.a; } else { rgb = vec3<f32>(0.0); }`.
  - Guard `NaN` bounds in `Geometry::push` and clamp `SdfQuad` `opacity` to `0.0..=1.0` + finite `shadow_blur`; cull clipped off-screen glyphs before `atlas.tile(...)` rasterization; avoid unbounded empty-glyph entry leaks in `GlyphAtlas::entries`.
- **`fret-data` & `fret-host`**:
  - Fix custom props starting with `padding-`/`margin-`/`inset-` being dropped (`patch.rs:1392-1396`, `blueprint.rs:416`).
  - Normalize `CustomTagSpec` RHS property names (`patch.rs:936`) and support `(color)"#..."` KDL annotation or `Color`/`Length` coercion on custom prop specs (`blueprint.rs:268-270`).
  - Clear `Snapshot::resolved = None` on failure/escape in `fs.rs:38-46`; apply `t = 0.0` immediately on `set_animation` to avoid 1-frame flash; add `$(#[$meta:meta])*` attribute & `$crate`/qualified path hygiene to `macros.rs`.

### A3. Mandatory LOC Compression (Before Writing Part B)
- **`fret-wgpu`**: Move `crates/fret-wgpu/src/renderer/pixel_tests.rs` (1,400 LOC) to `crates/fret-wgpu/tests/pixel_tests.rs` (keeping only tiny white-box checks if needed) → **`fret-wgpu` drops from `4,171` to `≤ 2,900 / 6,000 LOC`**.
- **`fret-core`**: Compress `behaviors.rs` (unify `read_motion`/`write_motion`, single-pass DFS `tab_candidate`, simplify `RovingFocus::step`), `input.rs` (`take_by` pointer helper, flatten `pointer()`/`dispatch_keys()`), `tree.rs` (`parse_enum` macro table, `TOPOLOGY_DIRTY` const), `layout.rs`, `text.rs`, `observe.rs` → reclaim **≥ 1,250 LOC** (`5,979 → ≤ 4,700` *before* Part B, finishing `W1` at **`≤ 5,500 / 6,000 LOC`** so ≥ 500 LOC remains for `M5` `semantics.rs`, which will also subsume `observe.rs`'s stub enums).
- **`fret-data`**: Add shared `fail`/`need` helpers, compress `patch.rs`, `motion.rs`, `blueprint.rs`, `store.rs`, `expr.rs` → **`fret-data ≤ 3,950 / 5,000 LOC`** (reclaiming ≥ 1,050 LOC headroom for `W2` `PatchOp` sandbox).

---

## Part B: `M4` — Text Editing/IME/RichText, Typed DnD, All 12 Primitives, Fenwick `VirtualAxis` & `UiReflect` Inspector

### B1. Text Editing, UTF-16 CJK IME & Pure-Data `RichText` (`crates/fret-core/src/text.rs`, `tree.rs`, `paint.rs`)
- UTF-8 grapheme/word/line cursor & selection navigation (`unicode-segmentation`).
- Sparse `SecondaryMap<NodeId, TextEditState>` (draft buffer, caret/selection, IME `marked_range`, `is_editing`, undo/redo history or clean edit helpers).
- Platform-neutral UTF-16 IME query/mutation contract (`selected_range_utf16`, `marked_range_utf16`, `text_for_range`, `bounds_for_range`, `char_index_for_point`, `replace_text_in_range_utf16`).
- Read-gating so incoming `DataStore` updates never clobber active typing, plus rejection of conflicting programmatic/a11y edits while IME preedit is active.
- **Pure-data `RichText` (`TextSpan` + `parley::InlineBox`)**: Support per-range color/weight/size/underline spans and inline placeholder boxes (for inline game `[A]` prompts / currency icons) directly over `parley::RangedBuilder`. Keep Markdown, BBCode, and syntax highlighters strictly outside core.

### B2. Host-Neutral Transfer Drag-and-Drop (`crates/fret-core/src/input.rs`, `tree.rs`)
- `DragKindId(u32)`, `DragPayload { kind, handle: u64, text: Option<SmolStr> }`, `DropZone::{Inside, Before, After}`, sparse `drag_sources` / `drop_targets`, top-layer `PointerEvents::None` drag preview, `UiAction::DragDrop`, `PseudoState::DRAG_OVER`, and detachable `take_drag_session` / `resume_drag_session` ready for `W2` cross-window `dockspace` transfer.

### B3. All 12 Canonical Primitives (`crates/fret-widgets/src/primitives.rs`)
- Complete interaction, keyboard/gamepad, focus, cue, and state wiring for strictly ≤ 12 orthogonal primitives:
  `Box`, `Text`, `Sprite` (9-slice), `Button`, `TextInput`, `ScrollView`, `DragNumber` (Unity-style click-to-type vs pointer-locked drag-scrubbing numeric control with `EditPhase::{Begin, Live, Commit, Cancel}`), `Toggle`, `Dropdown` (using `LayerStack` + `compute_placement` + `RovingFocus`), `TreeView` (expand/collapse + `SelectionModel` + `DragSession` reparenting), `Tabs` (using `RovingFocus` + `KeepLifecycle`), and `Viewport` (with explicit `uv` + letterbox/content sub-rect input mapping).
- Zero hardcoded shadcn/Material 3 styles — consume the 36-token Canonical Semantic Token Contract (`ADR-0009`).

### B4. Composable 100k+ Virtualization (`crates/fret-widgets/src/virtual_list.rs`)
- Pure-math `VirtualAxis`: `SizeModel::Uniform` `O(1)` + `SizeModel::Variable(FenwickTree<f64>)` `O(log N)` point-resize/prefix/lookup, `lanes`, `sticky_headers` push-off planner, `pinned_indices` (protects focused row / frozen column), and `ScrollAnchor::End` + same-frame resize/prepend `scroll_delta` compensation.
- Keyed `NodePool<K>` preserving surviving `NodeId`s across scrolls in a fixed `visible + 2*overscan*lanes + pinned` pool, paired with external `SelectionModel` (composable into downstream 2D grids, multi-column TreeTables, sticky section lists, and reverse chat/logs).

### B5. Full `UiReflect` Inspector (`crates/fret-widgets/src/inspector.rs`)
- Collapsible categories + typed editors (`Bool` → `Toggle`, `Int`/`Float`/`Vec2`/`Vec3`/`Vec4` → `DragNumber`, `Enum` → `Dropdown`, `String` → `TextInput`, `Color` → swatch/channel fields, `read_only` gating), emitting `UiAction::SetPath` with `EditPhase::{Begin, Live, Commit, Cancel}` for single-step Undo/Redo coalescing.

---

## Acceptance Gate
1. Dedicated regression tests covering every `[P0]` and `[P1]` fix in Part A (viewport child click, non-trapping `FocusScope` exit, modal `shield` no-fallthrough, zoomed glyph cap without `GlyphAtlasFull`, Windows verbatim-path segment join, macOS `kqueue` symlink/burst reload, `padding-*` custom prop, `CustomTagSpec` alias & color, `sampled_color` overshoot/zero-alpha, `target_encoding`).
2. Full Part B unit/integration suites: UTF-16 CJK IME preedit/commit/cancel & emoji/grapheme cursor motion, `RichText` multi-color spans + `InlineBox`, typed `DragSession` reparenting/cancel/detach-resume, all 12 primitives, 100k-row `VirtualAxis` + `NodePool` constant pool count + sticky header push-off + reverse-anchor stability, `DragNumber` `Begin..Live..Commit..Cancel` Undo coalescing, and `UiReflect` round-trip edits.
3. All 4 required checks (`fmt`, `test`, `clippy -D warnings`, `check_boundaries.py`) + `wasm32-unknown-unknown` pass cleanly, with **`fret-core ≤ 5,500`**, **`fret-data ≤ 3,950`**, **`fret-wgpu ≤ 2,900`**, and **`fret-widgets ≤ 3,500`**.
4. Mark `W1` (`M3-Fix + M4`) `[DONE]` in `docs/development-plan.md` when finished.
