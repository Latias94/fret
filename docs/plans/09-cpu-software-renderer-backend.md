# Plan 09: Optional Pure-CPU Software Renderer Backend (`fret-cpu`) & Bounded Damage Tracking

- **Priority**: P2 (Parallelizable independently against `fret-render`; runs cleanly alongside Plan 07)
- **Status**: Ready
- **Owning ADRs**: [ADR-0001](../adr/0001-hostless-topology-and-budgets.md), [ADR-0004](../adr/0004-drawlist-and-lean-wgpu-pipeline.md), [ADR-0013](../adr/0013-modular-layering-skin-agnostic-contracts-and-portable-core.md)
- **Crates**: `crates/fret-cpu` (new hostless pure-CPU backend), `crates/fret-render` (`DamageRegion`), `crates/fret-core` (damage accumulation), `crates/fret-host` (optional `backend-cpu` presentation via `softbuffer` / Canvas2D), `tools/check_boundaries.py`

---

## Goal
Provide an optional, pure-Rust, `#![forbid(unsafe_code)]` software rendering backend (`crates/fret-cpu`) consuming the exact same backend-neutral `fret_render::DrawList` ABI as `fret-wgpu` — enabling ultra-lightweight desktop utilities (~25–30 MB resident RAM, < 100 ms cold start, zero GPU driver dependency), universal WASM Canvas2D fallback when WebGPU is unavailable, and deterministic headless CI PNG rendering without a GPU adapter.

---

## 1. Bounded Non-Allocating `DamageRegion` (`crates/fret-render`, `crates/fret-core`)
1. **`DamageRegion` (`crates/fret-render/src/damage.rs`)**:
   - Compact, zero-allocation physical/logical rect union capped at `MAX_RECTS = 3` disjoint rectangles (merging overlapping rects and joining minimum-area-growth pairs on overflow, plus `FULL` / `EMPTY` sentinels).
   - Multi-buffer `DamageHistory<const N: usize>` ring for rotating swapchain/software buffers so incremental redraws catch up across double/triple buffering cleanly.
2. **Core Dirty-Region Accumulation (`crates/fret-core`)**:
   - Emit `DamageRegion` alongside `DrawList` extraction (tracking previous & current visual bounds of mutated, scrolled, animated, or removed nodes) so:
     - `fret-cpu` rasterizes ONLY damaged tiles/rectangles (targeting `0` pixels touched on idle frames and sub-millisecond typing/scrolling on 800×600 surfaces), AND
     - `fret-wgpu` / `fret-host` can skip redundant GPU submits & swapchain presents when `DamageRegion::is_empty()`.

## 2. Hostless Pure-CPU Backend (`crates/fret-cpu`)
- **Layering & Safety**:
  - Depends ONLY on `fret-render` (+ `swash` for glyph/icon rasterization and lightweight pure-Rust helpers already in workspace).
  - Strictly `#![forbid(unsafe_code)]`, zero `wgpu`, zero `winit`, zero `accesskit`, zero `Instant::now()`, zero `std::fs`, 100% `wasm32-unknown-unknown` ready.
  - Register `"fret-cpu"` in `tools/check_boundaries.py` (`ALLOWED_INTERNAL_DEPS["fret-cpu"] = {"fret-render"}`, `FORBIDDEN_EXTERNAL_DEPS` includes `wgpu`, `winit`, `accesskit`, `taffy`, `parley`, `kdl`, proc-macros).
- **Caller-Owned Buffer API**:
  - `CpuUiRenderer` renders `DrawList` into caller-provided RGBA8 / BGRA8 pixel slices (`CpuTarget { pixels, width, height, stride, format, scale_factor }`), clipped strictly to `DamageRegion` with optional multi-band horizontal strip parallelism (behind optional `std` threads / `rayon`-free work splitting on native, single-threaded on `wasm32`).
  - Shared `CpuGlyphCache` (`swash` R8 alpha masks + RGBA color emoji + vector icons) keyed by `FontScope` + glyph metrics with bounded LRU memory cap.
- **Faithful 2D Primitive Coverage (Linear-Safe Compositing)**:
  - `SdfQuad`: analytical rounded corners (`radii`), border-box & padding-box fills, borders/outlines, multi-stop linear/radial/conic gradients, ordered outer and inset `BoxShadow`s — composited with linear-light alpha blending matching `fret-wgpu` within tight sRGB tolerance!
  - `GlyphRun` & `Icon`: monochrome `swash` masks (including `text-shadow` / `text-stroke` passes) and color emoji compositing.
  - `Sprite` & `NineSlice`: CPU texture registry with `TextureFit::{Fill, Contain, Cover}`, `AxisStretchMode::{Stretch, Tile, TileFit}`, `omit_center`, and `SpriteRadialFill`.
  - `ClipRect` & `ClipPolygon` (`<= 8` half-planes with AA edge coverage), 2D affine transforms, isolated `Opacity` / `BlendMode` (`SrcOver`, `Multiply`, `Screen`, `Additive`, `Darken`, `Lighten`, `Subtract`, `DstIn`) offscreen scratch tiles, and 4×5 `ColorMatrix` filters.
- **Explicit Graceful Capability Contract (No Silent Corruption)**:
  - `BackdropBlur`: deterministic fast separable box/tent blur over the clipped backdrop region (or caller-configurable `BackdropPolicy::TintedFallback` for ultra-low-CPU modes).
  - `2.5D` perspective / `WorldSpace3D` homography: supported for screen-projected planar quads via per-pixel inverse homography OR explicitly documented capability reporting (`CpuCapabilities` / `CpuFrameStats` counting unsupported `RenderSlot` / GPU-only WGSL `MaterialId` commands, with an optional caller `CpuMaterialHook` callback).

## 3. Optional `fret-host` CPU Presentation (`backend-cpu` Feature)
- Gate `fret-cpu` + `softbuffer` (desktop) and Web Canvas2D (`putImageData` on `wasm32`) behind optional `feature = "backend-cpu"` on `crates/fret-host` (keeping `backend-wgpu` as default so GPU games & 3D editors pay zero overhead).
- Support explicit backend selection (`HostBackend::{Auto, Wgpu, Cpu}`): `Auto` prefers `wgpu` and falls back cleanly to `fret-cpu` when no hardware GPU adapter is available (VMs, RDP, headless Linux CI, non-WebGPU browsers).

## Mandatory Acceptance Criteria
- **Zero `unsafe` & hostless purity**: `#![forbid(unsafe_code)]`, `python3 tools/check_boundaries.py` reports `fret-cpu [OK]` and `WGSL shaders 5 / 5 files`, zero `wgpu`/`winit`/`accesskit` in `crates/fret-cpu/`.
- **Visual parity & determinism tests**:
  - `crates/fret-cpu/tests/` verifies pixel output for rounded quads, borders, gradients, shadows, `ClipPolygon`, `NineSlice`, `SpriteRadialFill`, `GlyphRun`, `ColorMatrix`, `BlendMode::DstIn`, and `BackdropBlur` — plus a cross-backend parity test comparing `fret-cpu` vs `fret-wgpu` Metal output on representative 2D UI scenes!
  - Damage-region test proves `DamageRegion::EMPTY` touches 0 pixels and incremental single-node updates touch only the dirty rect (`<= 1%` of surface pixels on an 800×600 panel) and match full-frame redraw bit-for-bit!
- **Performance & WASM**:
  - Deterministic headless test verifies warmed 800×600 incremental dirty-rect frame stays sub-millisecond (`< 1.0 ms` in release) with zero steady-frame allocations on reused scratch buffers.
  - `cargo check -p fret-cpu --target wasm32-unknown-unknown` + all 4 mandatory workspace checks green.
