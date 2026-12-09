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
  R0 --> P14["14 Component Library, Core Unification & Vertical Suites<br/>(14a..14e + 14-motion Done -> 14f @fret(1) Spec Closure)"]
  P14 --> P15["15 Embedded 3D Engine & Game Runtime Production Depth<br/>(Parallel 15a | 15b | 15c; 15c consumes 16b 100k A11y)"]
  P14 --> P16["16 Deterministic Driver (fret drive), Pro Input & Cross-OS Benchmarks<br/>(Parallel 16a | 16b | 16c)"]
  P14 --> P17["17 fret-host Modularity, Native OS Multiview & HUD Touch Ergonomics<br/>(17a Done -> 17b | 17c)"]
  P14 --> P18
  P15 --> P18["18 Full-Stack Adversarial Cross-Audit, Blind Spots & Fearless Refactor Gate<br/>(Joins 14d, 14-motion, 15, 16, 17: Parallel 18a | 18b -> 18c)"]
  P16 --> P18
  P17 --> P18
  P18 --> P19["19 Public API Hardening, Typed Action Schemas & Downstream Bridges<br/>(Parallel 19a | 19b -> 19c)"]
  P14 --> P20["20 Official Website & Live WASM Showcase (GitHub Pages)<br/>(Parallel alongside 15-17; zero kernel coupling)"]
  P14 --> P21["21 Component Extension Cookbook, Debug DX & Zero-Drift Doc Hygiene<br/>(Parallel 21a | 21b | 21c; bounded deliverables)"]
  P14 --> P22["22 Post-Freeze Kernel, Renderer, DataStore & Production Ratchets<br/>(Parallel 22a | 22b | 22c; zero-syntax ABI-preserving wins)"]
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
| **14** | [14-component-library-expansion-vertical-suites-catalog-and-dx.md](./14-component-library-expansion-vertical-suites-catalog-and-dx.md) | P1 | `14a`–`14e` + `14-motion` + `14f` (`@fret(1)` Spec Closure) | Done | ADR-0001, ADR-0002, ADR-0007, ADR-0011, ADR-0012, ADR-0014, ADR-0018, ADR-0019, ADR-0020, ADR-0024, ADR-0025 |
| **15** | [15-embedded-3d-engine-and-game-runtime-production-depth.md](./15-embedded-3d-engine-and-game-runtime-production-depth.md) | P1 | Parallel (`15a` \| `15b` \| `15c`) | Done | ADR-0001, ADR-0009, ADR-0016, ADR-0018, ADR-0022, ADR-0023 |
| **16** | [16-deterministic-driver-pro-input-and-cross-platform-benchmarks.md](./16-deterministic-driver-pro-input-and-cross-platform-benchmarks.md) | P1 | Parallel (`16a` \| `16b` \| `16c`) | Done | ADR-0014, ADR-0017, ADR-0018, ADR-0023, ADR-0024 |
| **17** | [17-fret-host-modularity-native-multiview-and-mobile-ergonomics.md](./17-fret-host-modularity-native-multiview-and-mobile-ergonomics.md) | P2 | `17a` (Done) → (`17b` \| `17c`) | Done | ADR-0001, ADR-0002, ADR-0018, ADR-0021 |
| **18** | [18-adversarial-cross-audit-blind-spots-and-fearless-refactor.md](./18-adversarial-cross-audit-blind-spots-and-fearless-refactor.md) | P0 Gate | Parallel (`18a` \| `18b`) → `18c` | Done | All ADRs |
| **19** | [19-api-hardening-typed-actions-and-downstream-ecosystem-bridges.md](./19-api-hardening-typed-actions-and-downstream-ecosystem-bridges.md) | P1 | Parallel (`19a` \| `19b`) → `19c` | Done | ADR-0001, ADR-0002, ADR-0003, ADR-0006, ADR-0011, ADR-0021, ADR-0024 |
| **20** | [20-official-site-and-live-wasm-showcase.md](./20-official-site-and-live-wasm-showcase.md) | P2 | Parallel (`site/` + `.github/workflows/pages.yml` + `wasm-demos`) | Done | ADR-0001, ADR-0021, ADR-0022 |
| **21** | [21-dx-extension-cookbook-and-doc-hygiene.md](./21-dx-extension-cookbook-and-doc-hygiene.md) | P2 | `21c` (Done) → (`21a` \| `21b`) | Done | ADR-0002, ADR-0012, ADR-0024, ADR-0025 |
| **22** | [22-post-freeze-kernel-renderer-and-production-ratchets.md](./22-post-freeze-kernel-renderer-and-production-ratchets.md) | P1 | Parallel (`22a` \| `22b` \| `22c`) | Done | ADR-0001, ADR-0006, ADR-0014, ADR-0021, ADR-0022, ADR-0023, ADR-0024 |

### Active sub-tracks

- **Plan 11 (Done).** `11a` Grammar, row templates, and bindgen (Done) → `11b` CLI, AI workflow,
  starter, and benchmarks (Done) → `11c` `fret-lsp` (Done).
- **Plan 12 (Done).** `12a` Kernel, GPU, and host hardening plus the cookbook (Done) → `12b` Stateful
  oracle fuzzer and dual-tier goldens (Done).
- **Plan 13 (Done).** `13a` Kernel projection, unified Presence, LayerStack graph & multimodal normalization (Done) → `13b` `fret-base` canonical exemplar & public authoring seam (Done) → `13c` 6 parallel family reference audits & official skin convergence (Done).
- **Clean-Slate `@fret(1)` DSL Freeze Gate (Done).** Stage R0 authoritative spec (`docs/fret-language-spec.md`) + 3-lane adversarial red-team audit (Done) -> Stage R0.5 spec closure (built-in `row`/`col`/`grid`/`spacer`, explicit `for item, idx`, single-payload `export enum`, 1D/2D `@virtual`, module-private `@style-facts`/`@fact`, closed `TagDescriptor` `schema: 1`, and LL(2) lexer/parser hardening) -> Stage R1 (`fret-syntax`) -> Stage R2 (`fret-data`/`fret-core`/`fret-base`/`fret-wgpu` unified linked type graph, single `on` route table, Phase A commit & W3C overscroll fix) -> Stage R3 (zero-legacy KDL deletion, `fret-lsp`/`fret-bindgen`/`fret-tooling` cutover) -> Stage R4 (all registries/stories rewritten to `@fret(1)`, docs/ADRs/skill synced, full Metal GPU golden & packaged-crate verification).
- **Plan 14 (Done).**
  - `14a`, `14a-hardening`, `14a-core` (W5-Core / W5-Spine / W5-Host + R1–R5 fearless spine refactor), `14-motion`, `14b`, `14c`, `14d`, `14e`, Wave 1A–1D component maturity, and **`14f` (`@fret(1)` Spec Closure & Wave 4 Freeze Cutover)** are **Done and merged to `main`**. All transitional `wave-4-cutover` acceptors are removed, native events are `snake_case`, enum cases are `PascalCase`, context/motion/theme references are nominal, `docs/fret-language-spec.md` is frozen, `skills/` are self-contained (`21c` Done), and `tools/check_docs.py` verifies all docs and skill references.
- **Plan 15 (Done — `15a`, `15b`, `15c`).**
  - `15a` & `15b` (**Done**): Zero-upload static UI 3D `editor --headless` gate (`ui_extractions=0`, `instance_upload_bytes=0`, `atlas_upload_bytes=0`) + ADR-0023 prepass layer cache, multi-surface shared-device fixture & `DrawList: Send` double-buffer test, HDR/WCG `sdr_white_scale`/`hdr_headroom` + Karis-weighted glare-safe `backdrop-blur` + Reverse-Z & `RenderSlot` × `backdrop-blur` contract docs, hybrid `EDT-SDF` `Texture2DArray` glyph atlas + per-frame CJK raster quota + `FrameStats` VRAM/pass counters + `SandboxRenderQuota`, `parley::InlineBox`/`RichToken`/`RichSpan` glossary links, `OverlayHostScope` + `WorldPointerRouter` depth occlusion, `AlphaMaskHitFilter`, `ClockDomain::{Real, Sim}`, `PointerVerdict` + `ExternalDropHandoff`, and production `asset://`/`rt://`/`ninepatch://` + LiveOps incremental manifests.
  - `15c` (**Done**): Hostless zero-dep modular WGSL/WESL shader composer (`import`, `@if`, prelude injection), `fret-canvas` GPU analytic SDF Bézier curve instances (`<= 48 B`) + `kits/fret-graph` `jellyflow 0.7.1` bridge + `< 0.35x` zero-relayout semantic LOD + `Underlay -> Retained Widgets -> Overlay` sandwich + `GraphLayoutSolver`, all 4 procedural stress benches (`phantom-stage`, `helios-breach`, `citadel-stash`, `pie-chaos`), and standalone `examples/egui-coexistence/` same-`RenderPass` crate.
- **Plan 16 (Done — `16a`, `16b`, `16c`).**
  - `16a` & `16b` (**Done**): Deterministic headless `fret-test` driver + golden tape recorder + page-level oracles, `fret-a11y` 100k-row virtual viewport + scheduler, pro-app input (`Pen`/`Stylus`, pointer/chord routing trace, variable-height rows in `fret-table`).
  - `16c` (**Done**): Cross-framework `benches/fret-bench` (`PageSwitchCold`, A11y zero-regression probe, `ScalarDirect` vs 2PC profile, `.fretb`-only compile/dep receipt, `gui-bench` 144Hz + `fret-hud-bench` 240Hz harnesses, empirical Apple M4 receipts in `RESULTS.md`, and real-display interactive verification checklist in `README.md`).
- **Plan 17 (Done — `17a`, `17b`, `17c`).**
  - `17a` (**Done @ `16ffbc23`**): Optional `backend-wgpu` feature, `PlatformWindowSeam` modular decomposition, `winit 0.31.0-beta.4`, `accesskit_xplat`, multi-MIME clipboard, and Airspace Firewall.
  - `17b` (**Done @ `ebec2dfb`**): 3-layer micro-shell (`driver_core`, `surface`, `shell`), `fonttide 0.2.0` / `AppHost` / `PresentGear`, `DeviceLost`/TDR recovery, `wgpu::MemoryHints::MemoryUsage`, and `kits/fret-dockspace` directly targeting **`dockspace 0.3.0`**.
  - `17c` (**Done @ `8c351b78`**): Extracted zero-`winit` `crates/fret-driver`, VRAM suspend/purge/rebuild & `WakeDemand::Parked` 0 FPS idle, `$(env.keyboard-inset-bottom)` / `$(env.pointer-coarse)` / `touch-action` / `input-mode` / `enter-key-hint` / `Stylus` / extended `HapticKind`, and `fret-web` browser IME/clipboard/lazy-ARIA guardrails.
- **Plan 18 (Done — `18a`, `18b`, `18c`).**
  - `18a` & `18b` (**Done**): Full-stack adversarial cross-audit across `fret-base`, all official skins, `kits/*`, `fret-core`, `fret-data`, `fret-wgpu`, `fret-cpu`, `fret-a11y`, `fret-driver`, and `fret-host` (`0` P0, `35` P1 confirmed across interaction/IME/overlays/virtualization/multi-tree/GPU/a11y/host + `Secret` firewall & `sandbox.rs` audit).
  - `18c` (**Done**): Primary-agent `sandbox.rs` monotonic tightening (`max_attribute_owners`, `gpu_surface`), metadata scan upper bound, and iterative `find()`, plus 3-way fearless refactor clearing every confirmed P1 and architectural debt item: `fret-data --no-default-features` zero-`fret-syntax` portable `.fretb` runtime, typed `Length::Calc`, iterative expansion/validation/blueprint walks, multi-tree shared `DataStore` + child-mount retirement, `LiveBlueprint::reload` & `SurfaceFrame::finish` parity, IME superseded-commit + `ModalTrap` + `resume_text_ime` closure, secondary-seat attribution across base/grid/table/dockspace, GPU/CPU `DstIn`/dashed/COLR/zero-alpha/CBDT/deferred-glyph/WorldSpace3D parity, native AccessKit 100ms scroll throttle & `WakeDemand::ContinuousFrame` redraw wake, shared GPU readback (`fret-wgpu::readback`) & SHA-256 deduplication (`fret-data::sha256_digest`), and expanded `fuzz` corpus (`21/21` in `< 1s`).
- **Plan 19 (Done — `19a`, `19b`, `19c`).**
  - `19a` (**Done**): Public API audit with 16 `compile_fail` boundary doctests, warning-free `fret-data --no-default-features` zero-`fret-syntax` verification, `host_slot { key: ... }` unification, canonical `author_type_name`, `MountProfile` trust profiles, `W138`/`W148`/`W149` ratchets, and CI real-GPU Metal goldens.
  - `19b` (**Done**): Typed `ActionWireEnvelope` (`NoPayload` / `Payload(Null)` / `Payload(value)` + exact `{"$u64": "..."}` wire encoding), zero-`syn` dual-mode `kits/fret-bindgen` (`build.rs` + checked-in `sync_fret_bindings`), separate `#[derive(UiViewModel)]` in `kits/fret-derive`, `kits/fret-lsp` typed action quick-fixes, and `15/15` zero-shot AI authoring eval corpus (`docs/ai-authoring-eval/`).
  - `19c` (**Done**): Isolated C99/C++20 `-Werror` `ffi/fret-ffi` (`FretRenderPacket` 4-slice ABI + 4 engine bridge references), `bridges/fret-bevy`, and `docs/downstream-integration-receipt.md`; upgraded workspace crates to crates.io `dockspace 0.3.0` / `dockspace_chrome 0.3.0` (`ViewportPlacement`, `UpdateSurfacePlacement`, `over_own_chrome`) and `jellyflow 0.8.0`.
- **Plan 20 (Done — Phases 1, 2 & 3).**
  - Official landing page, `/demos/` showcase hub, `/llms.txt` + `/llms-full.txt` AI endpoints, shared dual-backend (`WebGPU ⇄ Canvas2D`) WASM player, live 3D Embedded Sandbox, and all 3 Phase 2 flagship WASM demos (`/demos/{phantom-hud,studio,three-kingdoms}/`) built and verified via `site/build_site.py` + `site/verify_site.py`.
- **Plan 21 (Done — `21a`, `21b`, `21c`).**
  - `21a` (**Done**): 3-tier `docs/custom-controls-cookbook.md`, OKLCH semantic derivation, `fret tokens check` WCAG gate, `fret tokens import --from shadcn`, multi-mode Figma/Tokens Studio DTCG, and `fret icons import`.
  - `21b` (**Done**): Pre-Launch `@fret(1)` DSL Craft & CLI Ratchets, logical corner radii, zero-tech-debt sandbox accounting, `editors/tree-sitter-fret/`, Code-First Workbench (`fret-devtools` Auto-Mock/Chaos Bench, `LiteralOverrideTable` surgical CST writeback, observer-isolated `InspectorSession`), Top-20 diagnostic quick-fixes, Hardware-Cost LSP Inlay Hints, bidirectional `.fret` ⇄ Rust Go-to-Definition, and `fret init --template <app|studio|hud>`.
  - `21c` (**Done**): Zero-drift `tools/check_docs.py` & self-contained Agent Skills.
- **Plan 22 (Done — `22a`, `22b`, `22c`).**
  - `22a` (**Done @ `1324a3e3`**): Renderer hot-path wins (eliminate double `collect()`, planar transform/scissor batching, `BoundsTree` baseline collapse, Newton cubic solver, alpha-gated IGN dithering, low-VGPR `sdf_quad.wgsl::fs_simple` entry point, clip folding, hysteresis trimming, `527.78 B/node` `UiTree` SoA heap surgery), Taffy Layout efficiency & correctness package (`LayoutCache`, `reads_parent`, `measures_as_before`, broader relayout boundaries, flex/baseline fixes), auto-inset clipped focus rings, tabular-ASCII numeric cache, short-string dedup ring, and all 6 production issue ratchets.
  - `22b` (**Done**): Stratified rank-bitset topological `DataStore` sweep + unboxed native scalar columns + reusable `Fmt` slots + `StoreIngressQueue`/`WriteAttribution`, chunked/coalesced dirty-range GPU instance upload + `scroll_group_id` + overscan hysteresis + vertex clip degeneration, trusted scalar/layout drag direct-write fast path, mount-time `extern readonly` `pinned_constants` + DBE, closed POD `#[repr(C)]` Push-Constants + `.fret-index.json`, compact binary `.fretb` + `.fretsym` sidecar + patch-day schema negotiation + static ROM archetypes/cascade cache, and heterogeneous `VirtualRowPool` + latent-row focus reveal.
  - `22c` (**Done**): Parallel per-glyph modulation side-table (CPU + GPU parity) + paint-only `TextModifierRange` + `TextSpan` variations/features, real-time `Curve::Spring` + per-stop curves + 1D scrubbed keyframes + A/B `ValueSmoother`, `UiCue::subframe_offset_s` + `wheel_glide` + analytical fling snap projection + prepend anchor compensation + discardable `OverscanPrewarmBudget`, and compact tree-shakeable CLDR data pack (`kits/fret-fluent`, `kits/fret-datetime`).

## Shared Non-Negotiable Invariants (Every Plan)

1. **Hostless layering**: Hostless crates never depend on `wgpu`, `winit`, `accesskit`, OS windowing SDKs, or any game engine; every new workspace crate registers its allowed/forbidden dependency edges in `tools/check_boundaries.py`.
2. **Shader & safety discipline**: Built-in `.wgsl` modules in `crates/fret-wgpu` are modularized cleanly by responsibility (no arbitrary shader-count cap; build-time `.wesl` compiling to standard WGSL supported) and registered in `BUILTIN_WGSL_MANIFEST` (`tools/check_boundaries.py`, ADR-0002 / ADR-0022: lazy optional pipelines, universal primitives only); `unsafe_code = "forbid"` workspace-wide, zero UI/RSX proc-macros in runtime crates.
3. **Binary, memory & steady-frame budgets**: `size_of::<DrawCmd>() <= 64`, `size_of::<NodeKind>() <= 48`, `GpuClip == 112 B`, `QuadInstance <= 64 B`, `GlyphInstance <= 48 B`, `authored_tree_heap <= 8.35 MB` pre-layout / `<= 8.60 MB` post-layout, warmed `B1` (`0` allocs, `<= 2` draws), warmed `B3` (`0` allocs).
4. **Deterministic clocks & WASM readiness**: Zero `Instant::now()`, `SystemTime::now()`, or `std::fs` in hostless or GPU crates; all hostless + `fret-wgpu` crates compile for `wasm32-unknown-unknown`.
5. **Lean dependencies & Data-In / Data-Out discipline**: Prefer ultra-lean zero-bloat first-party headless crates (`dockspace`, `fonttide`, `jellyflow`) or small attributed pure-math kernels (~200 LOC) over pulling heavy transitive trees (`lyon`, `kurbo`, `syn` in runtime/bindgen, `rust-analyzer`, `insta` in core test harness); keep every subsystem boundary a pure callback-free data pipeline (`UiTree -> DrawList`, `fret-driver -> PlatformEffect[]`, `fret-canvas -> CurveInstance[]`, `fret-bindgen -> dirty_words`, `fret-ffi -> C99 POD slices`).
6. **Mandatory verification before committing locally on `main`**:
   - `cargo fmt --all -- --check`
   - `cargo test --workspace` (plus host GPU `pixel_tests`, `headless`, `kits`, and `registry-goldens` where touched)
   - `cargo clippy --workspace --all-targets -- -D warnings`
   - `python3 tools/check_boundaries.py`
