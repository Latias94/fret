# Fret Architecture

Fret is a pure-Rust, hostless, data-driven retained UI engine for desktop apps, 3D studio workbenches, and in-game HUDs. Callers embed `fret-wgpu` in an existing GPU render pass, rasterize 2D UI with optional `fret-cpu`, or run native desktop windows through `fret-host`.

## Authoritative Documentation Map

| Document | Owns |
| --- | --- |
| [Architecture](#fret-architecture) | System topology, crate responsibilities, dependency direction, and frame dataflow. |
| [Core contracts](contracts.md) | Public runtime invariants, ABI and memory budgets, data ownership, and lifecycle guarantees. |
| [Engine integration](engine-integration.md) | Host setup, input routing, frame scheduling, and rendering. |
| [`.fret` language specification](fret-language-spec.md) | Frozen `@fret(1)` Route Ω syntax, layout primitives, typography, skins, `Secret` firewall, and core invariants (`v1.0-final`). |
| [Package & binary ABI specification](fret-pkg-abi-spec.md) | Frozen `fret.toml`/`.fretb`/`.fretpak` container format, `TypeTable`/`FlatExprDag` verifier, 12-pool relocation, and Mod evolution (`v1.0-final`). |
| [Design system](design-system.md) | Official registry visuals, interaction states, and composition patterns. |
| [UI semantics matrix](ui-semantics-matrix.md) | Capability coverage, ownership by layer, and implementation status. |
| [Architecture decision records](adr/README.md) | Enduring architectural decisions, trade-offs, and considered options. |
| [Testing](testing.md) | Conformance tests for source, shipping assets and mounted behavior. |
| [Implementation plans](plans/README.md) | Execution index, dependencies, delivery status, and acceptance criteria. |
| [Roadmap](roadmap.md) | Future product and ecosystem tracks. |

## Frame Pipeline

```mermaid
flowchart LR
  Assets[".fret assets, themes and localization"] --> Data["fret-data: blueprint and DataStore"]
  Host["Engine or app: input, clock and model"] --> Core["fret-core: retained UiTree"]
  Data -->|"Reconcile and flush bindings"| Core
  Sdk["Headless controls and workbench subsystems"] --> Core
  Core -->|"UiAction and UiCue queues"| Host
  Core -->|"Extract paint and damage"| Abi["fret-render: DrawList and DamageRegion"]
  Abi --> Wgpu["fret-wgpu: caller's wgpu render pass"]
  Abi --> Cpu["fret-cpu: caller's pixel buffer"]
  Core --> A11y["fret-a11y: AccessKit projection"]
```

For source assets, `fret-syntax` reads `@fret(1)`, selects the grammar and builds a lossless CST. `fret-data` links the module against pinned inputs and lowers it to span-free `CompiledIr`. Offline `.fretb` delivery enters at IR admission. The loader verifies executable records and derived proofs against current grants. Both paths reserve resources before publishing the mount, including physical layer and blur targets under `GpuAdmissionLimits` for restricted content. [Source model](adr/0003-fret-source-model.md)

The host supplies frame time, input, and platform services, and settles domain edits from drained `UiAction` queues while routing `UiCue` feedback separately. `fret-data` reconciles validated assets and flushes reactive bindings into `UiTree` in place. Layout, text shaping, paint extraction, and semantic projection read the same retained tree incrementally.
[Hostless runtime ADR](adr/0001-hostless-runtime.md) | [Core contracts](contracts.md) | [Engine integration](engine-integration.md)

## Workspace Topology

| Layer | Crate | Responsibility | Owning ADR |
| --- | --- | --- | --- |
| Hostless kernel | [`fret-render`](../crates/fret-render) | Backend-neutral `DrawList`, `UiSurface`, `DamageRegion`, and texture/material ABI. | [ADR-0021](adr/0021-shared-drawlist.md) |
| Hostless kernel | [`fret-core`](../crates/fret-core) | Retained SoA `UiTree`, incremental layout and text, hit testing, motion, input, and semantics. | [ADR-0015](adr/0015-incremental-layout.md), [ADR-0016](adr/0016-retained-text-editing.md), [ADR-0018](adr/0018-unified-input-routing.md) |
| Source frontend | [`fret-syntax`](../crates/fret-syntax) | Revision selection, lossless CST and source recovery. | [ADR-0003](adr/0003-fret-source-model.md) |
| Hostless kernel | [`fret-data`](../crates/fret-data) | Typed linking, span-free `CompiledIr`, `.fretb` admission and in-place reconciliation, reactive `DataStore`, lexical theming, l10n, and sandboxed patches. | [ADR-0003](adr/0003-fret-source-model.md), [ADR-0005](adr/0005-keyed-reconciliation.md), [ADR-0006](adr/0006-reactive-state.md) |
| Headless controls | [`fret-base`](../crates/fret-base) | `BaseRuntime`, `ControlSpec` and `CONTROL_TAGS`, public controller authoring interfaces, and collection virtualization. | [ADR-0012](adr/0012-skin-agnostic-controls.md), [ADR-0014](adr/0014-keyed-virtualization.md) |
| Workbench | [`fret-canvas`](../crates/fret-canvas) | Hostless 2D vector painting, feathered stroke meshes, curves, hit-testing, and viewport navigation. | [ADR-0002](adr/0002-capability-placement.md) |
| Workbench | [`fret-inspector`](../crates/fret-inspector) | Reflection-driven field editing, multi-selection, color controls, and host edit transactions. | [ADR-0011](adr/0011-host-settled-edits.md) |
| Workbench | [`fret-devtools`](../crates/fret-devtools) | On-demand element, cascade, store, event, and frame inspection. | [ADR-0017](adr/0017-semantic-projection.md) |
| GPU backend | [`fret-wgpu`](../crates/fret-wgpu) | Caller-owned pass integration, shared device resources, per-surface pass state, and optional Vello layers. | [ADR-0022](adr/0022-caller-owned-gpu-pass.md) |
| CPU backend | [`fret-cpu`](../crates/fret-cpu) | Pure-Rust 2D software rasterization into caller-owned buffers with bounded damage redraw. | [ADR-0021](adr/0021-shared-drawlist.md) |
| Accessibility | [`fret-a11y`](../crates/fret-a11y) | Incremental AccessKit projection and semantic action routing; hosts supply native adapters. | [ADR-0017](adr/0017-semantic-projection.md) |
| Optional shell | [`fret-host`](../crates/fret-host) | `winit` event loop behind a platform window seam, independent windows and popups, primary-window docking, `accesskit_xplat` accessibility, clipboard, and hot reload. | [ADR-0001](adr/0001-hostless-runtime.md) |

Companion workspaces build on the root runtime:
- **`kits/`**: Optional vertical UI shells (`fret-table`, `fret-grid`, `fret-datetime`, `fret-graph`, `fret-timeline`, `fret-game`, `fret-fluent`, `fret-ui-assets`), a hostless `fret-dockspace` bridge for dockspace measurement, painting, and committed pane routing, and authoring/verification tooling (`fret-tooling`, `fret-cli`, `fret-lsp`, `fret-bindgen`, `fret-derive`, `fret-test`). The optional `fret-host` shell also uses the bridge. [Companion kits](../kits/README.md) | [ADR-0002](adr/0002-capability-placement.md) | [ADR-0024](adr/0024-validated-tooling.md)
- **`registries/`**: Open `.fret` source asset packages (`@fret-ui/app`, `@fret-ui/studio`, `@fret-ui/game`, `@fret-ui/icons`). [Registries](../registries/README.md) | [ADR-0025](adr/0025-source-registries.md)
- **`fuzz/`**: Stateful oracle fuzzing and pinned regression corpus. [ADR-0013](adr/0013-retained-lifecycle.md)

## Presentation Modes

The native host enables `backend-wgpu` by default. A CPU-only application selects
`default-features = false` and `backend-cpu`, with font and hot-reload features
chosen independently. Native accessibility is independent of renderer selection.

**Airspace Firewall.** Embedded WebViews, hardware video decoders, and external
3D or map SDKs must render offscreen and composite through `TextureId`,
`render_slot`, or `Viewport`. Native OS child windows (including child HWNDs)
must stay outside retained UI layers. Fret owns the clipping, transforms, hit
testing, and paint order of embedded content so menus, popovers, and toasts can
cover it without native z-order occlusion. Independent application windows and
host-owned transient popups retain their own presentation and lifecycle.

| `UiSurface` mode | Where it renders |
| --- | --- |
| `ScreenOverlay` | Pixel-aligned orthographic coordinates for desktop UI, HUDs, and editor overlays. |
| `Offscreen` | Caller-owned texture targets for cached layers, render-to-texture panels, or meshes. |
| `WorldSpace3D` | Caller 3D render passes with `view_proj * model`, depth testing, and planar ray picking. |

Shared device resources (`WgpuUiRenderer`) stay separate from per-surface frame state (`UiPassState`). Built-in shaders are explicitly enumerated in `BUILTIN_WGSL_MANIFEST`, and stylized effects or interleaved 3D draws use `CustomMaterial`, `RenderSlot`, or optional `vello`. `fret-cpu` consumes the same `DrawList` ABI for software presentation on desktop or Canvas2D web fallback.

For a docked primary window, `dockspace::host::LogicalHost` owns tabs, splits, and contained floats.
`fret-host` retains one content surface per pane and composites visible panes with dock chrome,
popups, and drag feedback in dockspace's paint order. The same committed placement drives pane
input and window accessibility. [Docking contract](contracts.md#contract-3-unified-input-cues-semantics--dock-host-fret-core-fret-a11y-fret-host)

[Shared DrawList ADR](adr/0021-shared-drawlist.md) | [Caller-owned GPU pass ADR](adr/0022-caller-owned-gpu-pass.md) | [Boundary checker](../tools/check_boundaries.py)

## Retained State, Interaction, and Verification

- **State and styling**: `DataStore` resolves host, local, and token bindings through static dependency graphs. Selectors match one node; instance-scoped `@visual-from` supplies read-only visual state. Compatible hot reloads reconcile in place. [ADR-0004](adr/0004-single-node-cascade.md) | [ADR-0005](adr/0005-keyed-reconciliation.md) | [ADR-0006](adr/0006-reactive-state.md) | [ADR-0007](adr/0007-lexical-themes.md)
- **Controls and lifecycle**: Headless controllers bind skins through one primary and its admitted decorators and route value proposals to the winning port. Presence retires input and semantics at close while preserving exit visuals. Virtualized pools decouple item identity from reused slots. [ADR-0011](adr/0011-host-settled-edits.md) | [ADR-0012](adr/0012-skin-agnostic-controls.md) | [ADR-0013](adr/0013-retained-lifecycle.md) | [ADR-0014](adr/0014-keyed-virtualization.md)
- **Input and commands**: Retained ownership governs pointer capture, 3D picking, IME key ownership, and per-seat focus. `ScopeTree` derives logical openers and owns opening generations and focus, modal, dismissal, and command ancestry. `LayerStack` owns paint z-order and placement geometry. Geometry updates preserve the current opening. Deferred work validates the credential from its own issuer in the owning `TreeId`. The Why-Not Inspector reads opt-in `RoutingTrace` decisions, including zero-overflow scroll chaining. [Routing and credential lifetimes](adr/0018-unified-input-routing.md#credential-lifetimes) | [ADR-0019](adr/0019-scoped-commands.md) | [ADR-0020](adr/0020-data-driven-motion.md)
- **Enforcement**: [check_boundaries.py](../tools/check_boundaries.py) checks safe Rust, manifest layering, the minimal embedding and LSP dependency closures, and `BUILTIN_WGSL_MANIFEST`. The root, kits, and fuzz workspaces keep their manifests and lockfiles free of `chrono`; the standalone benchmark has its own dependency policy.

Control verification spans forms and ranges; collections and selection; overlays and feedback;
menus and toolbars; disclosure and choice groups; and virtual trees, tables, and grids.
L1 exercises interaction across structurally independent skins. L2 applies incremental
updates to a live `accesskit_consumer::Tree` and inspects the resulting state and focus.
L3 replays shrinkable `UiOp` or family-specific sequences against stateful invariants.
The shared stateful harness uses `ddmin` to reduce a replay while preserving its failure
signature. Family suites exercise these checks through a mix of dual-skin fixtures and
focused controller or geometry tests.
