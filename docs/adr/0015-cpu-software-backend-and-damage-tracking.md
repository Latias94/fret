# ADR-0015: Optional Pure-CPU Software Backend (`fret-cpu`), Damage Tracking & Dual-Backend Contract

- **Status**: Accepted
- **Date**: 2026-12-03
- **Builds On**: [ADR-0001](./0001-hostless-topology-and-budgets.md), [ADR-0004](./0004-drawlist-and-lean-wgpu-pipeline.md), [ADR-0013](./0013-modular-layering-skin-agnostic-contracts-and-portable-core.md)
- **References**: `crates/fret-render/src/damage.rs`, `crates/fret-cpu/`, `crates/fret-host/src/cpu/`, `docs/plans/09-cpu-software-renderer-backend.md`

## Context

Fret's core (`fret-core`, `fret-data`, `fret-render`) is hostless and already emits a compact, backend-neutral `DrawList`. Requiring a live `wgpu` GPU adapter for every surface excludes headless CI runners, minimal Linux containers without GPU drivers, Web browsers without WebGPU, and lightweight native companion utilities (installers, crash reporters, settings dialogs) that benefit from zero GPU initialization overhead and deterministic CPU rasterization.

## Decision

### 1. Shared `DrawList` ABI & Strict Crate Boundary (`fret-cpu`)
- `fret-cpu` consumes the exact same `fret-render::DrawList` as `fret-wgpu` and renders into a caller-owned RGBA8/BGRA8 pixel buffer (`CpuTarget<'_>`).
- `fret-cpu` depends **only** on `fret-render` (plus lightweight pure-Rust helpers `rustc-hash`, `smallvec`, and `swash`), enforces `#![forbid(unsafe_code)]`, has zero `wgpu`/`winit`/`taffy`/`parley`/`std::fs`/`Instant::now()` dependencies, and compiles cleanly to `wasm32-unknown-unknown`.
- All 2D UI primitives render with sRGB parity against `fret-wgpu`: SDF rounded rectangles, per-side borders, linear/radial/conic gradients, outer/inner shadows, `clip_rect` and `DstIn` alpha masks, cached swash text glyphs, vector `Icon` paths, images/9-slice sprites, and translucent layer compositing.

### 2. Explicit Capability Split Between `fret-wgpu` and `fret-cpu`
- **2D UI parity**: Both backends support standard 2D screens, themes, typography, shadows, masks, and `fret-canvas` vector paths from identical `.fret` assets.
- **GPU-only seams**: 3D `RenderSlot` pass interleaving, `WorldSpace3D` depth-tested surfaces, and caller-registered custom WGSL `CustomMaterial` pipelines remain strictly `fret-wgpu` capabilities (returning explicit unsupported diagnostics or clean fallback on `fret-cpu` rather than emulating a software 3D/WGSL VM).

### 3. Bounded `DamageRegion` & Zero-Allocation Incremental Redraw
- `fret-render` defines a stack-allocated `DamageRegion` of at most three disjoint rectangles. Extraction and the CPU renderer use logical pixels. Presenters round outward when converting damage to physical buffer coordinates. The region merges overlaps and handles a fourth disjoint rectangle by merging the pair with the least area growth. `DamageRegion::FULL` represents target-wide invalidation, such as an unknown buffer age in `DamageHistory`.
- `fret-core::paint` computes previous vs. current visual bounds (including outer shadow bleed and 2.5D extents) during extraction so steady incremental edits redraw only the union of old and new dirty rects.
- Warmed incremental CPU redraws allocate zero heap memory on the hot path (verified by `warmed_incremental_frame_allocates_nothing`).

### 4. Host Backend Selection (`HostBackend::Auto`) & Dual-Tier Golden Strategy
- Behind optional `fret-host --features backend-cpu`, hosts can select `Gpu`, `Cpu`, or `Auto` (presenting via `softbuffer` on native desktop and falling back from WebGPU to HTML Canvas2D on `wasm32` when WebGPU initialization fails).
- **Dual-tier visual regression.** CPU goldens cover layout, typography, and themes with fixed rendering inputs. GPU goldens cover shaders, backdrop blur, 3D interleaving, and batching on a documented backend and adapter. [Plan 12 verification](../plans/12-state-machine-hardening-fuzzing-and-escape-hatch-cookbook.md)

## Consequences

- One retained runtime and `.fret` authoring pipeline serves GPU HUDs and studio tools as well as software-rendered companions, browser Canvas2D fallbacks, and headless verification.
- Neither backend forces dependencies or compromises onto the other.
