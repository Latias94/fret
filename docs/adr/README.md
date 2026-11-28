# Fret Architecture Decision Records (ADRs)

Fret enforces a **hard cap of ≤ 12 ADRs** (checked by `tools/check_boundaries.py`).
Every ADR is concise, contract-focused, and directly mapped to work units in
[`../development-plan.md`](../development-plan.md).

| ID | Title | Owns | Status |
| --- | --- | --- | --- |
| [0001](./0001-hostless-topology-and-budgets.md) | Hostless 6-Crate Topology & Hard Budgets | Layering, LOC budgets, zero-bloat rules | Accepted |
| [0002](./0002-three-tier-state-and-reactive-bindings.md) | Three-Tier State, Static-DAG `CompiledExpr` & `UiAction` | `DataStore`, `PathId`, O(1) fanout, two-way bindings | Accepted |
| [0003](./0003-fret-kdl-grammar-and-hot-reload.md) | `.fret` KDL v2 Grammar & 0ms In-Place Hot-Reload | Declarative assets, template/slot, tree diff/patch | Accepted |
| [0004](./0004-drawlist-and-lean-wgpu-pipeline.md) | Unified `DrawList`, Lean `fret-wgpu` & `vello_gpu` Seam | ≤ 5 WGSL pipelines, 3D WorldSpace, batching, atlas | Accepted |
| [0005](./0005-incremental-layout-text-ime-and-a11y.md) | Incremental `taffy` Layout, Native `parley`, IME & A11y | Layout dirtying, shaping cache, UTF-16 IME, semantics | Accepted |
| [0006](./0006-headless-behaviors-widgets-and-reflection.md) | Headless Behavior Engines, ≤ 12 Widgets & `UiReflect` | Composable jobs, `UiSchema` inspector, virtual lists | Accepted |
