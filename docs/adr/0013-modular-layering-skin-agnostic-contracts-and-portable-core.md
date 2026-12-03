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
| **GPU rendering, accessibility bridge & OS windowing** | Dedicated backend/shell crates (`fret-wgpu`, `fret-a11y`, `fret-host`) | Explicit manifest-governed `wgpu` pipelines (zero permutation explosion), AccessKit projection, native `winit` shell & OS adapters |
| **Application & engine domain logic** | Host application / game engine | ECS/scene documents, undo policy, file/asset I/O, thumbnails, eyedropper pixel readback, 3D gizmos, gameplay rules, rich document/code editors |

### 3. Anti-Goodhart Governance, Five Auditable Boundary Gates & Three-Tier Completeness Bar (L1–L3)

Across crates, `fret-base` controls, and `fret-wgpu` built-in shaders, Fret explicitly rejects arbitrary numeric count ceilings in recognition of **Goodhart's Law**: once a proxy count (crate count, component count, direct dependency count, or `.wgsl` file count) becomes a rigid target, engineers distort clean module boundaries to beat the counter while real costs (coupling, compile time, permutation explosion, memory) remain unguarded. Admission and quality are governed instead by five auditable boundary gates and a three-tier completeness bar:

1. **Anti-Half-Baked Floor (Ten Non-Outsourceable Low-Level Contracts)**: Cross-OS, multimodal, and accessibility traps that downstream applications reliably mis-implement remain owned by Fret's hostless foundation (`fret-core`, `fret-data`, `fret-base`, and `fret-a11y`): text editing & IME, focus traps & restoration, overlay placement & dismiss stack, hover safe-corridor, multimodal focus visibility, `Select`/`Combobox` collection state, numeric scrubbing, virtualized lists & trees, form validation lifecycle, and incremental AccessKit synchronization.
2. **Anti-Monolith Admission Gate (Responsibility Fit & Zero Host Domain Coupling)**: Every primitive in `fret-base` and every specialized hostless crate communicates exclusively through `ControlSpec`, `ValuePort`, `UiAction`, and plain scalars/slices without coupling to any host ECS world, Undo history, or async runtime. Cross-vertical interaction primitives and WAI-ARIA composite patterns belong in `fret-base`; complex single-vertical headless engines belong in dedicated crates (`fret-dock`, `fret-inspector`, `fret-canvas`, `fret-table`, `fret-grid`).
3. **Zero Behavior Leakage in Skins**: `@fret-ui/app`, `@fret-ui/studio`, and custom `.fret` skins never embed private focus algorithms, shortcut state machines, modal dismissal logic, or accessibility state machines. Purely presentational declarative state stays in `.fret`, while any cross-part visual hook required by a skin is exposed as a generic `PseudoState`, `data-*` attribute, or read-only visual projection so design systems remain losslessly interchangeable.
4. **Dependency & Compile-Time Hygiene**: `fret-base` stays strictly renderer-free and free of generic builder-tree explosion. Direct external dependencies are explicitly allowlisted in `tools/check_boundaries.py` (blocking heavy transitive dependency trees rather than enforcing an arbitrary crate-count quota), and companion `kits/`, `benches/`, and `fuzz/` live in separate Cargo workspaces to preserve fast `rust-analyzer` indexing and incremental builds.
5. **Vertical Sub-Application Engine Firewall**: Modules requiring their own lexer/AST (code editors), document CRDT (rich-text editors), DAG execution engine (node graphs), or statistical chart coordinate systems remain outside core crates. Fret supports them as first-class host extensions through `fret-canvas`, custom materials / `RenderSlot`, virtualization primitives, and `ValuePort` / `UiAction` contracts ([ADR-0010](./0010-performance-registries-and-non-goals.md)).

Every `fret-base` primitive must satisfy every applicable tier of the **Three-Tier Definition of Done**:
- **L1 — Interaction Completeness**: Full applicable keyboard paths (`Tab`/`Shift+Tab`, arrows, `Home`/`End`, `Escape`, `Enter`, `Space`), gamepad directional navigation, idempotent pointer capture & cancel cleanup, and consistent disabled/read-only behavior.
- **L2 — Semantics, Edge & Dual-Skin Completeness**: Panic-free incremental AccessKit roles, states, and relations (verified via live consumer replay), non-corrupting IME composition where editable, controlled and uncontrolled `ValuePort` parity, synchronous `inert` during exit animations where animated or layered, HiDPI physical pixel alignment, and identical verification across two structurally independent skins.
- **L3 — Stateful Stress & Deterministic Regression**: Shrinkable stateful property fuzzing over interleaved input, external store writes/receipts, hot-reload rebinds, and node destruction ([ADR-0017](./0017-retained-sync-invariants-lifecycle-primitives-and-stateful-verification.md)), plus deterministic fixed-clock headless replay proving zero focus deadlocks, zero dangling captures, and zero layout/accessibility tree desync.

## Consequences

- Any `.fret` design system — official or user-authored — can restyle, rearrange, or replace templates for headless controls, inspectors, docking chrome, and devtools without editing Rust controllers.
- Workspace and external ecosystem crates stay cleanly scoped by responsibility, keeping compile graphs minimal for embedded engines and WebAssembly hosts.
