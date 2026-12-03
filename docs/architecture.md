# Fret architecture

Fret is a pure-Rust, hostless, data-driven retained UI engine for game HUDs and 3D/GPU studio
tools. A caller can embed `fret-wgpu` in an existing render pass, use the same runtime for native
windows with `fret-host`, or rasterize 2D UI with optional `fret-cpu`.

## Authoritative Documentation Map (Single Source of Truth)

| Document | Owns |
| --- | --- |
| [Architecture](#fret-architecture) | System topology, crate responsibilities, and the frame pipeline. |
| [Core contracts](contracts.md) | Public runtime invariants, data ownership, and lifecycle guarantees. |
| [Engine integration](engine-integration.md) | Host setup, input routing, frame scheduling, and rendering recipes. |
| [`.fret` language reference](fret-language-spec.md) | Authoring syntax, declarations, expressions, properties, and selectors. |
| [Design system](design-system.md) | Official registry visuals, interaction states, and composition patterns. |
| [UI semantics matrix](ui-semantics-matrix.md) | Capability coverage, ownership by layer, and implementation status. |
| [Architecture decision records](adr/README.md) | Accepted architectural decisions, rationale, and trade-offs. |
| [Implementation plans](plans/README.md) | Canonical execution index, dependencies, delivery status, and acceptance criteria. |
| [Roadmap](roadmap.md) | Future product and ecosystem tracks. |

Link to the owning document when referring to a contract, decision, or implementation plan.

## Frame pipeline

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

The host routes input, supplies frame time, and handles application actions and sensory cues.
`fret-data` flushes bindings and updates `UiTree` in place. Layout uses retained Taffy caches and
Parley text layout. Paint extraction reuses `DrawList`, `PaintCache` and the text cache. The
warmed Phantom HUD test measures zero heap allocations during update and extraction.
[Input and frame integration](engine-integration.md) | [HUD allocation test](../crates/fret-host/tests/phantom_hud.rs)

## Workspace topology

| Layer | Crate | Responsibility |
| --- | --- | --- |
| Hostless kernel | [`fret-render`](../crates/fret-render) | Backend-neutral `DrawList`, `UiSurface`, `DamageRegion`, and texture and material contracts. |
| Hostless kernel | [`fret-core`](../crates/fret-core) | Retained SoA `UiTree`, incremental layout and text, hit testing, animation, input, and semantics. |
| Hostless kernel | [`fret-data`](../crates/fret-data) | KDL v2 `.fret` compiler and reconciler, reactive `DataStore`, theming, localization, and sandboxed patches. |
| Headless controls | [`fret-base`](../crates/fret-base) | `BaseRuntime`, skin-agnostic control and value ports, and collection virtualization. |
| Workbench | [`fret-dock`](../crates/fret-dock) | Docking graph, tab and split layout, drop targets, and protocols for floating panes and native tear-out. |
| Workbench | [`fret-canvas`](../crates/fret-canvas) | Vector painting, viewport panning, 1D Bézier curves, and gradient ramps. |
| Workbench | [`fret-inspector`](../crates/fret-inspector) | Reflection-driven field editing, multi-selection, HDR/OKHSL color controls, and edit transactions. |
| Workbench | [`fret-devtools`](../crates/fret-devtools) | On-demand element, cascade, store, event, and frame inspection. |
| GPU backend | [`fret-wgpu`](../crates/fret-wgpu) | Caller-owned pass integration, per-surface batch state, shared atlas, and optional Vello vector layers. |
| CPU backend | [`fret-cpu`](../crates/fret-cpu) | Pure-Rust rasterization into caller-owned buffers with incremental dirty-rectangle redraw. |
| Accessibility | [`fret-a11y`](../crates/fret-a11y) | Incremental AccessKit projection and semantic action routing. The host supplies the native adapter. |
| Optional shell | [`fret-host`](../crates/fret-host) | Native `winit` event loop, window and docking integration, accessibility, clipboard, and file watching. |

Each surface attaches authored controls through `BaseRuntime`. `fret_base::CONTROL_TAGS` defines
one canonical tag and its associated parts, ports, and state projections for each control. Native
scrolling is part of `UiTree` and available through the built-in `.fret` tag `scroll_view`.
[Workspace manifest](../Cargo.toml)

App, Studio and icon registries supply `.fret` templates and themes. Rust controllers define the
parts, ports and state that any skin can wire. App and Studio can share one surface and color
scheme with independent spacing and typography. The companion `kits/` workspace includes tables,
grids, headless tests, reflection derives, binding generation, Fluent localization, asset bundles
and the `fret` CLI. [Skin contract ADR](adr/0013-modular-layering-skin-agnostic-contracts-and-portable-core.md) |
[Registries](../registries/README.md) | [Companion kits](../kits/README.md)

## Rendering and presentation

**Embedded `wgpu`.** The engine owns the device, queue, attachments, window and event loop.
`WgpuUiRenderer` shares pipelines and atlases across targets. Each independently prepared target
keeps its own `UiPassState`. Prepare draw data and any required layer prepasses, then record it
into the caller's `wgpu::RenderPass`. `RenderSlot` invokes caller draws in paint order in the
root pass. Phantom // Rift records its Reverse-Z arena between HUD layers. The GPU pipeline
uses per-instance clipping and a compact, explicitly allowlisted set of built-in `.wgsl` shaders with lazy pipeline compilation.
[Renderer ADR](adr/0004-drawlist-and-lean-wgpu-pipeline.md) |
[Phantom pass recording](../crates/fret-host/examples/phantom_hud/gpu.rs)

| `UiSurface` mode | Where it renders |
| --- | --- |
| `ScreenOverlay` | In pixel-aligned orthographic coordinates for HUDs and editor overlays. |
| `Offscreen` | Into a caller-owned texture target for a panel, cached layer or texture mapped onto a mesh. |
| `WorldSpace3D` | In the 3D pass with `view_proj * model` and depth testing. `WorldUiQuad` supports finite-panel picking and projection onto the plane during capture. |

**Native desktop and software rendering.** `fret-host` provides the native shell for App utilities
and Studio workbenches. Its `backend-cpu` feature enables software presentation through
`softbuffer` on desktop or Canvas2D on the web. `fret-cpu` consumes the same `DrawList` as
`fret-wgpu`, with up to three rectangles per `DamageRegion` and damage history for rotating
buffers. 3D interleaving and custom WGSL materials use `fret-wgpu`.
[Host backend setup](../crates/fret-host/README.md#software-rendering) |
[CPU renderer](../crates/fret-cpu/README.md)

## Retained state and interaction

- Host, UI-local and theme or environment token paths share an interned `DataStore`. Static
  `CompiledExpr` bindings evaluate in dependency order with equality cutoff, and selector
  buckets route changes to matching targets. [Reactive bindings ADR](adr/0002-three-tier-state-and-reactive-bindings.md)
- `UiTree` owns retained interaction state, including focus, scroll, IME and animation state.
  Keyed reloads preserve compatible state and leave the live UI in place when a candidate fails
  validation. [Hot-reload ADR](adr/0003-fret-kdl-grammar-and-hot-reload.md)
- Controls emit `UiAction`s and keep audio and haptic `UiCue`s in a separate queue. Edit phases
  and change sources let applications group writes into Undo transactions. The input pipeline
  supports pointer capture, 3D picking, scoped spatial navigation, keymaps and cross-window
  drag sessions. [Input ADR](adr/0007-unified-input-focus-keymaps-and-dnd.md)
- Core semantics and observation hooks serve native accessibility, on-demand DevTools and
  headless testing. The workspace forbids unsafe code and checks unidirectional crate
  dependencies and the shader limit. [Accessibility ADR](adr/0005-incremental-layout-text-ime-and-a11y.md) |
  [Boundary checker](../tools/check_boundaries.py)
