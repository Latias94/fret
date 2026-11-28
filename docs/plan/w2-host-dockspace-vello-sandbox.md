# Plan `W2` (`M5 + M6`): Multi-Window `winit` Host, Incremental `accesskit`, Full `dockspace` Protocol, `vello_gpu` Vector Seam, Self-Hosted Visual Inspector & Sandboxed `PatchOp`

- **Status**: `[PENDING]` (starts after `W1`)
- **Owning ADRs**: [ADR-0001](../adr/0001-hostless-topology-and-budgets.md), [ADR-0003](../adr/0003-fret-kdl-grammar-and-hot-reload.md), [ADR-0004](../adr/0004-drawlist-and-lean-wgpu-pipeline.md), [ADR-0005](../adr/0005-incremental-layout-text-ime-and-a11y.md), [ADR-0006](../adr/0006-headless-behaviors-widgets-and-reflection.md), [ADR-0007](../adr/0007-unified-input-focus-keymaps-and-dnd.md), [ADR-0008](../adr/0008-theming-i18n-assets-and-sandbox.md), [ADR-0009](../adr/0009-extension-boundaries-testing-macros-and-ecosystem.md)
- **Target Files**:
  - `crates/fret-core/src/{semantics.rs,observe.rs,tree.rs}`
  - `crates/fret-host/src/{session.rs,dock.rs,a11y.rs}`
  - `crates/fret-wgpu/Cargo.toml`, `crates/fret-wgpu/src/vello_layer.rs`
  - `crates/fret-data/src/patch.rs` (or `crates/fret-data/src/sandbox.rs`)
  - `crates/fret-widgets/src/inspector.rs`
  - `examples/editor.fret`

---

## Deliverables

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
1. Incremental `accesskit::TreeUpdate` & synthetic `TextRun` unit tests + multi-window `dockspace` tear-out smoke verification + smooth 120fps editor slice.
2. Headless `vello_gpu` vector composite test (2D + 3D), default-feature zero-`vello` dependency verification, self-hosted Visual Inspector round-trip test, streaming `PatchOp` sandbox/rollback fuzz tests, and L4 golden pixel test.
3. All 4 required checks (`fmt`, `test`, `clippy -D warnings`, `check_boundaries.py`) + `wasm32-unknown-unknown` (5 non-host crates) pass cleanly within all 6 crate LOC caps.
4. Mark `W2` (`M5 + M6`) `[DONE]` in `docs/development-plan.md` when finished.
