# Plan `M5`: Multi-Window `winit` Host, Incremental `accesskit`, Full `dockspace` Protocol & Vertical Editor Slice

- **Status**: `[PENDING]`
- **Owning ADRs**: [ADR-0001](../adr/0001-hostless-topology-and-budgets.md), [ADR-0005](../adr/0005-incremental-layout-text-ime-and-a11y.md), [ADR-0006](../adr/0006-headless-behaviors-widgets-and-reflection.md), [ADR-0007](../adr/0007-unified-input-focus-keymaps-and-dnd.md)
- **Target Files**:
  - `crates/fret-core/src/semantics.rs`
  - `crates/fret-host/src/{session.rs,dock.rs,a11y.rs}`
  - `examples/editor.fret`

---

## Deliverables

### 1. Host-Neutral Semantics & Incremental `accesskit` (`fret-core::semantics`, `fret-host::a11y`)
- Sparse `SemanticsNode` column (`SemanticsRole`, `label`, `value`, `description`, `test_id`, `SemanticsFlags` incl. `FOCUSABLE | DISABLED | READ_ONLY | CHECKED | MIXED | EXPANDED | SELECTED | MODAL | HIDDEN | SECRET | AGENT_HIDDEN | CONFIRM_REQUIRED | DEBUG_OVERLAY`, `SemanticsActions`, `numeric`, `labelled_by`, `source_span`) driven by `a11y_dirty`.
- `fret-host::a11y` activates lazily (`update_if_active`, 0 cost when no screen reader is attached), emits incremental `accesskit::TreeUpdate` patches for dirty nodes only (with bit-63 synthetic 256-grapheme `Role::TextRun` children and `TreeId` subtrees for tear-out windows), and maps `ActionRequest`s back into `UiAction` (`ChangeSource::Programmatic`, rejecting conflicting edits during active IME preedit).

### 2. Multi-Window `winit` Host (`fret-host::session`)
- Single shared `SharedGpuContext` (`DeviceErrorState` error/loss fan-out) + single shared `WgpuUiRenderer` (shared `GlyphAtlas` & `PassTargetKey` pipeline cache) across multiple OS windows, each owning a `UiPassState`, independent DPI/zoom, focus, OS IME (`winit::event::Ime`), clipboard, cursor/pointer-lock (`LockOwner`), `LayerStack`, and `accesskit` adapter.

### 3. Full `dockspace` Multi-Viewport Integration (`fret-host::dock`)
- Align `DockHostPort` with `dockspace`'s full protocol:
  - Separate logical `SurfaceId` vs physical `HostWindowId`;
  - Two-step atomic `PresentationReceipt` (`Presented`/`Dropped`) and first-live child admission barrier;
  - `SetPointerPassthrough` for dragged floating tear-out windows and fail-closed `PointerClearance`;
  - Deferred `ClosePlan` approval for dirty documents, `KeepLifecycle` tab suspension (pausing hidden viewport ticks while retaining `UiTree`/scroll/selection state), cross-window `DragSession` handoff, and GPU-drained quiescent window retirement.

### 4. Vertical Engine-Editor Slice Demo (`examples/editor.fret`)
- Live runnable editor combining 10k-row Scene Hierarchy + zero-copy 3D Scene Viewport (`ExternalTextureDesc` lease) + Reflection Inspector with single-step Undo stack + 100k-row Log Console + tear-out floating OS window.

---

## References
`repo-ref/dockspace/`, `repo-ref/nara/docs/architecture/adr/ADR-003-shared-gpu-rendering-and-color.md`, `repo-ref/accesskit/`.

## Acceptance Gate
1. Incremental `accesskit::TreeUpdate` & synthetic `TextRun` unit tests + multi-window tear-out smoke verification + smooth 120fps interaction on the editor slice.
2. All 4 required checks + `wasm32-unknown-unknown` (5 non-host crates) pass cleanly.
