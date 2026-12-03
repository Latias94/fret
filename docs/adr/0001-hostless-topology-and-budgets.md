# ADR-0001: Hostless Layering, Structural Invariants & Portable Core

- **Status**: Accepted
- **Date**: 2026-11-28

## Context

Fret is a pure-Rust, **hostless (`wgpu`-embeddable), data-driven retained UI framework** (Unity UI Toolkit / NoesisGUI / RmlUi paradigm). One core runtime must serve:
- **In-engine / in-game UI**: HUDs, menus, 9-slice sprite atlases, custom WGSL UI materials, 3D world-space diegetic UI, gamepad spatial navigation, and WebAssembly / WebGPU.
- **Zero-copy `wgpu` editors & desktop tools**: reflection-driven inspectors, virtualized trees and consoles, zero-copy 3D/2D `wgpu::TextureView` viewports, and multi-viewport docking.

## Decision

1. **Unidirectional hostless layering**:
   - Every workspace crate declares its responsibility and allowed internal dependency edges in `tools/check_boundaries.py`.
   - Hostless crates (render ABI, retained UI core, data/templates, headless behaviors/controllers, and specialized hostless subsystems) never depend on `wgpu`, `winit`, `accesskit`, OS windowing SDKs, or any game engine.
   - The `wgpu` renderer (`fret-wgpu`) depends only on `fret-render`, `wgpu`, small atlas/buffer helpers, and optional vector-layer features; it never creates windows or owns an event loop. Built-in WGSL shaders in `crates/fret-wgpu` are governed by an explicit allowlisted manifest, lazy per-primitive pipeline compilation, and zero permutation explosion ([ADR-0004](./0004-drawlist-and-lean-wgpu-pipeline.md)).
   - Accessibility projection (`fret-a11y`) depends only on `fret-core`, `fret-render`, and `accesskit`, keeping native OS adapters strictly in the host application or optional desktop shell (`fret-host`).
2. **Engine-independent workspace.** Engines integrate through `UiReflect`, `DataStore`, `UiAction`, `DrawList`, and caller-owned `wgpu::RenderPass`es. The workspace remains independent of engine SDKs.
3. **Memory safety & authoring model**:
   - Workspace-wide `unsafe_code = "forbid"` is enforced in root `Cargo.toml`.
   - Core authoring stays declarative (`.fret` KDL v2 + typed Rust handles) with zero UI/RSX proc-macros or direct `syn`/`quote`/`proc-macro2` dependencies in runtime workspace crates (standard library/derive macros remain permitted in opt-in external crates).
4. **Deterministic clocks & cross-target portability**:
   - Hostless runtime and GPU renderer crates avoid ambient OS clocks (`Instant::now()`, `SystemTime::now()`), ambient filesystem I/O, and OS windowing calls.
   - The caller owns the clock. It ticks motion once per `UiTree` per frame with a finite, non-negative step `dt`. Multiple presenting roots on one tree share that tick. Independent trees have independent clocks. Shortcut deadlines use caller-supplied monotonic epochs. Identical input and time sequences produce identical logical state and actions. [Tree and surface ownership](../contracts.md#tree-and-surface-ownership)
   - Native integrations such as OS system-font discovery are explicit opt-in contracts; hostless and GPU crates compile cleanly for native desktop, embedded 3D engines, and WebAssembly (`wasm32-unknown-unknown` + WebGPU).
5. **Single coherent model.** One authoring model feeds the retained scene graph and one shared `DrawList` ABI serves `fret-wgpu` and `fret-cpu`. Diagnostics use `FrameStats` and `UiSnapshot`. Live UI edits reload assets without recompiling Rust.
6. **Automated enforcement**: `tools/check_boundaries.py` mechanically verifies registered crate boundaries, forbidden external/UI-proc-macro dependencies, hostless isolation, and the explicit built-in WGSL manifest.

## Consequences

- Embedded consumers (games, 3D engines, WASM targets) compile only the layers they need without pulling in native windowing, reflection inspectors, or devtools.
- Hosts take responsibility for injecting clocks, external assets, platform adapters, and GPU passes cleanly across the hostless boundary.
