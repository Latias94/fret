# Fret Architecture Decision Records (ADRs)

`tools/check_boundaries.py` reports the ADR count against an advisory target of twelve.
Every ADR is concise, contract-focused, and directly mapped to work units in
[`../development-plan.md`](../development-plan.md).

| ID | Title | Owns | Status |
| --- | --- | --- | --- |
| [0001](./0001-hostless-topology-and-budgets.md) | Hostless Seven-Crate Topology & Boundary Checks | Layering, dependency boundaries, shader cap, LOC targets | Accepted |
| [0002](./0002-three-tier-state-and-reactive-bindings.md) | Three-Tier State, Static-DAG `CompiledExpr` & `UiAction` | `DataStore`, `TreeId`, typed handles, selector buckets, two-way bindings | Accepted |
| [0003](./0003-fret-kdl-grammar-and-hot-reload.md) | `.fret` KDL v2 Grammar & Compiler-Free In-Place Hot-Reload | KDL v2, `SourceSpan`, session migration, tree ownership | Accepted |
| [0004](./0004-drawlist-and-lean-wgpu-pipeline.md) | Unified `DrawList`, Lean `fret-wgpu` & `vello_gpu` Seam | Shared `WgpuUiRenderer`/`UiPassState`, color/MSAA/HDR, `ExternalTextureDesc`, `MaterialDesc`, ≤ 5 WGSL | Accepted |
| [0005](./0005-incremental-layout-text-ime-and-a11y.md) | Incremental `taffy` Layout, Native `parley`, Responsive RTL, IME & A11y | `Length`/`ViewportMetrics`, RTL, `parley` locale, UTF-16 IME, pull-based `A11yCursor` | Accepted |
| [0006](./0006-headless-behaviors-widgets-and-reflection.md) | Headless Behavior Engines, ≤ 12 Widgets & `UiReflect` | Composable jobs, `UiSchema` inspector, virtual lists | Accepted |
| [0007](./0007-unified-input-focus-keymaps-and-dnd.md) | Unified Input Routing, Multi-Device Focus, Keymaps & Drag-and-Drop | `PointerEvents`, `InputResponse`, `PointerCapture`, `ActiveInputDevice`, `SpatialNav`, `Keymap`, `DragSession`, `UiCue` | Accepted |
| [0008](./0008-theming-i18n-assets-and-sandbox.md) | Theming, Hostless i18n, Sans-IO Assets, Motion & Sandboxed `PatchOp` | `tokens`/`theme`, `Localizer`, `Curve`/`reduced_motion`, `AssetProvider`, `SandboxPolicy`, `UiSnapshot`/`UiObserver` | Accepted |
| [0009](./0009-extension-boundaries-testing-macros-and-ecosystem.md) | Extension Boundaries, Observability Spine, Macros & Ecosystem Governance | Particle/Spine `CustomMaterial`, RenderTexture/multi-space, `VirtualAxis`, `MountDelta`, engine click contract, `observe`/`BatchBreakReason`, macros, 36-token contract | Accepted |
| [0010](./0010-performance-registries-and-non-goals.md) | Retained SoA Cache Discipline, Official `.fret` Registries & Non-Goals | Retained SoA vs hybrid cache law, `B1`–`B7` bench contract, 3-layer `fret-ui-app`/`fret-ui-studio` registries, explicit trade-offs & non-goals | Accepted |
| [0011](./0011-design-system-ui-state-and-composability.md) | Orthogonal UI State Model, Dual-Registry Token Coexistence, `.fret` Composability & Zero-Overhead Visual Primitives | 16-bit `PseudoState`, `EditMode::{Absolute, RelativeDelta}`, `$app::*`/`$studio::*` coexistence, `.fret` a11y linking & composition, `hit_slop`, `NodeKind::Icon`, `SdfQuad` polish | Accepted |
| [0012](./0012-foundation-contracts-overlays-and-local-actions.md) | Pre-`v0.2.0` Foundation Contracts, Native Overlays, Atomic Local Actions & Large-Scale `.fret` Governance | Press-time 3D/HUD ownership, `UiScalePolicy` & 4-mode root sizing, 4×MSAA HUD glass & premul sprites, single-winner `...rest` & Vec channels, hierarchical local `state` & atomic `set`/`emit`, file-scoped styles & `fret check`, AccessKit ID rotation, `PasswordInput` privacy, `Viewport(Option<TextureId>)` | Accepted |
