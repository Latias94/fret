# Fret Implementation Plans

This is Fret's canonical execution index. It owns plan status and dependency order. The plans
define engineering scope and acceptance, the [ADRs](../adr/README.md) own architectural decisions,
the [component craft standards](../component-craft-standards.md) own UI behavior/default benchmarks
and the per-component sign-off tracker, and the [roadmap](../roadmap.md) groups future work.

## Dependency DAG & Parallelism Map

```mermaid
flowchart TD
  P01["01 Render, Text & URIs<br/>(Serial)"] --> P02["02 Layout, Scroll, Input & Scoped Commands<br/>(Serial)"]
  P02 --> P03["03 .fret Cascade, Color, Composition & Row Pool<br/>(Serial)"]
  P03 --> P04["04 Headless Base Protocol & Controls<br/>(Gate 04a -> Parallel 04b)"]
  P03 --> P08["08 Stylized 3D HUD Showcase<br/>(Parallel after 03)"]
  P04 --> P05["05 Studio Subsystems:<br/>Dock / Canvas / Inspector / DevTools<br/>(Parallel Tracks)"]
  P04 --> P06["06 Host, A11y, CLI, i18n & WASM Hardening<br/>(Parallel Track)"]
  P05 --> P07["07 App & Studio Design Systems<br/>(2 Parallel Tracks: App | Studio)"]
  P06 --> P07
  P01 --> P09["09 Optional Pure-CPU Backend & Damage Tracking<br/>(Parallel alongside 07)"]
  P07 --> P10["10 Retire fret-widgets & Unify BaseRuntime<br/>(Gate -> Parallel Caller Migration)"]
  P10 --> P11["11 DX, Grammar Polish, LSP, Open fret add & AI Loop<br/>(11a, then 11b, then 11c)"]
  P10 --> P12["12 State-Machine Hardening, Stateful Oracle Fuzzing & Cookbook<br/>(Parallel alongside 11)"]
  P11 --> P13["13 Kernel Projection & Presence, fret-base Exemplar & 6-Family Audits<br/>(Gate 13a -> 13b -> 6 Parallel Family Tracks)"]
  P12 --> P13
  P13 --> R0["DSL Clean-Slate Freeze Gate (Stage R0-R4)<br/>(@fret(1) Spec, Syntax, Runtime, Tooling, Registries)"]
  R0 --> P14["14 Component Library, Core Unification & Vertical Suites<br/>(14a -> 14a-hardening -> 14a-core -> 14-motion | 14b | 14c | 14d | 14e)"]
  P14 --> P15["15 Embedded 3D Engine & Game Runtime Production Depth<br/>(Parallel 15a | 15b | 15c; 15c consumes 16b 100k A11y)"]
  P14 --> P16["16 Deterministic Driver (fret drive), Pro Input & Cross-OS Benchmarks<br/>(Parallel 16a | 16b | 16c)"]
  P14 --> P17["17 fret-host Modularity, Native OS Multiview & Mobile Ergonomics<br/>(17a after 14a-core -> 17b | 17c)"]
  P14 --> P18
  P15 --> P18["18 Full-Stack Adversarial Cross-Audit, Blind Spots & Fearless Refactor Gate<br/>(Joins 14d, 14-motion, 15, 16, 17: Parallel 18a | 18b -> 18c)"]
  P16 --> P18
  P17 --> P18
  P18 --> P19["19 Public API Hardening, Typed Action Schemas & Downstream Bridges<br/>(Parallel 19a | 19b -> 19c)"]
```

## Plan Index (By Priority)

| # | Plan Document | Priority | Execution Mode | Status | Owning ADRs |
| --- | --- | --- | --- | --- | --- |
| **01** | [01-render-text-and-uri-foundation.md](./01-render-text-and-uri-foundation.md) | P0 | Serial | Done | ADR-0009, ADR-0016, ADR-0021, ADR-0022 |
| **02** | [02-layout-scroll-input-and-scoped-commands.md](./02-layout-scroll-input-and-scoped-commands.md) | P0 | Serial | Done | ADR-0015, ADR-0018, ADR-0019 |
| **03** | [03-fret-cascade-color-composition-and-row-pool.md](./03-fret-cascade-color-composition-and-row-pool.md) | P0 | Serial | Done | ADR-0003, ADR-0004, ADR-0005, ADR-0006, ADR-0007, ADR-0011, ADR-0014 |
| **04** | [04-headless-base-protocol-and-controls.md](./04-headless-base-protocol-and-controls.md) | P0 | Serial gate (`04a`), then Parallel (`04b`) | Done | ADR-0011, ADR-0012, ADR-0014 |
| **05** | [05-studio-subsystems-dock-canvas-inspector-devtools.md](./05-studio-subsystems-dock-canvas-inspector-devtools.md) | P1 | Parallel (3 independent crates after `04a`) | Done | ADR-0001, ADR-0002, ADR-0011, ADR-0017, ADR-0019 |
| **06** | [06-host-a11y-cli-i18n-and-wasm-hardening.md](./06-host-a11y-cli-i18n-and-wasm-hardening.md) | P1 | Parallel (independent track after `04a`) | Done | ADR-0001, ADR-0008, ADR-0009, ADR-0010, ADR-0017, ADR-0024 |
| **07** | [07-app-and-studio-design-systems.md](./07-app-and-studio-design-systems.md) | P1 | Parallel (2 disjoint tracks: App + Studio) | Done | ADR-0007, ADR-0012, ADR-0020, ADR-0025 |
| **08** | [08-stylized-3d-hud-showcase.md](./08-stylized-3d-hud-showcase.md) | P2 | Parallel (can start right after `03`) | Done | ADR-0018, ADR-0020, ADR-0022 |
| **09** | [09-cpu-software-renderer-backend.md](./09-cpu-software-renderer-backend.md) | P2 | Parallel (independent backend alongside `07`) | Done | ADR-0001, ADR-0021, ADR-0023 |
| **10** | [10-retire-fret-widgets-and-unify-base.md](./10-retire-fret-widgets-and-unify-base.md) | P0 | Serial gate, then Parallel caller migration | Done | ADR-0002, ADR-0012, ADR-0014 |
| **11** | [11-dx-lsp-ai-loop-open-registry-and-narrative.md](./11-dx-lsp-ai-loop-open-registry-and-narrative.md) | P1 | `11a` → `11b` → `11c` | Done | ADR-0003, ADR-0005, ADR-0010, ADR-0024, ADR-0025 |
| **12** | [12-state-machine-hardening-fuzzing-and-escape-hatch-cookbook.md](./12-state-machine-hardening-fuzzing-and-escape-hatch-cookbook.md) | P1 | `12a` → `12b`, alongside Plan 11 | Done | ADR-0001, ADR-0005, ADR-0011, ADR-0013, ADR-0014, ADR-0017, ADR-0018, ADR-0022 |
| **13** | [13-kernel-projection-presence-base-exemplar-and-family-audits.md](./13-kernel-projection-presence-base-exemplar-and-family-audits.md) | P1 | `13a` → `13b` → 6 parallel family audits (`13c`) | Done | ADR-0004, ADR-0006, ADR-0011, ADR-0012, ADR-0013, ADR-0014, ADR-0018, ADR-0019 |
| **14** | [14-component-library-expansion-vertical-suites-catalog-and-dx.md](./14-component-library-expansion-vertical-suites-catalog-and-dx.md) | P1 | `14a` → `14a-hardening` → `14a-core` → Parallel (`14-motion` \| `14b` \| `14c` \| `14d` \| `14e`) | In Progress | ADR-0001, ADR-0002, ADR-0007, ADR-0011, ADR-0012, ADR-0014, ADR-0018, ADR-0019, ADR-0020, ADR-0024, ADR-0025 |
| **15** | [15-embedded-3d-engine-and-game-runtime-production-depth.md](./15-embedded-3d-engine-and-game-runtime-production-depth.md) | P1 | Parallel (`15a` \| `15b` \| `15c`) | Planned | ADR-0001, ADR-0009, ADR-0016, ADR-0018, ADR-0022, ADR-0023 |
| **16** | [16-deterministic-driver-pro-input-and-cross-platform-benchmarks.md](./16-deterministic-driver-pro-input-and-cross-platform-benchmarks.md) | P1 | Parallel (`16a` \| `16b` \| `16c`) | Planned | ADR-0014, ADR-0017, ADR-0018, ADR-0023, ADR-0024 |
| **17** | [17-fret-host-modularity-native-multiview-and-mobile-ergonomics.md](./17-fret-host-modularity-native-multiview-and-mobile-ergonomics.md) | P2 | `17a` → (`17b` \| `17c`) | Planned | ADR-0001, ADR-0002, ADR-0018, ADR-0021 |
| **18** | [18-adversarial-cross-audit-blind-spots-and-fearless-refactor.md](./18-adversarial-cross-audit-blind-spots-and-fearless-refactor.md) | P0 Gate | Parallel (`18a` \| `18b`) → `18c` | Planned | All ADRs |
| **19** | [19-api-hardening-typed-actions-and-downstream-ecosystem-bridges.md](./19-api-hardening-typed-actions-and-downstream-ecosystem-bridges.md) | P1 | Parallel (`19a` \| `19b`) → `19c` | Planned | ADR-0001, ADR-0002, ADR-0003, ADR-0006, ADR-0011, ADR-0021, ADR-0024 |

### Active sub-tracks

- **Plan 11 (Done).** `11a` Grammar, row templates, and bindgen (Done) → `11b` CLI, AI workflow,
  starter, and benchmarks (Done) → `11c` `fret-lsp` (Done).
- **Plan 12 (Done).** `12a` Kernel, GPU, and host hardening plus the cookbook (Done) → `12b` Stateful
  oracle fuzzer and dual-tier goldens (Done).
- **Plan 13 (Done).** `13a` Kernel projection, unified Presence, LayerStack graph & multimodal normalization (Done) → `13b` `fret-base` canonical exemplar & public authoring seam (Done) → `13c` 6 parallel family reference audits & official skin convergence (Done).
- **Clean-Slate `@fret(1)` DSL Freeze Gate (Done).** Stage R0 authoritative spec (`docs/fret-language-spec.md`) + 3-lane adversarial red-team audit (Done) -> Stage R0.5 spec closure (built-in `row`/`col`/`grid`/`spacer`, explicit `for item, idx`, single-payload `export enum`, 1D/2D `@virtual`, module-private `@style-facts`/`@fact`, closed `TagDescriptor` `schema: 1`, and LL(2) lexer/parser hardening) -> Stage R1 (`fret-syntax`) -> Stage R2 (`fret-data`/`fret-core`/`fret-base`/`fret-wgpu` unified linked type graph, single `on` route table, Phase A commit & W3C overscroll fix) -> Stage R3 (zero-legacy KDL deletion, `fret-lsp`/`fret-bindgen`/`fret-tooling` cutover) -> Stage R4 (all registries/stories rewritten to `@fret(1)`, docs/ADRs/skill synced, full Metal GPU golden & packaged-crate verification).
- **Plan 14 (In Progress).**
  - `14a` (In Progress / Foundation Merged): Retire `fret-dock` for `dockspace` + `kits/fret-dockspace`, Studio pillars hardening, quick-win registry additions, HUD recipes, single-source stories & canonical `fret-lock.json`.
  - `14a-hardening` (**Done @ `033b912`**): Unified renderer typography/`rem` foundation, Studio Modern Precision Workbench visual calibration, unified headless QA Oracle + zero-warning static lints across all 111 official App & Studio `.fret` files, W3C overscroll/trackpad latching, Windows 1 MiB stack compliance, and the full 13-order per-component 3-way craft crusade + Pass-2 & confirmation closure ([Component Craft Standards](../component-craft-standards.md)).
  - **`14a-core` (Next — Core Mechanism Unification Gate)**: 5-wave zero-conflict fearless unification over Fret's existing spines — sparse `OccupantEpoch` (implicit first-occupant value, storing new epochs only for recycled/rebound slots to stay within the `8.35 MB` 10k-node pre-layout heap gate) + `retire_occupant` with explicit per-credential invalidation domains, 4-stage unidirectional frame pipeline (supporting synchronous pre-arbitration input geometry refresh, Phase A/B atomic local/intent publication strictly *before* Host `TransactionSink` side effects, and bounded decision-site `FrameDiagnosticSink` delivery), `GestureArena` (absorbing `TransferDrag` & deleting Core's standalone `Option<DragSession>` single slot and `begin_drag` slop/`Box`/`Arc` allocs) + `ScrollSession` (preserving device/sequence identity end-to-end across Host/dock/world/Core), `SelectionCore` + `CollectionTopology`/`NavDelegate` + sticky-aware `VirtualFocus`, unified `EditProposal` (single port/row/occupant writer resolution, Host Begin-baseline capture, deleting `ControlledOverlay` bool glue and bypasses), independent `TextDocument`/`DocRevision` (preserving `CommitPolicy::Session`), sparse SoA `ScopeTree` + single typed routing verdict + per-hop native popup credentials, cross-mount publication/part isolation, `Sensitivity::Secret` editor-bound `SubmitGrant`, `@container` independent-axis proof, 2 MiB debug-stack blockers, and a mandatory post-Wave-4 Dead-Code & Spine-Coherence Audit before releasing interactive downstream consumers.
  - **`14-motion` (Planned — Parallel post-`14a-core` Wave 2/3)**: Per-surface generational `WakeRegistry` (tree-level ticks, earliest deadline merge, structural `motion_busy`) and velocity-preserving paint-only FLIP (`0` Taffy relayouts, `> 8` concurrent items with `0` heap allocs, `Tabs` two-edge paint indicator, handoff to `14b` Toast deferred reflow).
  - **Consumer-level release into `14b` \| `14c` \| `14d` \| `14e`**: Non-blocking tracks (civil-date arithmetic & theme tooling in `14b`, graph/timeline pure geometry & models in `14c`, CST `fret diff`/`upgrade` & non-sink AI tooling in `14d`, static HUD recipes & tokens in `14e`) can proceed immediately; interactive controls/kits release cleanly after the `14a-core` Wave 4 coherence audit, with `14d`, `14-motion`, and the `14c + 14e` combined HUD+Graph convergence gate joining Plan 18 alongside `15`–`17`.

## Shared Non-Negotiable Invariants (Every Plan)

1. **Hostless layering**: Hostless crates never depend on `wgpu`, `winit`, `accesskit`, OS windowing SDKs, or any game engine; every new workspace crate registers its allowed/forbidden dependency edges in `tools/check_boundaries.py`.
2. **Shader & safety discipline**: Built-in `.wgsl` modules in `crates/fret-wgpu` are modularized cleanly by responsibility (no arbitrary shader-count cap; build-time `.wesl` compiling to standard WGSL supported) and registered in `BUILTIN_WGSL_MANIFEST` (`tools/check_boundaries.py`, ADR-0002 / ADR-0022: lazy optional pipelines, universal primitives only); `unsafe_code = "forbid"` workspace-wide, zero UI/RSX proc-macros in runtime crates.
3. **Binary, memory & steady-frame budgets**: `size_of::<DrawCmd>() <= 64`, `size_of::<NodeKind>() <= 48`, `GpuClip == 112 B`, `QuadInstance <= 64 B`, `GlyphInstance <= 48 B`, `authored_tree_heap <= 8.35 MB` pre-layout / `<= 8.60 MB` post-layout, warmed `B1` (`0` allocs, `<= 2` draws), warmed `B3` (`0` allocs).
4. **Deterministic clocks & WASM readiness**: Zero `Instant::now()`, `SystemTime::now()`, or `std::fs` in hostless or GPU crates; all hostless + `fret-wgpu` crates compile for `wasm32-unknown-unknown`.
5. **Mandatory verification before committing locally on `main`**:
   - `cargo fmt --all -- --check`
   - `cargo test --workspace` (plus host GPU `pixel_tests`, `headless`, `kits`, and `registry-goldens` where touched)
   - `cargo clippy --workspace --all-targets -- -D warnings`
   - `python3 tools/check_boundaries.py`
