# Fret Architecture

Fret is a pure-Rust, hostless, data-driven retained UI framework designed to run identically inside
a `wgpu` game/3D engine render pass (desktop & WASM/WebGPU) and as a zero-copy multi-viewport
desktop editor (`fret-host` + `fret-dock`).

## Pipeline Overview

```mermaid
flowchart LR
  Assets[".fret KDL v2 / Themes / Atlases via Sans-IO AssetProvider"] --> Data["fret-data (UiBlueprint + PathKey/DataStore + CompiledExpr + Localizer + Sandbox PatchOp)"]
  HostInput["Mouse / Touch / Gamepad / 3D Ray / IME"] --> Core["fret-core (SoA UiTree + Taffy RTL + Parley + Input/Keymap/DnD + Behaviors + Semantics)"]
  Data -->|"Rank-Ordered Flush & Tree-Scoped Bindings"| Core
  Core -->|"UiAction Queue + Separate UiCue Queue"| App["Host Engine / Application"]
  Core -->|"Flat Reusable DrawList"| Render["fret-render"]
  Render --> Wgpu["fret-wgpu (Shared Atlas & PassTargetKey Cache + Per-Surface UiPassState)"]
  Wgpu --> Pass["wgpu::RenderPass (Screen / Offscreen / 3D WorldSpace / MSAA / HDR)"]
```

## Core Pillars

### 1. Hostless `wgpu` Embedding & Multi-Window Sharing ([ADR-0001](./adr/0001-hostless-topology-and-budgets.md), [ADR-0004](./adr/0004-drawlist-and-lean-wgpu-pipeline.md))
- **Embedded mode**. Callers feed `InputEvent`s and `dt` into `fret-core`, call `DataStore::flush`, extract into a capacity-retaining `DrawList`, prepare a per-surface `UiPassState`, and record UI directly into an existing `wgpu::RenderPass` (including MSAA and HDR targets). Applications can use `fret-a11y` with their own platform adapter.
- **Standalone / editor mode**: Optional `fret-host` layers `winit` multi-window hosting, `fret-dock` atomic tear-out docking, incremental `accesskit`, and `.fret` file watching on top of the exact same core and shared `WgpuUiRenderer`. Embedded hosts can use `fret-dock` directly and supply their own chrome, hit testing, and presentation receipts.

### 2. Three First-Class `UiSurface` Modes ([ADR-0004](./adr/0004-drawlist-and-lean-wgpu-pipeline.md))
1. **ScreenOverlay**: Orthographic pixel-aligned HUD/editor overlay (`0..width`, `0..height`).
2. **Offscreen**: Renders into any caller-owned `wgpu::TextureView` (diegetic 3D surfaces or cached layers).
3. **WorldSpace3D** renders inside a depth-tested 3D pass with `view_proj * model`. `WorldUiQuad::pick` projects a ray onto the finite panel, and `WorldUiQuad::project_capture` maps an active pointer onto the panel's infinite plane.

### 3. Three-Tier State, Static-DAG Expressions, Theming & Compiler-Free Hot-Reload
- **Host state (`PathOrigin::Host`)**, **UI-local state (`PathOrigin::Local`)**, and **composable theme/env tokens (`PathOrigin::Token`)** share one `DataStore` indexed by interned `PathId(u32)` with zero-cost typed `PathKey<T>` handles — zero separate signal runtime and zero closures.
- **Transient widget state** (`PseudoState`, focus, `ScrollState`, `TextEditState`, sparse `Transform2d`, active animations) lives in sparse `UiTree` SoA columns. Reload migrates active interactions only across compatible keyed matches. [ADR-0003](./adr/0003-fret-kdl-grammar-and-hot-reload.md)
- **Static-DAG `CompiledExpr`** evaluates derived paths and `Localize` expressions in topological `rank` order with equality cutoff. One `DataStore` can serve multiple trees, with `O(1)` selector-bucket lookup per tree and `O(k)` fanout to the matching readers. [ADR-0002](./adr/0002-three-tier-state-and-reactive-bindings.md) · [ADR-0008](./adr/0008-theming-i18n-assets-and-sandbox.md)
- **Two-way bindings** emit canonical `UiAction`s (`Trigger`, `SetPath`, `DragDrop`) tagged with `EditPhase` and `ChangeSource` for single-step Undo/Redo coalescing, while sensory audio/haptic cues drain separately via `UiTree::drain_cues()`.

### 4. Unified Input, Semantics & Extensible Ecosystem ([ADR-0005](./adr/0005-incremental-layout-text-ime-and-a11y.md), [ADR-0006](./adr/0006-headless-behaviors-widgets-and-reflection.md), [ADR-0007](./adr/0007-unified-input-focus-keymaps-and-dnd.md))
- One zero-closure input pipeline handles `PointerFilter` 3D click pass-through, `PointerCapture`, multi-touch, `ActiveInputDevice` modality switching, scoped `SpatialNav`, context `Keymap`s, and cross-window `DragSession`s.
- One sparse `SemanticsNode` + `UiSnapshot` + opt-in `UiObserver` spine powers incremental `accesskit`, the self-hosted Visual UI Inspector, and headless semantic testing/AI automation with zero duplication.
- Domain kits such as node graphs and curve editors live outside the core workspace. They use `MaterialDesc`, `ExternalTextureDesc`, `Localizer`, `AssetProvider`, and `SandboxPolicy`. [Core Contracts (0.x — Pre-1.0)](contracts.md)

### 5. Architectural Positioning, Cache Discipline & Explicit Non-Goals ([ADR-0010](./adr/0010-performance-registries-and-non-goals.md))
- **Retained SoA**. Fret keeps permanent `NodeId`s in compact SoA columns with keyed Taffy caches and static-DAG `DataStore` bindings. The same in-place reconciler serves native builds, WASM, game mods, and streamed patches. [ADR-0010](./adr/0010-performance-registries-and-non-goals.md)
- **Official `.fret` component registries.** App and Studio can share one surface and system color scheme while keeping their own typography and density. Their skins use authored widget parts and the canonical semantic tokens. Companion table and grid kits share core selection and the widget crate's native `VirtualAxis`. [ADR-0011](./adr/0011-design-system-ui-state-and-composability.md)
- **Explicit Non-Goals**: Fret does not try to replace `egui` for 10-line ad-hoc debug windows, Tauri/WebView for Web-ecosystem SaaS apps, full Word/CSS document engines, or `Slint` MCU / LVGL for GPU-less microcontrollers.

## Navigate

- [Why Fret? Philosophy, Performance Stack & Framework Comparison](./why-fret.md)
- [`.fret` Language Reference (KDL v2)](./fret-language-spec.md)
- [Architecture Decision Records (ADRs)](./adr/README.md)
- [Core Contracts (0.x — Pre-1.0)](./contracts.md)
- [Codex-Executable Development Plan](./development-plan.md)
