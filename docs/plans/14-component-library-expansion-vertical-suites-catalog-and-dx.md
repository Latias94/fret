# Plan 14: Component Library Expansion, Vertical Studio Suites, Interactive Catalog & Skin DX

- **Priority**: P1. Builds on Plan 13 (`13a`/`13b`/`13c`) and the `fret-canvas` feathered stroke/path/hit-test foundation.
- **Status**: Ready ([execution index](README.md#active-sub-tracks))
- **Owning ADRs**: [ADR-0001](../adr/0001-hostless-topology-and-budgets.md), [ADR-0004](../adr/0004-drawlist-and-lean-wgpu-pipeline.md), [ADR-0008](../adr/0008-theming-i18n-assets-and-sandbox.md), [ADR-0009](../adr/0009-extension-boundaries-testing-macros-and-ecosystem.md), [ADR-0010](../adr/0010-performance-registries-and-non-goals.md), [ADR-0011](../adr/0011-design-system-ui-state-and-composability.md), [ADR-0013](../adr/0013-modular-layering-skin-agnostic-contracts-and-portable-core.md), [ADR-0016](../adr/0016-cross-boundary-tooling-ai-loop-and-open-registries.md), [ADR-0017](../adr/0017-retained-sync-invariants-lifecycle-primitives-and-stateful-verification.md)
- **Crates & Paths**: `crates/fret-base`, `crates/fret-canvas`, `crates/fret-inspector`, `crates/fret-devtools`, `crates/fret-host`, `crates/fret-dock` (retired), `kits/fret-dockspace` (new), `kits/fret-datetime` (new), `kits/fret-graph` (new), `kits/fret-timeline` (new), `kits/fret-grid`, `kits/fret-cli`, `kits/fret-tooling`, `kits/fret-lsp`, `kits/fret-test`, `registries/fret-ui-{app,studio,icons}`, `registries/recipes/`, `tools/check_boundaries.py`

---

## Goal

Expand Fret's component library, professional Studio tool suites, Game HUD wireframe recipes, interactive catalog, and theme/upgrade DX **without bloating the hostless core or compromising compile-time hygiene**. Placement is governed strictly by architectural responsibility, dependency cost, and L1–L3 quality gates (ADR-0013), with zero arbitrary numeric quotas (Goodhart's Law).

---

## 1. Four-Tier Ownership & Dependency Decision Tree

Apply these rules in order before placing any new UI capability (a single product workflow may span layers, e.g., a `.fret` wireframe recipe + a `kits/` interaction shell + a host domain evaluator):

| Decision Question | Target Tier | Allowed Dependencies & Rules | Examples |
| --- | --- | --- | --- |
| **1. Pure part wiring, layout composition, tokens, or copyable wireframe starter?** | `registries/` & `registries/recipes/` | Pure `.fret` assets + `fret-base` / kit tags; zero Rust dependencies; installable via `fret add` (`copy` or `import`). | `@fret-ui/app`, `@fret-ui/studio`, `@fret-ui/icons`, `registries/recipes/hud/*` |
| **2. Requires an engine SDK, native OS toolchain, heavy domain dependency, or independent upstream release cadence?** | External official/community repo | Depends strictly downward on published Fret public APIs; never enters Fret's core or `kits/` dependency graph. | `fret-bevy`, full non-Gregorian calendars & TZDB, rich-text CRDT / code AST / IDE engines, statistical charts, DAG/shader/animation evaluators, game-specific art/audio packs |
| **3. Framework-wide interaction, focus, IME, overlay, virtualization, or accessibility invariant shared across verticals?** | Root `crates/` (`fret-core`, `fret-data`, `fret-base`, `fret-canvas`, `fret-inspector`, `fret-devtools`) | Strictly hostless, `#![forbid(unsafe_code)]`, zero ambient clocks/`std::fs`, `wasm32-unknown-unknown` clean, direct external deps explicitly allowlisted in `tools/check_boundaries.py`. | `Combobox` multi-select, narrow `PinInput/OTP`, `fret-canvas` paths/meshes |
| **4. Optional, portable, specialized interaction shell or third-party-engine UI bridge built cleanly over Fret's public seams?** | Companion `kits/` workspace | Hostless (`wasm32` clean unless CLI/LSP), owns view projection & transient gesture state only; host or specialized external engine owns domain data, validation, Undo, and execution. | `fret-dockspace`, `fret-table`, `fret-grid`, `fret-datetime`, `fret-graph`, `fret-timeline` |

### Date & Time Dependency Policy (Strictly `jiff`, Never `chrono`)
- `crates/fret-core`, `crates/fret-data`, and `crates/fret-base` remain **100% free of date/time libraries** and ambient OS clocks.
- When date/calendar arithmetic is needed in the optional `kits/fret-datetime` kit, use **`jiff`** (actively maintained modern Rust datetime library) with **`default-features = false`** (alloc/civil-date arithmetic only: `jiff::civil::{Date, Time, DateTime}`), **zero ambient system-clock calls, zero OS timezone probing**, and full `wasm32-unknown-unknown` compatibility.
- **`chrono` is explicitly forbidden** across Fret workspaces (`tools/check_boundaries.py`) due to maintenance status and legacy API surface.
- Full timezone databases (TZDB/DST transition policies) and non-Gregorian calendar systems (Hijri, Persian, Hebrew, etc.) stay outside `kits/fret-datetime` in external adapters or host domain logic.

### Anti-Drift & Dependency Guardrails
- **Minimal-host transitive dependency gate**: Extend `tools/check_boundaries.py` to inspect resolved `normal` + `build` dependency graphs for minimal embedded host crates (complementing direct-edge checks) and explicitly reject `chrono` and forbidden engine/windowing crates.
- **Single canonical lockfile**: Standardize on `fret-lock.json` across `fret-cli` and `fret-lsp` (removing lock-filename divergence).
- **Zero-bypass skin verification**: Parameterize `FretTester` L1–L2 input/semantics replay across official App, Studio, HUD recipes, and independent minimal test skins.

---

## 2. Complete Component, Vertical Suite & DX Catalog

| Component / Suite | Tier & Path | Dependencies | Primary `repo-ref/` References | Core Implementation Seam & Host Boundary |
| --- | --- | --- | --- | --- |
| **Retire `crates/fret-dock` + Direct `dockspace` Adoption & Studio Pillars Hardening** (remove `crates/fret-dock`, add hostless `kits/fret-dockspace` over `dockspace = "0.2.1"`, wire `fret-host` directly to `dockspace` on stock `winit`, `Inspector` multi-select color baseline, `DevTools` Pick & A11y) | `crates/fret-dock` (deleted), `kits/fret-dockspace` (new), `crates/fret-host`, `crates/fret-devtools`, `registries/fret-ui-studio` | `dockspace = "0.2.1"` (`slotmap` + `thiserror`, optional `motion`/`serde` — zero windowing/GPU deps, `#![forbid(unsafe_code)]`, `wasm32` clean) | `dockspace` (`0.2.1` `host::LogicalHost`, `host::native`, `SurfaceDisplayList`, `SurfaceProgramVisitor`), `godot` (`multi_node_edit.cpp`), `zed` (`pane.rs`, `window.rs`) | Completely retire `crates/fret-dock`; build thin hostless `kits/fret-dockspace` (mirroring `egui_dockspace`) bridging `dockspace`'s `SurfaceDisplayList`/`SurfaceProgramVisitor` + `TextSystem` tab widths + per-pane clipped `UiSurface`/input routing; wire `fret-host` directly to `dockspace` on stock upstream `winit 0.30` (multi-pane rendering, contained floating, cancellable Escape tear-off, fail-closed `PointerClearance::Unknown` where stock `winit` lacks native occlusion/passthrough — deferring deep OS native-multiview seams to Roadmap); freeze Inspector color `Begin` baselines; wire DevTools Pick & live `SemanticsProjection` with zero closed-panel cost. |
| **App `.fret` Quick-Wins** (`FileDropzone`, `Stepper`, paginated `Carousel`, fixed-depth multi-level `Submenu`) | `registries/fret-ui-app` | Zero Rust deps | `coss-ui`, `ui` (shadcn), `base-ui` (`MenuSubmenuTrigger`) | Compose over existing `drop-kinds=external-files` + `DRAG_OVER`, button/tabs semantics, and `Menu` `entry`/`trigger`/`content` parts; host owns file validation/upload & step gating. |
| **Studio `.fret` Wiring** (Workbench `Enum` editor, unified `TreeOutliner` guides & drop zones, `ColorPicker` eyedropper + linear-RGBA swatches) | `registries/fret-ui-studio`, `crates/fret-inspector` | Existing workspace deps only | `godot` (`editor_properties.cpp`, `color_picker.cpp`, `scene_tree_editor.cpp`), `zed` (`outline_panel.rs`), `gpui-component` | Bind projected enum `options` to `Select` (handling Mixed/read-only); share `IndentGuides` & drop-zone styling between `TreeOutliner` and Workbench; store swatches in linear RGBA (preserving HDR) and wire existing eyedropper request/receipt seam. |
| **Game HUD Wireframe Recipes** (`Hotbar`, `RadialWheel`, `DialogBox`, `QuestTracker`) | `registries/recipes/hud/` | Zero Rust deps | `examples/phantom_hud.fret`, `bevy` (`game_menu.rs`, `directional_navigation.rs`), `godot` | Unstyled wireframe `.fret` templates with per-seat focus, gamepad/pointer parity, `UiCue` hooks, and reduced-motion modes; game supplies art, atlases, cooldown clocks, dialogue branching, and quest state. |
| **MultiSelect `Combobox` / `TagInput`** | `crates/fret-base` + `registries/fret-ui-{app,studio}` | Existing `fret-base` deps only | `base-ui` (`combobox/root`, `combobox/input`), `coss-ui` (`combobox.tsx`) | Extend `Combobox` with multi-value selection keys independent of query draft, chip roving/backspace delete, and shared option states; caller owns free-tag creation, dedup, and normalization. |
| **Narrow `PinInput` / `OTP`** | `crates/fret-base` + `registries/fret-ui-app` | Existing `fret-base` deps only | `base-ui` (`OTPFieldInput`), `ui` (`input-otp.tsx`) | Single logical text edit value (preserving IME, paste, selection, `max_length`) projected to visual character slots + completion action; host owns auth/resend/autofill. |
| **`InventoryGrid` Recipe & Inspector Favorites** | `kits/fret-grid`, `registries/recipes/hud/`, `crates/fret-inspector`, `registries/fret-ui-studio` | Existing kit/crate deps only | `kits/fret-grid`, `bevy` (`ui_drag_and_drop.rs`), `godot` (`editor_inspector.cpp`) | `InventoryGrid` wires keyed virtual grid slots, gamepad pick/place/cancel, and drag preview (host arbitrates stacking/equip rules); Inspector favorites re-project host-persisted `(schema, field_path)` lists through existing edit/permission pipelines. |
| **Gregorian `Calendar`, `DatePicker`, `TimePicker`** | `kits/fret-datetime` (new) + `registries/fret-ui-app` | `fret-core`, `fret-data`, `fret-base`, `fret-render`, **`jiff` (`default-features = false`)** | `react-day-picker`, `coss-ui` (`date-picker`, `p-calendar-25`), `ui` (`calendar-example`), `egui_extras` (`jiff`) | Hostless Gregorian month grid, 2D keyboard navigation, disabled dates, single/range selection, and civil `Date`/`Time` formatting hooks; `DatePicker` composes `Popover` + Calendar; `TimePicker` composes `Field` + segmented/autocomplete time input. |
| **Node Graph & State Machine Shell (`kits/fret-graph`)** | `kits/fret-graph` (new) + `registries/fret-ui-studio` | `fret-core`, `fret-data`, `fret-base`, `fret-canvas`, `fret-render` | `xyflow`, `egui-snarl`, `godot` (`graph_edit.cpp`, `animation_state_machine_editor.cpp`) | Verified against **two real hosts (Animation State Machine + Shader Graph)**: consumes keyed nodes/ports/edges; owns `ViewPanner` transform, feathered `StrokeMesh` wires, `hit_test_cubic`, marquee/lasso multi-select, multi-node drag, port snap/preview/cancel, edge auto-pan, groups, minimap, and transactional `UiAction` intents. Host owns port compatibility, cycle rules, DAG/shader/state-machine execution, and Undo. |
| **Timeline, DopeSheet & CurveEditor (`kits/fret-timeline`)** | `kits/fret-timeline` (new) + `registries/fret-ui-studio` | `fret-core`, `fret-data`, `fret-base`, `fret-canvas`, `fret-render` | `godot` (`animation_track_editor.cpp`, `animation_bezier_editor.cpp`), `crates/fret-canvas` (`BezierCurve`) | Shared time-axis transform, ruler/ticks, playhead scrub, virtualized `TrackId`/`KeyId` rows, multi-key marquee/drag/snap, single-gesture transactions, and synchronized `CurveEditor`. Host owns playback clock, interpolation evaluation, and Undo. |
| **Single-Source Interactive Component Catalog & Browser Playground** | `registries/stories/`, `crates/fret-host/examples/gallery*`, `kits/fret-tooling`, `kits/fret-cli` | Existing deps (`BrowserPresenter::Auto` WebGPU + `fret-cpu` Canvas2D) | `gpui-component` (`story/gallery`, `story-web`), `ui` (`shadcn`), `coss-ui` | Split `gallery.fret` into standalone runnable `.fret` story files — ONE source of truth driving native Gallery, WebGPU/Canvas2D Browser Playground, `fret docs`, LSP, and copyable install/code snippets. |
| **Brand Theme Scaffold, Contrast Gate & L1–L2 Skin Verifier** | `kits/fret-cli`, `kits/fret-tooling`, `kits/fret-test` | Existing deps | `tailwindcss`, `loopui`, `base-ui` | `fret theme init` (36 semantic tokens + Light/Dark/HC + density/radius starter); `fret tokens check` (alpha-composited WCAG AA/HC gate + optional APCA `Lc` advice); `fret skin check <entry> --suite l1-l2` (runs dual-skin `FretTester` L1–L2 conformance). |
| **Transactional `fret diff` & `fret upgrade`** | `kits/fret-cli`, `kits/fret-tooling` | Existing deps | `ui` (`shadcn` `add --diff` / `dry-run.ts`) | Store SHA-addressed install projection snapshots alongside `fret-lock.json`; `fret diff <recipe> --to <ref>` (read-only 3-way preview); `fret upgrade --plan` / `--apply <plan-id>` / `--rollback <receipt>` (KDL span-preserving 3-way merge for Copy mode; atomic immutable snapshot swap for Import mode). |

---

## 3. Execution Tracks (Dependency-Ordered & Parallelizable)

### Track `14a` — Retire `fret-dock` for `dockspace`, Studio Pillars Hardening, Quick-Win Registries, HUD Recipes & Single-Source Gallery
- **Scope**: Completely delete `crates/fret-dock` (and remove it from workspace/boundaries/docs); create thin hostless `kits/fret-dockspace` over `dockspace = "0.2.1"` (re-exporting `dockspace`, bridging `SurfaceDisplayList`/`SurfaceProgramVisitor`, `TextSystem` tab measurement, and per-pane clipped `UiSurface`/input routing for embedded engines and Studio apps alike); wire `crates/fret-host` directly to `dockspace` on stock upstream `winit 0.30` (multi-pane rendering/input, contained floating, cancellable Escape tear-off, IME handoff, fail-closed `PointerClearance::Unknown` when stock `winit` cannot prove occlusion — deferring OS-forked native-multiview plumbing to Roadmap); fix remaining Studio P1s (Inspector multi-select color baseline, DevTools Pick + `SemanticsProjection` A11y details + zero closed-panel cost); App `.fret` (`FileDropzone`, `Stepper`, paginated `Carousel`, fixed-depth submenus); Studio `.fret` (enum editor, unified `TreeOutliner` guides/drop zones, `ColorPicker` eyedropper + linear swatches); `registries/recipes/hud/` (`Hotbar`, `RadialWheel`, `DialogBox`, `QuestTracker`); single-source standalone `.fret` stories powering Gallery + `fret docs`; canonical `fret-lock.json` unification + minimal-host transitive dep & `chrono`-ban checks in `tools/check_boundaries.py` (allowlisting `dockspace` in `kits/fret-dockspace` and `crates/fret-host`).
- **Parallelism**: Can start immediately after Plan 13 lands (split cleanly into disjoint `dockspace`/Studio-host track vs Registry/Stories/CLI track).

### Track `14b` — Base Extensions, `kits/fret-datetime` (`jiff`), Theme Scaffolding & L1–L2 Self-Check
- **Scope**: `fret-base` `Combobox` multi-select / `TagInput` + narrow `PinInput/OTP`; `InventoryGrid` wireframe recipe + Inspector attribute-path favorites; new hostless `kits/fret-datetime` (`jiff` civil-date only, zero ambient clock, `wasm32` clean) + App `DatePicker`/`TimePicker`; `fret theme init`, `fret tokens check` (WCAG AA/HC + optional APCA `Lc`), and `fret skin check <entry> --suite l1-l2`.
- **Parallelism**: `kits/fret-datetime`, `fret-base` extensions, and `fret-cli` theme/skin DX have clean module boundaries and can run in parallel after `14a`.

### Track `14c` — Professional Studio Vertical Suites (`kits/fret-graph` & `kits/fret-timeline`)
- **Scope**: Build `kits/fret-graph` directly over `fret-canvas` (`StrokeMesh`, `PathBuilder`, `hit_test_cubic`, `ViewPanner::visible_data_rect`, `SelectionRect`/`SelectionLasso`) and validate with TWO real host fixtures (Animation State Machine + Shader Graph, including 1,000-wire 60fps stress & Metal GPU verification); build `kits/fret-timeline` (`DopeSheet` + synchronized `CurveEditor` over `BezierCurve` + virtualized tracks + single-gesture transactions).
- **Parallelism**: `kits/fret-graph` and `kits/fret-timeline` are 100% file-disjoint and can run in parallel alongside `14b` / `14d` once `fret-canvas` P0+P1 and Plan 13 are on `main`.

### Track `14d` — Browser Playground & Transactional `fret diff` / `fret upgrade`
- **Scope**: Thin WASM browser host over `BrowserPresenter::Auto` (WebGPU + automatic `fret-cpu` Canvas2D fallback) loading the exact standalone `.fret` stories from `14a` with deterministic action/semantic parity checks; SHA-addressed install projection snapshots + `fret diff` + `fret upgrade --plan/--apply/--rollback` (Copy 3-way KDL span merge + Import immutable directory swap).
- **Parallelism**: Independent of `14c`; starts cleanly after `14a` unifies single-source stories and `fret-lock.json`.

---

## 4. Explicit External-Ecosystem Firewall (Anti-Bloat Guardrails)

Keep the following permanently OUTSIDE `crates/` and `kits/` (support them strictly via Fret's host seams: `fret-canvas`, `CustomMaterial`/`RenderSlot`, `VirtualAxis`/`NodePool`, `ValuePort`, `UiAction`):
1. **`chrono`** (forbidden everywhere; use `jiff` civil dates only in optional `kits/fret-datetime`).
2. **Non-Gregorian calendar systems & TZDB/DST databases** (external datetime adapters / host).
3. **Rich-text document CRDTs, code-editor AST/lexers, and general IDE LSP clients** (external sub-application engines; Fret's own `fret-lsp` is solely a `.fret` authoring companion).
4. **Statistical charting engines & data-aggregation pipelines** (external crates over `fret-canvas` / `VelloLayer`).
5. **DAG evaluators, shader compilers, animation playback clocks, and ECS/scene document models** (host engine / external crates).
6. **Game-specific art packs, audio assets, and game-engine SDK bridges** (e.g., `fret-bevy` lives in a separate repository depending downward on Fret).

---

## 5. Mandatory Acceptance Criteria

- Every new `fret-base` primitive and official skin passes all applicable **L1–L3** tiers ([ADR-0013](../adr/0013-modular-layering-skin-agnostic-contracts-and-portable-core.md)): multimodal keyboard/gamepad/pointer interaction, live `accesskit_consumer::Tree` replay across two structurally independent skins, and shrinkable `UiOp` stateful stress tests.
- `kits/fret-datetime` builds with `jiff` (`default-features = false`), zero ambient clocks, zero `chrono`, and passes `wasm32-unknown-unknown` + keyboard/range/IME/AccessKit tests.
- `kits/fret-graph` passes dual-host integration tests (**Animation State Machine** + **Shader Graph**) proving identical coordinates across cards/wires/hit-testing, cancellable reconnects, single-transaction drags, and 1,000-wire zero-atlas-upload GPU rendering (`<= 8` draws).
- `kits/fret-timeline` passes virtualized track/key drag, snap, cancel, single-gesture Undo transaction, and synchronized `DopeSheet`/`CurveEditor` tests.
- Every catalog story has ONE executable `.fret` source of truth; `fret theme init` + `fret tokens check` + `fret skin check --suite l1-l2` pass on an independent brand skin; `fret diff` and `fret upgrade --plan/--apply/--rollback` pass fault-injection, conflict-preservation, and idempotency tests.
- All [shared plan checks](README.md#shared-non-negotiable-invariants-every-plan) (`fmt`, workspace + kits + fuzz tests, Metal GPU goldens, `clippy -D warnings`, `wasm32`, `tools/check_boundaries.py` with transitive minimal-host & `chrono` ban, and full `--locked` packaging smoke) pass 100%.
