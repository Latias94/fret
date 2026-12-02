# ADR-0001: Hostless Seven-Crate Topology & Boundary Checks

- **Status**: Partially Superseded by [ADR-0013](./0013-modular-layering-skin-agnostic-contracts-and-portable-core.md) (Clauses 1 & 4 superseded; hostless core, zero engine coupling, `unsafe_code = "forbid"`, single model, and `<= 5` WGSL cap remain active)
- **Date**: 2026-11-28

## Context

Fret is a pure-Rust, **hostless (`wgpu`-embeddable), data-driven retained UI framework** (Unity UI
Toolkit / NoesisGUI / RmlUi paradigm). One core runtime must seamlessly power both:
- **In-engine / in-game UI**: HUDs, menus, 9-slice sprite atlases, custom WGSL UI materials, 3D
  world-space diegetic UI, gamepad spatial navigation, and WASM/WebGPU.
- **Zero-copy `wgpu` editors & tools**: reflection-driven inspectors, virtualized trees/consoles,
  zero-copy 3D/2D `wgpu::TextureView` viewports, and optional multi-viewport docking (`dockspace`).

To keep compile times fast and prevent framework bloat, crate boundaries and code budgets must be
enforced mechanically from day one.

## Decision

1. **Fixed seven-crate core workspace** (with advisory LOC targets).
   - `fret-render` (~2,000 LOC) defines backend-neutral `DrawList`, `UiSurface`, and resource IDs.
   - `fret-core` (~6,000 LOC) owns SoA `UiTree`, dirty flags, incremental `taffy` layout, `parley` text and IME, input, 3D hit testing, headless behaviors, and host-neutral semantics. Its internal dependency is `fret-render`.
   - `fret-data` (~5,000 LOC) owns the KDL v2 parser, `DataStore`, `CompiledExpr`, `UiSchema` and `UiReflect`, and in-place patching. It depends on `fret-core` and `fret-render`.
   - `fret-wgpu` (~6,000 LOC) prepares and renders the draw list into a caller-owned `wgpu` pass. It depends on `fret-render`, `wgpu`, and atlas and buffer helpers. The hard cap is five built-in WGSL files.
   - `fret-widgets` (~5,000 LOC) provides up to 12 orthogonal primitives, pooled virtual lists, and the reflection Inspector. It depends on `fret-core`, `fret-data`, and `fret-render`.
   - `fret-a11y` (~2,000 LOC) projects incremental AccessKit updates and routes semantic actions. Its runtime dependencies are `fret-core`, `fret-render`, and `accesskit`. Embedded applications can use it with their own window loop and adapter.
   - `fret-host` (~3,500 LOC) runs the optional native `winit` shell, docking protocol, native accessibility adapter, and file watcher. It uses `fret-a11y` for projection and logical surface grafts.
2. **Zero engine coupling**: No crate in this workspace may depend on `nara`, `bevy_*`, or any specific game engine. Engine interop happens solely via `UiReflect`, `DataStore`, `UiAction`, and `wgpu::RenderPass`.
3. **Zero `unsafe` in core**: `[workspace.lints.rust] unsafe_code = "forbid"` workspace-wide.
4. **Automated enforcement**. `tools/check_boundaries.py` enforces the seven-crate topology, allowed dependency edges, forbidden external and proc-macro dependencies, and the five-file WGSL cap. It reports per-crate LOC and ADR counts as advisory complexity indicators.
5. **Single coherent model**: No `Compat` dual renderers, no parallel legacy authoring APIs, no separate telemetry/diagnostics mega-crate (keep frame diagnostics to a flat `FrameStats` struct + lightweight snapshot hook), and no Rust binary hot-patching (`Subsecond`).

## Consequences

- Embedded consumers (in-game HUDs, 3D tools, WASM builds) compile quickly and ship zero windowing/OS bloat.
- Whenever a crate grows past its advisory LOC target, maintainers review whether abstractions can be simplified or pushed to `kits/`, without ever cramming or obfuscating core invariants.
