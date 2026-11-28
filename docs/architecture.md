# Fret Architecture

Fret is a pure-Rust, hostless, data-driven retained UI framework designed to run identically inside
a `wgpu` game/3D engine render pass (desktop & WASM/WebGPU) and as a zero-copy multi-viewport
desktop editor.

## Pipeline Overview

```mermaid
flowchart LR
  KDL[".fret KDL Assets / Live Patch"] --> Data["fret-data (UiBlueprint + PathId DataStore + CompiledExpr + UiSchema)"]
  HostInput["2D Pointer / Gamepad / 3D Raycast / IME"] --> Core["fret-core (SoA UiTree + Taffy + Parley + Behaviors)"]
  Data -->|"Rank-Ordered Flush & O(1) Fanout"| Core
  Core -->|"UiAction Queue (EditPhase + ChangeSource)"| App["Host Engine / Application"]
  Core -->|"Flat Reusable DrawList"| Render["fret-render"]
  Render --> Wgpu["fret-wgpu (Single Storage Buffer + BoundsTree Batching)"]
  Wgpu --> Pass["wgpu::RenderPass (Screen / Offscreen / 3D WorldSpace)"]
```

## Core Pillars

### 1. Hostless `wgpu` Embedding ([ADR-0001](./adr/0001-hostless-topology-and-budgets.md), [ADR-0004](./adr/0004-drawlist-and-lean-wgpu-pipeline.md))
- **Embedded mode**: Callers feed input events and `dt` into `fret-core`, call `DataStore::flush`, extract into a capacity-retaining `DrawList`, call `WgpuUiRenderer::prepare`, and record UI directly into an existing `wgpu::RenderPass` via `WgpuUiRenderer::render(&mut render_pass, view_proj)`. No `fret-host` dependency required.
- **Standalone / editor mode**: Optional `fret-host` layers `winit` multi-window hosting, `dockspace` tear-out docking, incremental `accesskit`, and `.fret` file watching on top of the exact same core and renderer.

### 2. Three First-Class `UiSurface` Modes ([ADR-0004](./adr/0004-drawlist-and-lean-wgpu-pipeline.md))
1. **ScreenOverlay**: Orthographic pixel-aligned HUD/editor overlay (`0..width`, `0..height`).
2. **Offscreen**: Renders into any caller-owned `wgpu::TextureView` (diegetic 3D surfaces or cached layers).
3. **WorldSpace3D**: Renders directly inside a 3D transparent pass with `view_proj * model` and depth testing; `fret-core::ray_plane_to_ui_point` projects 3D rays into standard 2D UI coordinates.

### 3. Three-Tier State, Static-DAG Expressions & 0ms Hot-Reload ([ADR-0002](./adr/0002-three-tier-state-and-reactive-bindings.md), [ADR-0003](./adr/0003-fret-kdl-grammar-and-hot-reload.md))
- **Host state (`PathOrigin::Host`)** and **UI-local state (`PathOrigin::Local`)** share one `DataStore` indexed by interned `PathId(u32)` — zero separate signal runtime and zero closures.
- **Transient widget state** (`hovered`, `focused`, `ScrollState`, `TextEditState`, `FoldState`) lives in sparse `UiTree` SoA columns, preserving full state across `.fret` in-place hot-reloads.
- **Static-DAG `CompiledExpr`** evaluates derived paths in topological `rank` order with equality cutoff (glitch-free), paired with O(1) value-indexed selector fanout for selection/highlight bindings.
- **Two-way bindings** emit unified `UiAction::SetPath` tagged with `EditPhase::{Begin, Live, Commit, Cancel}` and `ChangeSource` for single-step Undo/Redo coalescing in host engines.

### 4. Performance & Complexity Guardrails ([ADR-0001](./adr/0001-hostless-topology-and-budgets.md), [ADR-0004](./adr/0004-drawlist-and-lean-wgpu-pipeline.md), [ADR-0005](./adr/0005-incremental-layout-text-ime-and-a11y.md))
- In-place SoA mutation with zero full-tree clones or per-phase validation scans.
- Single grow-only storage buffer, procedural `TriangleStrip 0..4`, shader-level `clip_rect` clipping, `BoundsTree` overlap-aware batching, and ≤ 5 built-in WGSL files.
- Persistent 1:1 `TaffyTree`, native `parley::Layout::break_all_lines`, and zero steady-frame heap allocations.
- Optional `vello_gpu` pre-pass offscreen vector layers composited via `DrawCmd::ExternalTexture`.

## Navigate

- [Architecture Decision Records (ADRs)](./adr/README.md)
- [Frozen Core Contracts](./contracts.md)
- [Codex-Executable Development Plan](./development-plan.md)
