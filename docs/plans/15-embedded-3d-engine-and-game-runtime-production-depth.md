# Plan 15: Embedded 3D Engine & Game Runtime Production Depth

- **Priority**: P1. Builds on Plan 14 (`fret-canvas`, HUD wireframe recipes, and vertical suites).
- **Status**: Planned ([execution index](README.md#plan-index-by-priority))
- **Owning ADRs**: [ADR-0001](../adr/0001-hostless-topology-and-budgets.md), [ADR-0004](../adr/0004-drawlist-and-lean-wgpu-pipeline.md), [ADR-0005](../adr/0005-incremental-layout-text-ime-and-a11y.md), [ADR-0007](../adr/0007-unified-input-focus-keymaps-and-dnd.md), [ADR-0008](../adr/0008-theming-i18n-assets-and-sandbox.md), [ADR-0009](../adr/0009-extension-boundaries-testing-macros-and-ecosystem.md)
- **Crates & Paths**: `crates/fret-render`, `crates/fret-core`, `crates/fret-data`, `crates/fret-wgpu`, `crates/fret-cpu`, `crates/fret-host/examples/`, `docs/engine-integration.md`, `tools/check_boundaries.py`

---

## Goal

Harden Fret's **hostless 3D engine embedding** and **game HUD runtime** from working showcase quality to strict production budgets: zero-upload static UI on 3D redraws, multi-surface shared-device embedding, offscreen VRAM/TBDR observability, crisp `WorldSpace3D` text, declarative inline sprites, modular caller shaders (`.wesl`), and verifiable resource/LiveOps pipelines.

---

## 1. Execution Tracks

### Track `15a` — Zero-Upload 3D Embedding Gate, Multi-Surface Fixture & VRAM/TBDR Telemetry
- **Zero-upload static UI regression gate**: Warm `editor --headless`, redraw only the 3D scene texture, and assert changed scene pixels with strictly `0` UI re-extraction, `0` `instance_upload_bytes`, and `0` `atlas_upload_bytes`; then exercise resize and external `TextureView` replacement to prove fresh scene output.
- **Multi-surface / multi-viewport shared-device fixture**: Exercise the [tree and surface contract](../contracts.md#tree-and-surface-ownership) with one shared host `DataStore` and one shared `wgpu::Device`/`Queue` driving: (a) the same HUD at two interactive resolutions, (b) a 3D Studio viewport, and (c) an independent App surface — verifying isolated focus/input/clip state and rejected-save modal persistence until host `extern` writeback.
- **Offscreen VRAM & tile bandwidth observability**: Extend `FrameStats` (without creating a telemetry crate or adding shaders) with `backdrop_copy_bytes`, `peak_offscreen_attachment_bytes`, and `filter_pass_count`; benchmark inline draws, external textures, and backdrop blur on Apple Silicon and mobile TBDR profiles to document concrete budgets and fallback thresholds.

### Track `15b` — Game HUD Runtime Polish (MSDF Evaluation, Inline Sprites, Click-Through & Resource Producers)
- **`WorldSpace3D` MSDF text evaluation**: Benchmark bitmap glyph atlases vs an optional multi-channel SDF (MSDF) glyph path at oblique angles, far distances, and continuous camera dolly; record peak atlas bytes and legibility diffs before deciding whether to promote an allowlisted MSDF entry into `BUILTIN_WGSL_MANIFEST` (ADR-0004).
- **Declarative inline sprites in `.fret`**: Expose clean `.fret` authoring over Parley inline boxes (e.g., gamepad/keyboard button glyph icons embedded directly inside wrapped mixed CJK/Latin dialogue text with baseline alignment and zero custom shaping forks).
- **Alpha-threshold click-through helper**: Ship a reusable `AlphaHitMask` / `HitFilter` host helper & test fixture proving irregular/non-rectangular HUD artwork passes transparent edge clicks/rays cleanly through to the underlying 3D scene.
- **Resource producers & incremental LiveOps bundles**: Provide production reference producers for `asset://` compressed textures, `rt://`/`scene://` render targets, `ninepatch://`, and optional async decode placeholders, plus verifiable incremental hashed-manifest patching for `.fret`, Fluent messages, and sprite atlases.

### Track `15c` — Caller `.wesl` Modular Custom Materials
- Support modular `.wesl` shader composition (`import`, `@if`) strictly on the **caller-registered `MaterialId` seam** (keeping `crates/fret-wgpu` built-in shaders strictly static and allowlisted in `BUILTIN_WGSL_MANIFEST`).
- Verify smooth animation interpolation of custom `material-param.*` uniforms across glow, frosted glass, scanlines, and animated HUD trails with zero built-in permutation explosion.

---

## 2. Mandatory Acceptance Criteria

- Warmed 3D-only scene refresh asserts `0` UI re-extraction, `0` `instance_upload_bytes`, and `0` `atlas_upload_bytes` on real GPU hardware.
- Multi-surface shared-device fixture passes with simultaneous HUD (2 sizes) + Studio viewport + App surface sharing one `DataStore` and `wgpu::Device`.
- `FrameStats` VRAM/pass counters are deterministic and verified in GPU tests; MSDF vs bitmap evaluation receipt is documented with measured atlas bytes and visual comparison screenshots.
- Declarative inline sprites pass mixed CJK/Latin line-wrap + baseline + CPU/GPU parity tests; `AlphaHitMask` click-through passes transparent-edge ray pass-through tests.
- All [shared plan checks](README.md#shared-non-negotiable-invariants-every-plan) pass 100%.
