# Fret Architecture

Fret is a pure-Rust, hostless, data-driven retained UI framework designed to run identically inside
a `wgpu` game/3D engine render pass (desktop & WASM/WebGPU) and as a zero-copy multi-viewport
desktop editor (`fret-host` + `dockspace`).

## Pipeline Overview

```mermaid
flowchart LR
  Assets[".fret KDL v2 / Themes / Atlases via Sans-IO AssetProvider"] --> Data["fret-data (UiBlueprint + PathKey/DataStore + CompiledExpr + Localizer + Sandbox PatchOp)"]
  HostInput["Mouse / Touch / Gamepad / 3D Ray / IME"] --> Core["fret-core (SoA UiTree + Taffy RTL + Parley + Input/Keymap/DnD + Behaviors + Semantics)"]
  Data -->|"Rank-Ordered Flush & O(1) Fanout"| Core
  Core -->|"UiAction Queue + Separate UiCue Queue"| App["Host Engine / Application"]
  Core -->|"Flat Reusable DrawList"| Render["fret-render"]
  Render --> Wgpu["fret-wgpu (Shared Atlas & PassTargetKey Cache + Per-Surface UiPassState)"]
  Wgpu --> Pass["wgpu::RenderPass (Screen / Offscreen / 3D WorldSpace / MSAA / HDR)"]
```

## Core Pillars

### 1. Hostless `wgpu` Embedding & Multi-Window Sharing ([ADR-0001](./adr/0001-hostless-topology-and-budgets.md), [ADR-0004](./adr/0004-drawlist-and-lean-wgpu-pipeline.md))
- **Embedded mode**: Callers feed `InputEvent`s and `dt` into `fret-core`, call `DataStore::flush`, extract into a capacity-retaining `DrawList`, prepare a per-surface `UiPassState`, and record UI directly into an existing `wgpu::RenderPass` (including MSAA and HDR targets). No `fret-host` dependency required.
- **Standalone / editor mode**: Optional `fret-host` layers `winit` multi-window hosting, `dockspace` atomic tear-out docking, incremental `accesskit`, and `.fret` file watching on top of the exact same core and shared `WgpuUiRenderer`.

### 2. Three First-Class `UiSurface` Modes ([ADR-0004](./adr/0004-drawlist-and-lean-wgpu-pipeline.md))
1. **ScreenOverlay**: Orthographic pixel-aligned HUD/editor overlay (`0..width`, `0..height`).
2. **Offscreen**: Renders into any caller-owned `wgpu::TextureView` (diegetic 3D surfaces or cached layers).
3. **WorldSpace3D**: Renders directly inside a 3D transparent pass with `view_proj * model` and depth testing; `fret-core::ray_plane_to_ui_point` projects 3D rays into standard 2D UI coordinates.

### 3. Three-Tier State, Static-DAG Expressions, Theming & 0ms Hot-Reload ([ADR-0002](./adr/0002-three-tier-state-and-reactive-bindings.md), [ADR-0003](./adr/0003-fret-kdl-grammar-and-hot-reload.md), [ADR-0008](./adr/0008-theming-i18n-assets-and-sandbox.md))
- **Host state (`PathOrigin::Host`)**, **UI-local state (`PathOrigin::Local`)**, and **composable theme/env tokens (`PathOrigin::Token`)** share one `DataStore` indexed by interned `PathId(u32)` with zero-cost typed `PathKey<T>` handles — zero separate signal runtime and zero closures.
- **Transient widget state** (`PseudoState`, focus, `ScrollState`, `TextEditState`, sparse `Transform2d`, active animations) lives in sparse `UiTree` SoA columns, preserving full state across `.fret` in-place hot-reloads.
- **Static-DAG `CompiledExpr`** evaluates derived paths and `Localize` expressions in topological `rank` order with equality cutoff (glitch-free), paired with O(1) value-indexed selector fanout for selection/highlight bindings.
- **Two-way bindings** emit canonical `UiAction`s (`Trigger`, `SetPath`, `DragDrop`) tagged with `EditPhase` and `ChangeSource` for single-step Undo/Redo coalescing, while sensory audio/haptic cues drain separately via `UiTree::drain_cues()`.

### 4. Unified Input, Semantics & Extensible Ecosystem ([ADR-0005](./adr/0005-incremental-layout-text-ime-and-a11y.md), [ADR-0006](./adr/0006-headless-behaviors-widgets-and-reflection.md), [ADR-0007](./adr/0007-unified-input-focus-keymaps-and-dnd.md))
- One zero-closure input pipeline handles `PointerEvents` 3D click pass-through, `PointerCapture`, multi-touch, `ActiveInputDevice` modality switching, scoped `SpatialNav`, context `Keymap`s, and cross-window `DragSession`s.
- One sparse `SemanticsNode` + `UiSnapshot` + opt-in `UiObserver` spine powers incremental `accesskit`, the self-hosted Visual UI Inspector, and headless semantic testing/AI automation with zero duplication.
- Heavy domain kits (node graphs, curve editors, `fret-bindgen`, `fret-derive`, `fret-fluent`, `fret-mcp`) live outside the 6 core crates on top of frozen seams (`MaterialDesc`, `ExternalTextureDesc`, `Localizer`, `AssetProvider`, `SandboxPolicy`).

### 5. Architectural Positioning, Cache Discipline & Explicit Non-Goals ([ADR-0010](./adr/0010-performance-registries-and-non-goals.md))
- **True Single-Model Retained SoA**: Unlike immediate-mode UIs (`egui`) that rebuild every widget each frame or hybrid View-retained / Element-immediate UIs (`gpui`) that reconstruct element arenas and replay frame slices (`reuse_prepaint`/`reuse_paint`), Fret retains permanent `NodeId`s in compact SoA columns with a 1:1 `TaffyTree` mirror and static-DAG `DataStore` bindings. This avoids cross-frame replay complexity and enables deterministic compiler-free 2–15 ms `.fret` hot-reload across Debug, Release, WASM, game mods, and AI patches.
- **3-Layer Official `.fret` Component Registries**: Styled UI packs (`fret-ui-app`, `fret-ui-studio`, future `fret-ui-hud`) and headless data engines (`fret-table`, `fret-grid`) live strictly outside the 6 core crates on top of the frozen ≤ 12 primitives and 36 Canonical Semantic Tokens.
- **Explicit Non-Goals**: Fret does not try to replace `egui` for 10-line ad-hoc debug windows, Tauri/WebView for Web-ecosystem SaaS apps, full Word/CSS document engines, or `Slint` MCU / LVGL for GPU-less microcontrollers.

## Navigate

- [Why Fret? Philosophy, Performance Stack & Framework Comparison](./why-fret.md)
- [`.fret` Language Reference (KDL v2)](./fret-language-spec.md)
- [Architecture Decision Records (ADRs)](./adr/README.md)
- [Frozen Core Contracts](./contracts.md)
- [Codex-Executable Development Plan](./development-plan.md)
