# Fret Architecture

Fret is a pure-Rust, hostless, retained UI engine for desktop apps, 3D studio
workbenches, and in-game HUDs. Callers embed `fret-wgpu` in an existing render
pass, rasterize 2D UI with optional `fret-cpu`, or run native windows through
`fret-host`.

## Authoritative Documentation Map

| Document | Owns |
| --- | --- |
| [Architecture](#fret-architecture) | System topology, dependency direction, and frame dataflow. |
| [Core contracts](contracts.md) | Observable runtime, source, ABI, memory, and lifecycle guarantees. |
| [Engine integration](engine-integration.md) | Host setup, input routing, frame scheduling, and presentation. |
| [Language specification](fret-language-spec.md) | Frozen `@fret(1)` grammar, layout, typography, skins, themes, and information flow. |
| [Package and ABI specification](fret-pkg-abi-spec.md) | `fret.toml`, `.fretb`, `.fretpak`, mount verification, and Mod evolution. |
| [Design system](design-system.md) | Token, skin, theme, interaction, and composition guidance. |
| [Component craft standards](component-craft-standards.md) | Component defaults, accessibility, motion, and authoring ratchets. |
| [UI semantics matrix](ui-semantics-matrix.md) | Capability coverage, ownership by layer, and implementation status. |
| [Testing](testing.md) | Source, compiler, loader, runtime, and visual verification. |
| [ADRs](adr/README.md) | Focused architectural decisions and their positive contracts. |
| [Implementation plans](plans/README.md) | Cutover status, dependencies, and acceptance criteria. |
| [Roadmap](roadmap.md) | Future product and ecosystem tracks. |

## Frame Pipeline

The diagram shows the frozen v1 architecture. Compiler and loader APIs are
available in this checkout. The cutover plan tracks the remaining integration
with retained mounts and tooling. [Cutover plan](plans/23-fret-v1-cutover.md)

```mermaid
flowchart LR
  Source["@fret(1) source + fret.toml"] --> Syntax["fret-syntax: lossless CST"]
  Syntax --> Compiler["fret-compiler: link, type-check, lint, emit"]
  Compiler --> Bundle[".fretb / .fretpak"]
  Bundle --> Loader["fret-loader: safe binary verification"]
  Loader --> Data["fret-data: validated mount and DataStore"]
  Data -->|"Reconcile and flush bindings"| Core["fret-core: retained UiTree"]
  Host["Engine or app"] -->|"Input and frame time"| Core
  Host -->|"Host values and assets"| Data
  Controls["fret-base: headless controllers"] --> Core
  Core -->|"Actions and cues"| Host
  Core -->|"Paint and damage"| Render["fret-render: shared DrawList ABI"]
  Render --> GPU["fret-wgpu: caller-owned pass"]
  Render --> CPU["fret-cpu: caller-owned pixels"]
  Core --> A11y["fret-a11y: AccessKit projection"]
```

`fret-syntax` selects the frozen revision and preserves source bytes, comments,
and spans in a lossless CST. `fret-compiler` links packages, checks typed
bindings and capability contracts, applies manifest lints, and emits deterministic
ABI v1 bundles. `fret-loader` enforces `#![forbid(unsafe_code)]` and verifies
`.fretb` bundles and flat `.fretpak` archives using supplied bytes, policy, and
asset probes. The release path begins at the binary verifier. It checks bounds,
digests, section order, exact types, taint, and admission budgets before runtime
attachment. `fret-data` settles bindings and reconciles the verified program
into the existing `UiTree`. The host supplies time, input, and platform services,
settles `UiAction`s, and routes `UiCue` feedback. Layout, text shaping, paint
extraction, and semantic projection read the same retained tree incrementally.
[Source ADR](adr/0003-fret-source-model.md) | [Hostless runtime ADR](adr/0001-hostless-runtime.md)

## Workspace Topology

| Layer | Crate | Responsibility |
| --- | --- | --- |
| Source | [`fret-syntax`](../crates/fret-syntax) | Lossless `@fret(1)` CST and recovery. |
| Compiler | [`fret-compiler`](../crates/fret-compiler) | Package linking, type checking, lints, ABI emission, formatting, and App/Mod ABI diffs. |
| Loader | [`fret-loader`](../crates/fret-loader) | `.fretb` and `.fretpak` verification independent of source parsing. |
| Data | [`fret-data`](../crates/fret-data) | Validated binding graphs, `DataStore`, localization, assets, and in-place reconciliation. |
| Runtime | [`fret-core`](../crates/fret-core) | Retained SoA `UiTree`, input, layout, text, motion, focus, and semantics. |
| Controls | [`fret-base`](../crates/fret-base) | `BaseRuntime`, `CONTROL_TAGS`, controller parts, ports, receipts, and virtualization. |
| Workbench | [`fret-canvas`](../crates/fret-canvas), [`fret-inspector`](../crates/fret-inspector), [`fret-devtools`](../crates/fret-devtools) | Hostless vector paint and hit testing, reflection and edit transactions, and opt-in runtime inspection. |
| Paint | [`fret-render`](../crates/fret-render) | `DrawList`, `UiSurface`, `DamageRegion`, and `PaintPayloadBuffer`. |
| Backend | [`fret-wgpu`](../crates/fret-wgpu), [`fret-cpu`](../crates/fret-cpu) | GPU recording and CPU rasterization of the same paint ABI. |
| Semantics | [`fret-a11y`](../crates/fret-a11y) | Incremental AccessKit projection and semantic action routing. |
| Host | [`fret-host`](../crates/fret-host) | Optional `winit` event loop and window seam, independent windows and popups, docking, clipboard, hot reload, and native accessibility adapters. |

`fret-core` encapsulates Taffy. Public APIs use `fret_core::Direction` and Fret's
own layout types. The six v1 topologies project one `w` and one `h` sizing slot
per node onto the retained layout solver. [Layout ADR](adr/0015-incremental-layout.md) | [Language layout rules](fret-language-spec.md#2-six-unique-topology-primitives-native-rtl-closed-enums-and-single-slot-size-algebra)

Companion workspaces build on the root runtime.

- `kits/` provides vertical controls, the `fret-dockspace` bridge, and
  `fret-ui-assets`. Tooling includes `fret-cli`, `fret-lsp`, `fret-bindgen`, and
  `fret-test`. [Companion kits](../kits/README.md) | [Tooling ADR](adr/0024-validated-tooling.md)
- `registries/` contains the official UI sources. Their v1 package identities
  use the `@fret_ui` namespace and the manifest's export facade.
  [Registries](../registries/README.md) | [Source registry ADR](adr/0025-source-registries.md)
- `fuzz/` holds stateful oracle fuzzing and the pinned regression corpus.

## Presentation Modes

The native host enables `backend-wgpu` by default. A CPU-only application
selects `default-features = false` and `backend-cpu`. Font, hot-reload, and
native accessibility options are independent of renderer selection.

| `UiSurface` mode | Where it renders |
| --- | --- |
| `ScreenOverlay` | Pixel-aligned orthographic coordinates for desktop UI, HUDs, and editor overlays. |
| `Offscreen` | Caller-owned texture targets for render-to-texture panels, cached layers, or meshes. |
| `WorldSpace3D` | Caller 3D passes with `view_proj * model`, depth testing, and planar ray picking. |

CPU and GPU consume one `DrawList` ABI. `QuadInstance` stores compact indices
into themed gradient and background-image records. `PaintPayloadBuffer` supplies
the read-only GPU SSBO and matching CPU payloads. `WgpuUiRenderer` shares device
resources and `UiPassState` owns per-surface preparation. `fret-wgpu` records into
the caller's pass and `fret-cpu` rasterizes into caller-owned pixels. Custom effects
and 3D draws enter through `CustomMaterial`, `RenderSlot`, or optional Vello
layers. [Shared DrawList ADR](adr/0021-shared-drawlist.md) | [Caller-owned GPU pass ADR](adr/0022-caller-owned-gpu-pass.md)

Embedded WebViews, video, and third-party 3D or map SDKs composite through
host-owned textures, `render_slot`, or `Viewport`. This keeps their clipping,
transforms, hit testing, and paint order under Fret's control. The host owns
independent windows and transient native popups.

For a docked primary window, `dockspace::host::LogicalHost` owns tabs, splits, and
contained floats. `fret-host` retains one content surface per pane and composites
visible panes, chrome, popups, and drag feedback in dockspace paint order. The same
committed placement drives pane input and window accessibility. [Docking contract](contracts.md#contract-3-unified-input-cues-semantics--dock-host-fret-core-fret-a11y-fret-host)

## Retained State, Interaction, and Verification

- **Styling and themes.** Typed `tokens` and `theme ... for` feed pure-static
  `skin` declarations. A `when` pseudo-state predicate reads one node in `O(1)`.
  `@visual_from` projects selected read-only states onto that node. A component
  exposes styling through `as export part name: Skin<...>` and grants caller
  properties through `...root: Props<...>`. Lexical `@theme` uses `ThemeScopePool`
  with `0 B/node` overhead. Paint-only changes update scope state and affected
  payloads. Layout and metrics changes refresh marked lexical descendants.
  [Skin ADR](adr/0004-single-node-cascade.md) | [Theme ADR](adr/0007-lexical-themes.md)
- **Data and privacy.** `DataStore` settles declared dependency edges and the
  host settles domain actions. The two-level firewall treats `Secret<T>` as an
  opaque outer envelope and `ContainsSecret(τ)` as public outer structure with
  tainted fields. The compiler and loader check information flow before attachment.
  Secret text uses proven extrinsic width, constant height, and dual-axis clipping.
  [Reactive-state ADR](adr/0006-reactive-state.md) | [Privacy rules](fret-language-spec.md#33-zero-trust-dual-red-team-defenses-two-level-secret-information-flow-lattice--generic-monomorphization-audit--e412-anti-escalation--e507-mod-envelope)
- **Controls and lifecycle.** Headless controllers own interaction, focus,
  write eligibility, receipts, and semantics. Their skins supply visual structure.
  Required ports use `<=>` and optional forwarding uses `<=>?`. A compatible
  reload applies the `Survivor Map` in place and preserves eligible focus,
  drafts, scroll, IME preedit, and motion. Retired nodes leave input and
  accessibility immediately and can retain bounded exit paint. Virtualized
  pools preserve business keys independently of reused slots.
  [Reload ADR](adr/0005-keyed-reconciliation.md) | [Control ADR](adr/0012-skin-agnostic-controls.md) | [Lifecycle ADR](adr/0013-retained-lifecycle.md) | [Virtualization ADR](adr/0014-keyed-virtualization.md)
- **Input and commands.** Retained ownership governs pointer capture, 3D picking,
  IME key ownership, and per-seat focus. `ScopeTree` owns opening generations
  and focus, modal, dismissal, and command ancestry. `LayerStack` owns paint
  order and placement geometry. A geometry update preserves the opening.
  Deferred work checks its issuer's credential in the owning `TreeId`.
  Opt-in `RoutingTrace` records decisions such as zero-overflow scroll chaining.
  [Routing and credential lifetimes](adr/0018-unified-input-routing.md#credential-lifetimes) | [Scoped commands](adr/0019-scoped-commands.md)

The boundary checker enforces safe Rust, dependency direction, minimal embedding
and LSP dependency closures, the Taffy boundary, and `BUILTIN_WGSL_MANIFEST`.
The root, kits, and fuzz workspaces keep `chrono` out of their dependency graphs.
Control verification covers interaction across independent skins (L1), incremental
updates applied to a live AccessKit consumer tree (L2), and shrinkable `UiOp` or
family-specific sequences checked against stateful invariants (L3). The stateful
harness uses `ddmin` to shrink replays while preserving their failure signature.
[Boundary checker](../tools/check_boundaries.py) | [Verification](testing.md)
