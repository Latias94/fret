# ADR-0010: Retained SoA Cache Discipline, Official `.fret` Registries & Non-Goals

- **Status**: Accepted
- **Date**: 2026-11-29
- **References**: [ADR-0001](./0001-hostless-topology-and-budgets.md), [ADR-0004](./0004-drawlist-and-lean-wgpu-pipeline.md), [ADR-0006](./0006-headless-behaviors-widgets-and-reflection.md), [ADR-0009](./0009-extension-boundaries-testing-macros-and-ecosystem.md), `repo-ref/zed/crates/gpui/src/{window.rs,taffy.rs}`

## Context

Two long-term architectural risks threaten retained Rust UI engines as they mature:
1. **Speculative cache complexity**: Hybrid frameworks that reconstruct transient element trees on draw require intricate cross-frame replay machinery (`reuse_prepaint`, `reuse_paint`, `PathHash` eviction, tombstone arrays). Fret's persistent SoA scene graph avoids that entire class of complexity and must keep caching minimal, orthogonal, and benchmark-justified.
2. **Scope creep & component-library bloat**: Hardcoding opinionated component themes, document editors, or web marketing widgets into core crates slows compilation and compromises Fret's hostless focus.

## Decision

### 1. Single-Model Retained SoA & Cache Discipline Law
- **Theoretical core**: Fret is strictly a **Single-Model Data-Driven Retained SoA Scene Graph (`UiTree`) + Static-DAG Reactive Dataflow (`DataStore` / `CompiledExpr`) + Pure-Data Action Queue (`UiAction`)** — neither an immediate-mode UI nor a View-retained / Element-immediate closure tree.
  - Every UI node owns a permanent `NodeId` (`slotmap`) storing styles, layout outputs, hit bounds, clip state, focus/IME/animation state, and sparse `SemanticsNode` in place.
  - `.fret` describes UI structure, expressions, and styles in serializable data reconciled in place across native builds, WebAssembly/WebGPU, game mods, and streamed patches ([ADR-0003](./0003-fret-kdl-grammar-and-hot-reload.md)).
- **Permitted essential caches (explicit owner, invalidation rule & profile evidence)**:
  1. Retained Taffy layout outputs paired with **sparse per-node Taffy probe caches** (`LayoutState`, invalidated on style/child/text-metric changes) and per-solve leaf text measurement caches ([ADR-0005](./0005-incremental-layout-text-ime-and-a11y.md));
  2. Bounded LRU `TextLayoutCache` keyed by `(TreeId, NodeId)` and page-budgeted GPU `GlyphAtlas` (pinned through GPU pass completion);
  3. Caller-owned reusable `PaintCache` traversal buffers + balanced R-tree `BoundsTree` batching;
  4. Non-subtractive monotonic `SegmentTree<f64>` `VirtualAxis` + persistent keyed row pools ([ADR-0006](./0006-headless-behaviors-widgets-and-reflection.md)).
- **Forbidden caches (unless proven necessary by isolated `B1`–`B7` benchmarks)**:
  - No cross-frame hit/listener/focus/paint replay machinery (`reuse_prepaint`/`reuse_paint`, `PathHash` node revival/eviction, tombstone slot arrays);
  - No persistent GPU geometry chunk allocator or chunk-reassembly cache without a frozen benchmark proving storage-buffer upload bandwidth is the bottleneck.
- **Cross-framework benchmark contract (`B1`–`B7`)**:
  - Head-to-head comparisons against Rust peers run in an isolated sibling workspace (`fret-bench`) so peer crates never enter Fret's workspace graph.
  - Every workload reports measured phase, median/p95 wall time, Rust heap allocations, resident RSS, and GPU draw/upload counters when applicable without equating CPU-only and GPU-submitted phases.

### 2. Three-Layer Official `.fret` Component Registries
Official styled UI packs live outside core runtime crates and follow a three-layer structure:
1. **Layer 1 — Unstyled Hostless Core & Headless SDK.** `fret-core` and `fret-data` provide native layout, input, and the built-in `scroll_view`. `fret-base` provides authored controls and virtualization through the shared `BaseRuntime` and `CONTROL_TAGS` ([ADR-0013](./0013-modular-layering-skin-agnostic-contracts-and-portable-core.md)).
2. **Layer 2 — Official Pure-`.fret` Component Registries**: Declarative templates and themes implementing the 36 canonical semantic tokens ([ADR-0009](./0009-extension-boundaries-testing-macros-and-ecosystem.md)) plus scenario-specific extensions. Consumers may import packages (`@fret-ui/...`) or copy templates into their project for direct ownership, keeping compiler-free hot-reload in both paths.
3. **Layer 3 — Headless Data Engines & Specialized Kits**: `fret-dock`, `fret-canvas`, `fret-inspector`, and `fret-devtools` supply focused workbench capabilities. The companion `fret-table` and `fret-grid` crates and external domain engines use the same `.fret` skin contracts.
- **Registry naming.** Product registries use brand-neutral vertical names. `fret-ui-app` serves desktop apps and tools, `fret-ui-studio` serves dense 3D editors, and `fret-ui-icons` supplies shared icon assets. Game HUDs are served by unstyled `fret-base` / spatial-navigation primitives plus copyable wireframe starter recipes rather than an opinionated official visual HUD skin.

### 3. Accepted Trade-Offs & Explicit Non-Goals
- **Accepted trade-off**: `.fret` validates bindings at compile, load, and mount time (with optional static checks via `fret check` and typed handle generation via `fret-bindgen`). Complex mutations flow through `UiAction` and `DataStore` so templates hot-reload cleanly in place.
- **Explicit non-goals (permanently outside Fret core)**:
  1. **Zero-boilerplate 10-line immediate debug panels**: Immediate-mode UIs remain better suited for ad-hoc throwaway debug windows.
  2. **Word/Notion-scale rich document editors, PDF engines, IDE code editors & full HTML/CSS/SVG engines**: Fret targets UI controls, HUDs, inspectors, and bounded rich text; complex vector scenes opt into `CustomMaterial` or `--features vello`.
  3. **Web-ecosystem SaaS marketing/AI-chat component suites**: Belong in user applications or external packages, never core crates.
  4. **Ultra-low-RAM MCU / `no_std` embedded rendering**: Fret targets desktop/mobile/WASM `wgpu` (Metal, Vulkan, DX12, WebGPU) plus the optional pure-Rust `fret-cpu` software backend for lightweight 2D utilities, CI, and WebGPU fallback.
  5. **Single-pass GPU multiview stereo.** The stereo contract records each eye separately with its own projection and depth.
  6. **Commercial cloud visual collaboration and enterprise multi-agent orchestration.** The public repository delivers an embeddable runtime, portable recipes, and local verification contracts.

## Consequences

- Fret preserves a lean, safe, hostless retained SoA core free of speculative cache machinery and component-library bloat.
- Official registries evolve as hot-reloadable `.fret` assets, with visual styling owned by the registries and behavior owned by the runtime.
