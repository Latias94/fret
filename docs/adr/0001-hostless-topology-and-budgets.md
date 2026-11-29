# ADR-0001: Hostless 6-Crate Topology & Hard Budgets

- **Status**: Accepted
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

1. **Fixed 6-crate core workspace**:
   - `fret-render` (≤ 2,000 LOC): backend-neutral `DrawList`, `UiSurface`, resource IDs. Zero internal fret deps; zero GPU/OS/layout/parser deps.
   - `fret-core` (≤ 6,000 LOC): SoA `UiTree`, dirty flags, incremental `taffy` layout, `parley` text/IME, input/hit-test/3D raycast, composable headless behaviors, host-neutral semantics. Depends only on `fret-render`.
   - `fret-data` (≤ 5,000 LOC): `.fret` KDL v2 parser, `PathId(u32)` `DataStore`, static-DAG `CompiledExpr`, `UiSchema`/`UiReflect`, in-place live diff/patch. Depends on `fret-core`, `fret-render`.
   - `fret-wgpu` (≤ 6,000 LOC, ≤ 5 built-in WGSL files): bring-your-own-`wgpu` Extract/Prepare/Render backend. Depends only on `fret-render` and `wgpu` (+ small atlas/buffer helpers). Never depends on `winit` or `fret-core`.
   - `fret-widgets` (≤ 5,000 LOC): ≤ 12 orthogonal primitives, `virtualizer`-backed pooled virtual list, reflection Inspector builder. Depends on `fret-core`, `fret-data`, `fret-render`.
   - `fret-host` (≤ 3,500 LOC): optional standalone `winit` multi-window shell, `dockspace` port, `accesskit` bridge, file-watched hot-reload. Embedded game engines never depend on `fret-host`.
2. **Zero engine coupling**: No crate in this workspace may depend on `nara`, `bevy_*`, or any specific game engine. Engine interop happens solely via `UiReflect`, `DataStore`, `UiAction`, and `wgpu::RenderPass`.
3. **Zero `unsafe` in core**: `[workspace.lints.rust] unsafe_code = "forbid"` workspace-wide.
4. **Automated enforcement**: `tools/check_boundaries.py` strictly enforces the 6-crate topology, dependency edges, forbidden external/proc-macro deps, and built-in WGSL file count (≤ 5). Per-crate LOC targets and ADR counts (≤ 12) are reported as advisory complexity indicators rather than hard CI failures so correctness, edge-case coverage, and readability are never sacrificed to line-count golfing.
5. **Single coherent model**: No `Compat` dual renderers, no parallel legacy authoring APIs, no separate telemetry/diagnostics mega-crate (keep frame diagnostics to a flat `FrameStats` struct + lightweight snapshot hook), and no Rust binary hot-patching (`Subsecond`).

## Consequences

- Embedded consumers (in-game HUDs, 3D tools, WASM builds) compile quickly and ship zero windowing/OS bloat.
- Whenever a crate grows past its advisory LOC target, maintainers review whether abstractions can be simplified or pushed to `kits/`, without ever cramming or obfuscating core invariants.
