# ADR-0010: Retained SoA Cache Discipline, Official `.fret` Registries & Non-Goals

- **Status**: Accepted (Updated for [ADR-0013](./0013-modular-layering-skin-agnostic-contracts-and-portable-core.md): fixed crate/primitive numeric caps retired; single-model retained SoA, official `.fret` registries & permanent non-goals remain active)
- **Date**: 2026-11-29
- **References**: [ADR-0001](./0001-hostless-topology-and-budgets.md), [ADR-0004](./0004-drawlist-and-lean-wgpu-pipeline.md), [ADR-0006](./0006-headless-behaviors-widgets-and-reflection.md), [ADR-0009](./0009-extension-boundaries-testing-macros-and-ecosystem.md), `repo-ref/zed/crates/gpui/src/{window.rs,taffy.rs}`

## Context

As Fret prepares its `0.2.0` runtime release and expands its ecosystem, two long-term risks must be prevented by explicit architectural law:
1. **Speculative cache complexity**: Hybrid frameworks that reconstruct transient element trees and per-frame buffers on draw (e.g., GPUI's View-retained / Element-immediate model) require intricate cross-frame replay machinery (`reuse_prepaint`, `reuse_paint`, `PathHash` Taffy eviction, tombstone index preservation). Fret's persistent SoA scene graph avoids that entire class of complexity and must keep caching minimal, orthogonal, and profile-proven.
2. **Scope creep & component-library bloat**: An external `.fret` registry keeps styled widgets, document-engine features, and unrelated renderer niches out of the hostless core.

## Decision

### 1. Single-Model Retained SoA & Cache Discipline Law
- **Theoretical Core**: Fret is strictly a **Single-Model Data-Driven Retained SoA Scene Graph (`UiTree`) + Static-DAG Reactive Dataflow (`DataStore` / `CompiledExpr`) + Pure-Data Action Queue (`UiAction`)** — NOT an immediate-mode UI (`egui`) and NOT a View-retained / Element-immediate closure tree (`gpui`).
  - Every UI node owns a permanent `NodeId` (`slotmap`) storing styles, 1:1 Taffy layout caches, hit bounds, clip state, focus/IME/animation state, and sparse `SemanticsNode` in place.
  - `.fret` describes UI structure, expressions, and styles in serializable data. The same compiler-free reconciler updates live `UiTree` nodes in place across native builds, WASM/WebGPU, game mods, and streamed patches. [ADR-0003](./0003-fret-kdl-grammar-and-hot-reload.md)
- **Permitted Essential Caches (Local & Orthogonal)**:
  1. Persistent 1:1 Taffy layout caches with `Contain` subtree isolation and per-solve leaf text measurement cache;
  2. Two-tier `parley` `TextLayoutCache` + GPU `GlyphAtlas` (LRU) & `ImageAtlas`;
  3. Flat `PaintScratch` traversal + balanced R-tree `BoundsTree` batching;
  4. Non-subtractive monotonic `SegmentTree<f64>` `VirtualAxis` + keyed `NodePool`.
- **Forbidden Caches (Unless Proven Necessary by Isolated `B1`–`B7` Profiles)**:
  - No cross-frame hit/listener/focus/paint replay machinery (`reuse_prepaint`/`reuse_paint`, `PathHash` node revival/eviction, tombstone slot arrays);
  - Require a reproducible benchmark showing storage-buffer upload bandwidth is the bottleneck before adding a GPU chunk allocator or persistent vertex-buffer cache.
- **Cross-Framework Benchmark Contract (`B1`–`B7`)**:
  - Head-to-head comparisons against Rust peers (`egui`, `gpui`, `slint`, optionally `floem`/`iced`/`RmlUi`) run exclusively in an isolated sibling workspace (`fret-bench`) so peer crates never enter Fret's workspace graph.
  - Every workload reports its measured phase, median/p95 wall time, Rust heap allocations, and resident RSS. Report GPU draw calls and upload bytes when the backend exposes them. List cold/incremental build time and binary size separately. Do not equate CPU-only and submitted GPU phases.

### 2. Three-Layer Official `.fret` Component Registries
Official styled UI packs live outside the core workspace and follow a three-layer structure.

1. **Layer 1 — Unstyled Core.** `fret-core::behaviors`, `fret-core::semantics`, and up to 12 primitives in `fret-widgets` provide the building blocks. [Core Contracts (0.x — Pre-1.0)](../contracts.md)
2. **Layer 2 — Official Pure-`.fret` Component Registries**. Declarative templates and themes share the 36 canonical semantic tokens and extend them with registry-specific metrics. Namespace tokens when combining registries in one surface. Both adoption paths support compiler-free in-place hot-reload. [ADR-0011](./0011-design-system-ui-state-and-composability.md)
   - **Package import** (`@fret-ui/...`) for fast upgrades; or
   - **Copy-into-project ownership** so design teams and AI tools can customize `.fret` templates directly without forking Rust crates.
3. **Layer 3 — Headless Data Engines & Compound Patterns**: Pure-logic external crates (`fret-table`, `fret-grid` following the functional row/column pipeline model) that render into any Layer-2 `.fret` skin without owning visual styles.
- **Scenario-Orthogonal Registry Naming**: Official registries are named strictly by product scenario — **`fret-ui-app`** (modern general desktop/web/tool UI), **`fret-ui-studio`** (high-density pro-editor / DCC / engine UI), and future **`fret-ui-hud`** (console/gamepad HUD) — never carrying third-party brand names.

### 3. Accepted Trade-Offs & Explicit Non-Goals
- **Accepted trade-off**. `.fret` validates bindings at load and mount time. Authors can check referenced paths through `UiBlueprint::extract_manifest()` or generate typed Rust handles with `fret-bindgen`. Complex state mutations use `UiAction` and `DataStore` so templates can reload in place.
- **Explicit Non-Goals (Out of Scope for Fret Core)**:
  1. **Zero-boilerplate 10-line immediate debug panels**: `egui` / Dear ImGui remain superior for ad-hoc throwaway debug windows.
  2. **Word/Notion-scale rich document editors & full Web HTML/CSS/SVG engines**: Fret targets UI controls, HUDs, inspectors, and bounded rich labels/code snippets; complex vector layers opt into `--features vello`.
  3. **Web-ecosystem SaaS CRUD apps**: Apps depending heavily on existing JS/HTML widgets, OAuth web flows, or browser charts belong on Tauri/WebView.
  4. **GPU-less / ultra-low-RAM MCU software rendering**: Fret targets modern `wgpu` (Metal, Vulkan, DX12, WebGPU); bare-metal MCU HMIs belong on `Slint` MCU or LVGL.

## Consequences

- Fret protects its seven-crate, 0-`unsafe`, 0-core-proc-macro envelope against speculative cache complexity and mismatched feature requests. Per-crate LOC targets are advisory.
- Official UI aesthetics (`fret-ui-app`, `fret-ui-studio`) evolve rapidly as hot-reloadable `.fret` registries without adding a single Rust line to the core engine.
