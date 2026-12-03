# ADR-0013: Skin-Agnostic Controller Contracts & Responsibility Layering

- **Status**: Accepted
- **Date**: 2026-12-02
- **Builds On**: [ADR-0001](./0001-hostless-topology-and-budgets.md), [ADR-0003](./0003-fret-kdl-grammar-and-hot-reload.md), [ADR-0006](./0006-headless-behaviors-widgets-and-reflection.md), [ADR-0010](./0010-performance-registries-and-non-goals.md)

## Context

Headless primitives, reflection inspectors, docking engines, 2D vector canvases, and runtime devtools must work identically across `@fret-ui/app`, `@fret-ui/studio`, stylized game HUDs, and custom user design systems. Whenever Rust controller code embeds template names, CSS class prefixes, registry-specific action strings, or palette hex values, swapping or customizing a skin forces Rust changes and couples unrelated layers.

## Decision

### 1. Skin-Agnostic Controller Contracts
Controllers declare the semantic parts, actions, and data bindings required for interaction. `fret_base::CONTROL_TAGS` binds one canonical tag per control to these descriptors, and `BaseRuntime` attaches the controllers to mounted surfaces. Templates and caller configuration supply the registry names, classes, actions, and colors.
- **Static part and port descriptors.** Authored controllers declare part names, cardinality (`0..=1`, `1`, `0..N`), value and action ports, and state projections. The compiler, validator, and runtime attachment use the shared descriptor table. `fret-bindgen` derives typed path, local-state, channel, and action handles from the compiled module's manifest and its declared `extern` contracts.
- **Validation & remount lifetime**: Missing required parts or illegal duplicate parts produce explicit structured diagnostics and reject invalid candidate mounts while keeping the previous valid attachment intact. Remounting or changing binding targets retires stale controller sessions cleanly before attaching new parts.
- **Caller-supplied mapping**: Default skins supply templates, classes, token mappings, and action bindings through external `.fret` assets or explicit caller configuration structs (such as theme-path/action-ID injection), never through Rust string assumptions about a particular registry.
- **Independent-skin verification bar**: Swapping colors alone does not prove skin independence. Controller contracts are verified by running the same interaction, focus, `UiAction`, and AccessKit suite against a minimal test skin with independent template names, node IDs, classes, and layout structure.

### 2. Responsibility-Based Placement Rules
Capabilities are placed strictly by responsibility rather than by component count or visual theme:

| Responsibility | Placement | Examples |
| --- | --- | --- |
| **Tree, layout, text, hit, paint, clip, layer, motion, input & semantics invariants** | Hostless kernel (`fret-render`, `fret-core`, `fret-data`) | `UiTree`, `DataStore`, `CompiledExpr`, `TextEditState`, `LayerStack`, `SpatialNav`, `CommandContext`, built-in `scroll_view` |
| **Pure declarative visuals & layout composition** | `.fret` registries (`@fret-ui/app`, `@fret-ui/studio`, user skins) | Colors, density ladders, typography, shadows, cards, frames, alerts, badges, visual icons |
| **Universal unstyled interaction & collection state machines** | `fret-base` | Toggle/choice groups, `DragNumber`, multi-thumb `Slider`, `Form`/`Field`, `Select`/`Combobox`, `Tabs`, `Accordion`, `Menu`/`MenuBar`/`Toolbar`, `ToastViewport`, virtual `TreeView`, `SplitPane` |
| **Specialized hostless engines (single-vertical or domain-specific)** | Focused workspace crates or external official ecosystem repositories | `fret-dock` for docking, `fret-canvas` for vector painting, `fret-inspector` for reflection editing, and `fret-devtools` for runtime diagnostics. Companion kits supply tables and grids. External repositories provide capabilities with heavy domain dependencies or independent lifecycles. |
| **GPU rendering, accessibility bridge & OS windowing** | Dedicated backend/shell crates (`fret-wgpu`, `fret-a11y`, `fret-host`) | `wgpu` pipelines (`<= 5` WGSL), AccessKit projection, native `winit` shell & OS adapters |
| **Application & engine domain logic** | Host application / game engine | ECS/scene documents, undo policy, file/asset I/O, thumbnails, eyedropper pixel readback, 3D gizmos, gameplay rules, rich document/code editors |

## Consequences

- Any `.fret` design system — official or user-authored — can restyle, rearrange, or replace templates for headless controls, inspectors, docking chrome, and devtools without editing Rust controllers.
- Workspace and external ecosystem crates stay cleanly scoped by responsibility, keeping compile graphs minimal for embedded engines and WebAssembly hosts.
