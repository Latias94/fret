# Plan `W2` (`M5 + M6`): Multi-Window `winit` Host, Incremental `accesskit`, Full `dockspace` Protocol, `vello_gpu` Vector Seam, Self-Hosted Visual Inspector & Sandboxed `PatchOp`

- **Status**: `[DONE]`
- **Owning ADRs**: [ADR-0001](../adr/0001-hostless-topology-and-budgets.md), [ADR-0003](../adr/0003-fret-kdl-grammar-and-hot-reload.md), [ADR-0004](../adr/0004-drawlist-and-lean-wgpu-pipeline.md), [ADR-0005](../adr/0005-incremental-layout-text-ime-and-a11y.md), [ADR-0006](../adr/0006-headless-behaviors-widgets-and-reflection.md), [ADR-0007](../adr/0007-unified-input-focus-keymaps-and-dnd.md), [ADR-0008](../adr/0008-theming-i18n-assets-and-sandbox.md), [ADR-0009](../adr/0009-extension-boundaries-testing-macros-and-ecosystem.md)
- **Target Files**:
  - `crates/fret-core/src/{semantics.rs,observe.rs,tree.rs,input.rs,behaviors.rs,text.rs}`
  - `crates/fret-widgets/src/{primitives.rs,virtual_list.rs,inspector.rs}`
  - `crates/fret-wgpu/Cargo.toml`, `crates/fret-wgpu/src/{atlas.rs,renderer.rs,renderer/resources.rs,vello_layer.rs}`
  - `crates/fret-host/src/{session.rs,dock.rs,a11y.rs}`
  - `crates/fret-data/src/patch.rs` (or `crates/fret-data/src/sandbox.rs`)
  - `examples/editor.fret`

---

## Deliverables

### Part 0: `W1` Review Hardening (2 `[P0]` + `[P1]` Fixes Before `M5`/`M6`)

- **Fix 2 `[P0]` bugs**:
  1. **Re-entrant `UiTree::close_layers_in` OOB panic (`crates/fret-core/src/behaviors.rs:335-342`)**: Replace fixed-range `for index in (0..len).rev()` with `while let Some(index) = self.layers.open.iter().rposition(...)` so closing a `Persistent` layer that cancels a drag preview never indexes out of bounds.
  2. **Monotonic variable-size prefix tree (`crates/fret-widgets/src/virtual_list.rs:69-82, 259`)**: Replace subtractive `FenwickTree::resize` (`(sums[i] - old) + size`, which suffers IEEE-754 cancellation and breaks monotonicity after large→small resizes) with a compact iterative binary segment tree (`tree[p] = tree[2*p] + tree[2*p+1]`, `O(log N)` update/prefix/lookup, zero subtraction, zero cumulative drift) and clamp `scroll` with `.clamp(0.0, limit)`.
- **Fix `[P1]` multi-window, editor, IME & atlas issues**:
  1. **Cross-window `take_drag_session()` (`fret-core/src/input.rs:603, 665-675, 1240-1245`)**: Transition non-touch detached drags to `ButtonState::AwaitRelease` (and drop touch entries) instead of `ButtonState::Suppressed` so returning to the origin OS window never wedges `PointerMove`/`Wheel`.
  2. **Interactive `Viewport` inside draggable pane (`fret-core/src/input.rs:974-976, 1186-1201`)**: Stop `draggable()`/`begin_drag` at interactive `Viewport` nodes unless the viewport itself is a drag source.
  3. **Drop-target safety (`fret-core/src/input.rs:95-100, 988-1009`, `fret-widgets/src/primitives.rs`)**: Reject own-descendant drops (`source.is_some_and(|s| self.is_within(id, s))`), support multi-kind `accepts` and host `drop_allowed` veto so `TreeView` never lights up `DRAG_OVER` or emits cyclic `DragDrop` on descendants; set `direction: LayoutDirection::Ltr` on drag preview (`input.rs:635-664`) so RTL trees don't offset previews off-screen.
  4. **Empty-text caret & IME candidate rect (`fret-core/src/text.rs:638-644, 897-910`)**: Extract the cached `font_size` instead of `text.style.resolved(0.0).font_size` (which is always `0.0`), giving accurate font-height carets and non-zero IME `bounds_for_range(id, 0..0)` on empty inputs. Also scale `InlineBox::vertical_align` by `scale` and avoid erasing earlier `TextSpan::underline` when an overlapping span only changes color.
  5. **`Dropdown`, `NodePool`, `VirtualAxis` & `BuiltInspector` polish (`fret-widgets`)**: Reset `menu.layer` to `Display::None` when a `Dropdown` closes (eliminating phantom scroll overflow in Inspector `ScrollView`) and subtract parent `border_width` in `Menu::open` + bind `menu.layer` theme tokens; add `epsilon` tolerance (`1e-3`) to `ScrollAnchor::End` `follow_end` for `f32` `scroll_offset` stability + `O(log N)` `VirtualAxis::append` for 100k streaming log console; call `tree.suspend_input(node)` on recycled `NodePool` slots; guard stale `Widgets::number` on external `UiTree` mutations; surface re-enqueued `Cancel`/`Commit` actions and `pointer_lock = Some(false)` cleanly when collapsing an Inspector category.
  6. **Atlas zoomed glyph ceiling (`fret-wgpu/src/atlas.rs:17-19, 423`)**: Lower `MAX_GLYPH_Q4` from `256 * 16` (`258×258` with `+2` border = 1 glyph/page) to `126 * 16` (`128×128` = 16 tiles/page = 128 glyphs/frame) or `254 * 16` (`256×256` = 4 tiles/page); clamp `straight` in software-sRGB `target_color` (`resources.rs:399`) and use positive floor in `srgb_to_linear` (`resources.rs:409`); skip `raster.offset` subpixel bins when zoom is octave-binned/clamped (`renderer.rs:1127`).

### Part A: `M5` — Incremental `accesskit`, Multi-Window `winit` Host, Full `dockspace` & 3D Editor Slice

1. **Canonical Host-Neutral Semantics (`crates/fret-core/src/semantics.rs`)**:
   - Replace `observe.rs`'s stub `SnapshotRole`/`SnapshotFlags` with one canonical sparse `SemanticsNode` column (`SemanticsRole`, `label`, `value`, `description`, `test_id`, `SemanticsFlags` incl. `FOCUSABLE | DISABLED | READ_ONLY | CHECKED | MIXED | EXPANDED | SELECTED | MODAL | HIDDEN | SECRET | AGENT_HIDDEN | CONFIRM_REQUIRED | DEBUG_OVERLAY`, `SemanticsActions`, `numeric`, `labelled_by`, `source_span`) driven by `a11y_dirty` (zero duplication with `observe.rs`).
2. **Lazy Incremental `accesskit` Bridge (`crates/fret-host/src/a11y.rs`)**:
   - Activates lazily (`update_if_active`, 0 cost when no screen reader is attached); emits incremental `accesskit::TreeUpdate` patches for `a11y_dirty` nodes only.
   - Emits bit-63 synthetic 256-grapheme `Role::TextRun` children from `TextLayoutCache`/`TextEditState` and `TreeId` subtrees for tear-out windows.
   - Maps `ActionRequest`s back into `UiAction` (`ChangeSource::Programmatic`), rejecting conflicting text edits during active IME preedit.
3. **Multi-Window `winit` Host (`crates/fret-host/src/session.rs`)**:
   - Single `SharedGpuContext` (shared `DeviceErrorState` fan-out) + single shared `WgpuUiRenderer` (shared `GlyphAtlas` & `PassTargetKey` pipeline cache) across multiple OS windows.
   - Each window owns an independent `UiPassState`, DPI/zoom `SurfaceCoordinates`, focus, OS IME (`winit::event::Ime`), clipboard, cursor/pointer-lock (`LockOwner`), `LayerStack`, and `accesskit` adapter.
4. **Full `dockspace` Multi-Viewport Protocol (`crates/fret-host/src/dock.rs`)**:
   - Separate logical `SurfaceId` vs physical `HostWindowId`; two-step atomic `PresentationReceipt` (`Presented`/`Dropped`) and first-live child admission barrier; `SetPointerPassthrough` for dragged tear-out windows; fail-closed `PointerClearance`; deferred `ClosePlan` approval; `KeepLifecycle` tab suspension; cross-window `DragSession` transfer (`take_drag_session`/`resume_drag_session`); GPU-drained quiescent window retirement.
5. **Vertical 3D Engine-Editor Slice (`examples/editor.fret` + runnable example)**:
   - Combines 10k-row Scene Hierarchy (`TreeView` + `VirtualAxis`) + zero-copy 3D Scene Viewport (`ExternalTextureDesc` lease) + `UiReflect` Inspector with single-step Undo stack + 100k-row Log Console (`ScrollAnchor::End`) + tear-out floating OS window.

### Part B: `M6` — Optional `vello_gpu` Seam, Self-Hosted Visual Inspector, Sandboxed `PatchOp` & Golden Harness

6. **Optional `vello_gpu` Offscreen Vector Layer (`--features vello`, `crates/fret-wgpu/src/vello_layer.rs`)**:
   - Pre-pass offscreen renderer operating on `&mut wgpu::CommandEncoder` via `vello_gpu::Renderer::render` into cached `wgpu::TextureView`s composited through `DrawCmd::ExternalTexture` (`ColorTransfer::Srgb`, `AlphaMode::Premultiplied`), working identically in `ScreenOverlay`, `Offscreen`, and `WorldSpace3D`.
   - Default build without `--features vello` has **zero** `vello_gpu` dependency.
7. **Self-Hosted Live Visual UI Inspector (`crates/fret-widgets/src/inspector.rs`)**:
   - Built from embedded `.fret` assets (`AssetBytes::Static`) tagged `SemanticsFlags::DEBUG_OVERLAY` (auto-skipped by picker, outlines, and AccessKit).
   - Click any live `NodeId` to render a 4-layer `SdfQuad` box-model highlight (zero extra WGSL), inspect `UiSnapshot`, `SourceSpan` style cascade provenance, live `CoreFrameStats` + `FrameStats::batch_breaks` HUD strip, and capped `DataStore` entries (≤ 50/collection), toggle forced pseudo-states, edit properties live through `PatchOp`, and export `.fret` KDL diffs.
8. **Sandboxed Streaming `PatchOp` & Shadow `BlueprintDraft` Rollback (`crates/fret-data`)**:
   - Complete `SandboxLimits` (`max_nodes`, `max_depth`, `max_for_items`, `max_bindings`, `max_computed`, `max_expr_ops`, `max_string_bytes`, `max_patch_ops_per_batch`) + `SandboxPolicy` (default-denying `Viewport`, `Custom`, and Host writes; `MountId` namespace isolation & qualified action names; action allowlists; `PathPrivacy::Secret` redaction).
   - Apply streaming `PatchOp` batches (`UpsertNode`, `UpdateProps`, `RemoveNode`, `UpsertStyle`, `SetLocalState`, `SetComputed`) to a lightweight shadow `BlueprintDraft`, validate completely, and atomically roll back with structured `Vec<ValidationIssue>` on error (zero live `UiTree` cloning/mutation) or commit through `patch_blueprint`.
9. **Headless Semantic Assertions & L4 Offscreen `wgpu` Golden Harness (test support)**:
   - Deterministic `pump`/`pump_until_settled`, composable semantic `Finder`, `check_a11y_invariants`, stale-paint & idle-zero-work checks, and offscreen `wgpu` golden PNG tolerance comparator (`FRET_UPDATE_GOLDENS=1` + 4-image failure diff output).

---

## References
`repo-ref/dockspace/`, `repo-ref/accesskit/`, `repo-ref/nara/`, `repo-ref/vello/vello_gpu/`, `repo-ref/RmlUi/Source/Debugger/`, `repo-ref/json-render/`, `repo-ref/flutter/packages/flutter_test/`.

## Acceptance Gate
1. Dedicated regression tests for Part 0 fixes (re-entrant `close_layers_in` drag preview, wide-range segment-tree `resize` monotonicity + `append` + `f32` `ScrollAnchor::End`, cross-window `take_drag_session` return hover, interactive `Viewport` inside draggable pane, `TreeView` descendant drop veto, empty-text caret & IME `bounds_for_range`, closed `Dropdown` `Display::None`, `MAX_GLYPH_Q4` packing >= 4 glyphs/page).
2. Incremental `accesskit::TreeUpdate` & synthetic `TextRun` unit tests + multi-window `dockspace` tear-out smoke verification + smooth 120fps editor slice.
3. Headless `vello_gpu` vector composite test (2D + 3D), default-feature zero-`vello` dependency verification, self-hosted Visual Inspector round-trip test, streaming `PatchOp` sandbox/rollback fuzz tests, and L4 golden pixel test.
4. All 4 required checks (`fmt`, `test`, `clippy -D warnings`, `check_boundaries.py`) + `wasm32-unknown-unknown` (5 non-host crates) pass cleanly within all 6 crate LOC caps (`fret-core <= 6,000` by unifying `semantics.rs` with `observe.rs`).
5. Mark `W2` `[DONE]` in `docs/development-plan.md` when finished.
