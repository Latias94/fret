# Plan `M6`: Optional `vello_gpu` Offscreen Vector Seam, Self-Hosted Visual Inspector & Sandboxed Streaming `PatchOp`

- **Status**: `[PENDING]`
- **Owning ADRs**: [ADR-0003](../adr/0003-fret-kdl-grammar-and-hot-reload.md), [ADR-0004](../adr/0004-drawlist-and-lean-wgpu-pipeline.md), [ADR-0008](../adr/0008-theming-i18n-assets-and-sandbox.md), [ADR-0009](../adr/0009-extension-boundaries-testing-macros-and-ecosystem.md)
- **Target Files**:
  - `crates/fret-wgpu/Cargo.toml`, `crates/fret-wgpu/src/vello_layer.rs`
  - `crates/fret-data/src/patch.rs`
  - `crates/fret-widgets/src/inspector.rs`

---

## Deliverables

### 1. Optional `vello_gpu` Offscreen Vector Escape Hatch (`--features vello`)
- Pre-pass offscreen layer renderer operating on `&mut wgpu::CommandEncoder` that rasterizes dirty vector layers (SVG, splines, diagrams, isolated opacity groups) via `vello_gpu::Renderer::render` into cached `wgpu::TextureView`s composited through standard `DrawCmd::ExternalTexture` (`ColorTransfer::Srgb`, `AlphaMode::Premultiplied`), working identically across `ScreenOverlay`, `Offscreen`, and `WorldSpace3D`.
- Default build without `--features vello` has **zero** `vello_gpu` dependency.

### 2. Self-Hosted Live Visual UI Inspector Overlay (`fret-widgets::inspector`)
- Built from embedded `.fret` assets (`EmbeddedAssets`) tagged `SemanticsFlags::DEBUG_OVERLAY` (auto-skipped by picker, outlines, and AccessKit).
- Click any live `NodeId` to draw a 4-layer `SdfQuad` box-model highlight (zero extra WGSL), inspect `UiSnapshot`, `SourceSpan` style cascade provenance, live `CoreFrameStats` + `FrameStats::batch_breaks` HUD strip, and capped `DataStore` entries (≤ 50 per collection), toggle forced pseudo-states, edit properties live through `PatchOp`, and export `.fret` KDL diffs.

### 3. Sandboxed Streaming `PatchOp` & Headless Test/Golden Harness (`fret-data::patch`, test helpers)
- Complete `SandboxLimits` (`max_nodes`, `max_depth`, `max_for_items`, `max_bindings`, `max_computed`, `max_expr_ops`, `max_string_bytes`, `max_patch_ops_per_batch`) + `SandboxPolicy` (default-denying `Viewport`, `Custom`, and Host writes; `MountId` namespace isolation; action allowlists; `PathPrivacy::Secret` redaction).
- Shadow `BlueprintDraft` atomic validate→commit→rollback returning structured `Vec<ValidationIssue>` (usable for LLM self-repair and mod diagnostics) with zero live `UiTree` cloning or mutation on error.
- Headless semantic query/invariant helpers (`find_by_role`/`label`/`key`/`test_id`, `check_a11y_invariants`, stale-paint & idle-zero-work checks) and offscreen `wgpu` golden PNG diff test harness (`FRET_UPDATE_GOLDENS=1` + tolerance comparator).

---

## Acceptance Gate
1. Headless `vello_gpu` vector composite test (2D + 3D), default-feature zero-`vello` dependency verification, live Visual Inspector round-trip test, and streaming `PatchOp` sandbox/rollback fuzz tests.
2. All 4 required checks + `wasm32-unknown-unknown` pass cleanly.
