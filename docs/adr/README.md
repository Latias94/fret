# Fret Architecture Decision Records (ADRs)

Fret enforces a **hard cap of ≤ 12 ADRs** (checked by `tools/check_boundaries.py`).
Every ADR is concise, contract-focused, and directly mapped to work units in
[`../development-plan.md`](../development-plan.md).

| ID | Title | Owns | Status |
| --- | --- | --- | --- |
| [0001](./0001-hostless-topology-and-budgets.md) | Hostless 6-Crate Topology & Hard Budgets | Layering, LOC budgets, zero-bloat rules | Accepted |
| [0002](./0002-three-tier-state-and-reactive-bindings.md) | Three-Tier State, Static-DAG `CompiledExpr` & `UiAction` | `DataStore`, `PathKey<T>`, `ActionInterner`, O(1) fanout, two-way bindings | Accepted |
| [0003](./0003-fret-kdl-grammar-and-hot-reload.md) | `.fret` KDL v2 Grammar & 0ms In-Place Hot-Reload | KDL v2 lexical rules, declarations, `SourceSpan`, tree diff/patch | Accepted |
| [0004](./0004-drawlist-and-lean-wgpu-pipeline.md) | Unified `DrawList`, Lean `fret-wgpu` & `vello_gpu` Seam | Shared `WgpuUiRenderer`/`UiPassState`, color/MSAA/HDR, `ExternalTextureDesc`, `MaterialDesc`, ≤ 5 WGSL | Accepted |
| [0005](./0005-incremental-layout-text-ime-and-a11y.md) | Incremental `taffy` Layout, Native `parley`, Responsive RTL, IME & A11y | `Length`/`ViewportMetrics`, RTL, `parley` locale, UTF-16 IME, incremental `a11y_dirty` | Accepted |
| [0006](./0006-headless-behaviors-widgets-and-reflection.md) | Headless Behavior Engines, ≤ 12 Widgets & `UiReflect` | Composable jobs, `UiSchema` inspector, virtual lists | Accepted |
| [0007](./0007-unified-input-focus-keymaps-and-dnd.md) | Unified Input Routing, Multi-Device Focus, Keymaps & Drag-and-Drop | `PointerEvents`, `InputResponse`, `PointerCapture`, `ActiveInputDevice`, `SpatialNav`, `Keymap`, `DragSession`, `UiCue` | Accepted |
| [0008](./0008-theming-i18n-assets-and-sandbox.md) | Theming, Hostless i18n, Sans-IO Assets, Motion & Sandboxed `PatchOp` | `tokens`/`theme`, `Localizer`, `Curve`/`reduced_motion`, `AssetProvider`, `SandboxPolicy`, `UiSnapshot`/`UiObserver` | Accepted |
| [0009](./0009-extension-boundaries-testing-macros-and-ecosystem.md) | Extension Boundaries, Observability Spine, Macros & Ecosystem Governance | Particle/Spine `CustomMaterial`, RenderTexture/multi-space, `VirtualAxis`, `MountDelta`, engine click contract, `observe`/`BatchBreakReason`, macros, 36-token contract | Accepted |
| [0010](./0010-performance-registries-and-non-goals.md) | Retained SoA Cache Discipline, Official `.fret` Registries & Non-Goals | Retained SoA vs hybrid cache law, `B1`–`B7` bench contract, 3-layer `fret-ui-app`/`fret-ui-studio` registries, explicit trade-offs & non-goals | Accepted |
