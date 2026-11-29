# ADR-0010: Retained SoA Cache Discipline, Official `.fret` Registries & Non-Goals

- **Status**: Accepted
- **Date**: 2026-11-29
- **References**: [ADR-0001](./0001-hostless-topology-and-budgets.md), [ADR-0004](./0004-drawlist-and-lean-wgpu-pipeline.md), [ADR-0006](./0006-headless-behaviors-widgets-and-reflection.md), [ADR-0009](./0009-extension-boundaries-testing-macros-and-ecosystem.md), `repo-ref/zed/crates/gpui/src/{window.rs,taffy.rs}`

## Context

As Fret approaches `0.2.0` and enters post-`0.2.0` cross-framework benchmarking and ecosystem expansion, two long-term risks must be prevented by explicit architectural law:
1. **Speculative cache complexity**: Hybrid frameworks that reconstruct transient element trees and per-frame buffers on draw (e.g., GPUI's View-retained / Element-immediate model) require intricate cross-frame replay machinery (`reuse_prepaint`, `reuse_paint`, `PathHash` Taffy eviction, tombstone index preservation). Fret's persistent SoA scene graph avoids that entire class of complexity and must keep caching minimal, orthogonal, and profile-proven.
2. **Scope creep & component-library bloat**: Without explicit non-goals and an official external `.fret` registry architecture, pressure to match unrelated UI niches (10-line immediate debug overlays, full Web/CSS document engines, MCU software rasterizers, or hardcoded Rust widget suites) would erode Fret's 27.5k LOC budget and hostless `wgpu` focus.

## Decision

### 1. Single-Model Retained SoA & Cache Discipline Law
- **Theoretical Core**: Fret is strictly a **Single-Model Data-Driven Retained SoA Scene Graph (`UiTree`) + Static-DAG Reactive Dataflow (`DataStore` / `CompiledExpr`) + Pure-Data Action Queue (`UiAction`)** — NOT an immediate-mode UI (`egui`) and NOT a View-retained / Element-immediate closure tree (`gpui`).
  - Every UI node owns a permanent `NodeId` (`slotmap`) storing styles, 1:1 `TaffyTree` layout handles, hit bounds, clip state, focus/IME/animation state, and sparse `SemanticsNode` in place.
  - Because UI structure, expressions, and styles are pure serializable `.fret` data rather than compiled Rust closures, hot-reload reconciles live `UiTree` nodes in place in 2–15 ms without `rustc`, a linker, or binary hot-patching (`Subsecond`) — identically across Debug, Release, WASM/WebGPU, game mods, and AI streaming patches.
- **Permitted Essential Caches (Local & Orthogonal)**:
  1. Persistent 1:1 `TaffyTree<NodeId>` mirror with `Contain` subtree isolation and per-solve leaf text measurement cache;
  2. Two-tier `parley` `TextLayoutCache` + GPU `GlyphAtlas` (LRU) & `ImageAtlas`;
  3. Flat `PaintScratch` traversal + balanced R-tree `BoundsTree` batching;
  4. Non-subtractive monotonic `SegmentTree<f64>` `VirtualAxis` + keyed `NodePool`.
- **Forbidden Caches (Unless Proven Necessary by Isolated `B1`–`B7` Profiles)**:
  - No cross-frame hit/listener/focus/paint replay machinery (`reuse_prepaint`/`reuse_paint`, `PathHash` node revival/eviction, tombstone slot arrays);
  - No speculative GPU chunk allocators or persistent vertex-buffer caches without a frozen benchmark proving storage-buffer upload bandwidth is the bottleneck.
- **Cross-Framework Benchmark Contract (`B1`–`B7`)**:
  - Head-to-head comparisons against Rust peers (`egui`, `gpui`, `slint`, optionally `floem`/`iced`/`RmlUi`) run exclusively in an isolated sibling workspace (`fret-bench`) so peer crates never enter Fret's workspace graph.
  - Every workload reports identical metrics: median/p95 CPU frame time, Rust heap allocations, GPU draw calls, uploaded bytes, resident RSS, plus cold/incremental compile time and binary size.

### 2. Three-Layer Official `.fret` Component Registries
Official styled UI packs live **outside** the 6 frozen core crates and strictly follow a 3-layer separation:
1. **Layer 1 — Frozen Unstyled Core**: `fret-core::behaviors` + `fret-core::semantics` + `≤ 12` orthogonal primitives in `fret-widgets`. Never hardcode visual design systems in Rust.
2. **Layer 2 — Official Pure-`.fret` Component Registries**: Declarative `.fret` particle templates & theme tokens bound strictly to the **36 Canonical Semantic Tokens** ([ADR-0009](./0009-extension-boundaries-testing-macros-and-ecosystem.md)). Zero Rust bloat, 0ms hot-reload, supporting dual adoption:
   - **Package import** (`@fret-ui/...`) for fast upgrades; or
   - **Copy-into-project ownership** so design teams and AI tools can customize `.fret` templates directly without forking Rust crates.
3. **Layer 3 — Headless Data Engines & Compound Patterns**: Pure-logic external crates (`fret-table`, `fret-grid` following the functional row/column pipeline model) that render into any Layer-2 `.fret` skin without owning visual styles.
- **Scenario-Orthogonal Registry Naming**: Official registries are named strictly by product scenario — **`fret-ui-app`** (modern general desktop/web/tool UI), **`fret-ui-studio`** (high-density pro-editor / DCC / engine UI), and future **`fret-ui-hud`** (console/gamepad HUD) — never carrying third-party brand names.

### 3. Accepted Trade-Offs & Explicit Non-Goals
- **Accepted Trade-Off**: `.fret` bindings validate at load/mount time rather than Rust compile time (mitigated by load diagnostics, `UiBlueprint::extract_manifest()`, and optional external `fret-bindgen` typed handle generation) and complex state mutations route through `UiAction -> DataStore` rather than inline widget closures. This trade-off is permanent because it unlocks compiler-free 2–15 ms hot-reload, designer autonomy, and zero-JS-VM sandboxing.
- **Explicit Non-Goals (Out of Scope for Fret Core)**:
  1. **Zero-boilerplate 10-line immediate debug panels**: `egui` / Dear ImGui remain superior for ad-hoc throwaway debug windows.
  2. **Word/Notion-scale rich document editors & full Web HTML/CSS/SVG engines**: Fret targets UI controls, HUDs, inspectors, and bounded rich labels/code snippets; complex vector layers opt into `--features vello`.
  3. **Web-ecosystem SaaS CRUD apps**: Apps depending heavily on existing JS/HTML widgets, OAuth web flows, or browser charts belong on Tauri/WebView.
  4. **GPU-less / ultra-low-RAM MCU software rendering**: Fret targets modern `wgpu` (Metal, Vulkan, DX12, WebGPU); bare-metal MCU HMIs belong on `Slint` MCU or LVGL.

## Consequences

- Fret protects its ~27.5k LOC, 0-`unsafe`, 0-core-proc-macro envelope against both speculative caching over-engineering and mismatched feature requests.
- Official UI aesthetics (`fret-ui-app`, `fret-ui-studio`) evolve rapidly as hot-reloadable `.fret` registries without adding a single Rust line to the core engine.
