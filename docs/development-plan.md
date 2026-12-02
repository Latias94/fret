# Fret Development Plan (Index & Execution Protocol)

This document is the single execution index for **Fret**'s final pre-release foundation and craft refactor before tagging **`v0.2.0`**.
All previous milestones (`M2`–`W9` and `P1`–`P6`) are completed in git history and superseded by the audited final pre-`v0.2.0` master plan: [`docs/plan/v0.2.0-pre-release-ux-refactor.md`](./plan/v0.2.0-pre-release-ux-refactor.md), anchored by [ADR-0012](./adr/0012-foundation-contracts-overlays-and-local-actions.md).

Because **`v0.2.0` has NOT been released yet**, **full fearless breaking changes are authorized** across all workspace crates, `.fret` syntax/semantics, `fret-host`, `kits/`, and `registries/` with zero backwards-compatibility shims so permanent foundations are locked down cleanly.

---

## Execution Protocol

- **Trunk-based workflow**: Implement directly on `main` (no feature branches or worktrees unless requested).
- **One Phase per session (`F1`–`F6`)**: Read the active Phase in [`docs/plan/v0.2.0-pre-release-ux-refactor.md`](./plan/v0.2.0-pre-release-ux-refactor.md), [ADR-0012](./adr/0012-foundation-contracts-overlays-and-local-actions.md) + owning ADRs in `docs/adr/`, [`docs/contracts.md`](./contracts.md), [`docs/design-system.md`](./design-system.md), and [`AGENTS.md`](../AGENTS.md).
- **Non-negotiable invariants**: Unidirectional hostless crate layering (new focused workspace crates are welcome whenever a subsystem justifies isolation — register their boundaries in `tools/check_boundaries.py`), `unsafe_code = "forbid"`, zero core proc-macros, **`<= 5` built-in `.wgsl` files** in `crates/fret-wgpu/src/shaders/`, `DrawCmd <= 64 B`, `GpuClip == 112 B`, `QuadInstance <= 64 B`, `GlyphInstance <= 48 B`, `authored_tree_heap.rs <= 8.35 MB`, and Anti-HTML/CSS firewall (single-node selectors only, zero ancestor/descendant/sibling combinators, zero CSS cascade).
- Before committing each phase locally on `main` (do NOT push), run all mandatory gates in [`docs/plan/v0.2.0-pre-release-ux-refactor.md`](./plan/v0.2.0-pre-release-ux-refactor.md#3-mandatory-per-phase-verification-gates) plus every phase-specific Hard Gate.

Prompt template:

> Implement **`<F1..F6>`** directly on `main` strictly according to `docs/plan/v0.2.0-pre-release-ux-refactor.md`,
> `docs/adr/0012-foundation-contracts-overlays-and-local-actions.md`, `docs/contracts.md`, `docs/design-system.md`,
> and all rules in `AGENTS.md`. Refactor fearlessly with full breaking changes and zero backwards-compatibility
> shims, obey unidirectional hostless crate layering in `tools/check_boundaries.py`, the `<= 5` `.wgsl` shader cap,
> and the Anti-HTML/CSS firewall, satisfy every Hard Gate of this phase without weakening any benchmark or lint,
> and verify all mandatory gates pass before committing locally on `main` (do not push).

---

## Active Final Pre-`v0.2.0` Master Plan (`docs/plan/v0.2.0-pre-release-ux-refactor.md`)

| Phase | Status | Owner Crates / Paths | Scope Summary |
| --- | --- | --- | --- |
| **`F0`** | `[DONE]` | `docs/adr/0012-*.md`, `docs/contracts.md`, `docs/engine-integration.md`, `docs/design-system.md`, `docs/development-plan.md` | Freeze 6 permanent pre-`v0.2.0` foundation contracts, Anti-HTML schema cleanup, large-scale `.fret` governance, primitive enablers, and `F0`–`F6` execution index |
| **`F1`** | `[DONE]` | `fret-render`, `fret-core`, `fret-wgpu`, `fret-host` (recovery/examples), `kits/fret-test` | Unified surface-snapped padding-box clipping (`112 B` `GpuClip`), linear-premul static sprites, contact/inset shadows, `Multiply`+4×MSAA 1×-resolved HUD glass, derivative-gated RGSS 3D glyphs + `hint_mode` atlas key, `ScreenOverlay` golden mode, infinite-plane 3D capture, true Reverse-Z WebGPU `embedded_3d_sandbox` |
| **`F2`** | `[DONE]` | `fret-core`, `fret-a11y`, `fret-data`, `fret-widgets`, `fret-host` | Hostless `UiScalePolicy` + 4-mode root sizing, per-surface `$env`, single logical text origin + Parley first-line baseline + `tnum` + hostless CJK fallback, candidate-ancestor inverse-affine scroll arbitration, AccessKit recycled-row external ID rotation + zero-GPU idle semantic flush, revisioned `(URI, rev)` diagnostics + Error Banner, tab tear-out preserving draft & CJK IME preedit |
| **`F3`** | `[DONE]` | `fret-core`, `fret-widgets`, `fret-data`, `fret-host`, `registries/fret-ui-app` | `PlacementTarget`/`PlacementSize`, entity-bound `hide_when_detached`, atomic `DismissAttempt` + modal gesture consumption, `pointer-filter`, multi-seat gamepad `nav-*`/`nav-trap`/cues/timeline markers, zero-alloc `CustomMaterial` `material-param.*` animation interpolation, viewport-pinned overlay `ScrollBar` (`ScrollArea`), `Slider` thumb focus mirror, Tooltip warm-group, `Viewport(Option<TextureId>)` 2D canvas, `MenuBar` hover-switching, read-only `TextInput` copy |
| **`F4`** | `[DONE]` | `fret-core`, `fret-data`, `fret-host`, `kits/fret-bindgen`, `kits/fret-table`, `kits/fret-grid`, `kits/fret-ui-assets`, `tools/check_package.py` | Shared `@org/pkg` package-root table + bundle-ready zero-I/O `kits/fret-ui-assets` (`BuiltinAssetProvider` + `@fret-ui/icons`), file-scoped private styles (`export style`/`template`) + optional typed `param`/`state` + `fret check` (`--schema-json`) + W3C DTCG 2025.10 JSON <-> `.fret` converter + shared tag table, single-winner `...rest` + `(base_path, Option<channel>)` Vec channels, hierarchical instance local `state` + atomic staged `set`/`emit` with `(SeatId, SurfaceId, TransactionId)`, mount-scoped `.fret` keymaps + pre-open-context Command Registry, `L10nRequest` |
| **`F5`** | `[DONE]` | `fret-core`, `fret-data`, `fret-widgets`, `fret-a11y`, `fret-host`, `registries/fret-ui-studio`, `crates/fret-host/examples/editor/` | Official `@fret-ui/studio` `PropertyRow` + document-owned ID-tracked `EditHistory` (`BuiltInspector`), unified 10k flat-virtualized `TreeOutliner` (model-driven hierarchy/AccessKit/drop-cycle guard + bounded pins), `ScrubNumber` polish, `ContextMenu`, `SplitPanel`, true sRGB 2D SV `ColorPickerPopover`, typed cross-window `AssetPickerPopover`, `MenuBar`, `Breadcrumb`, `IconButton`/`ToggleButton`, cold-start versioned `WorkspaceLayout`, Studio HC theme |
| **`F6`** | `[DONE]` | `registries/fret-ui-app`, `registries/fret-ui-studio`, `kits/fret-test`, `kits/fret-grid/tests/registries/`, `benches/fret-bench`, `crates/fret-wgpu/benches/`, `crates/fret-host/examples/{gallery.rs,live_hud/}`, `docs/` | Linear-light WCAG 3:1 light borders (`#888888`), 4-tier elevation & 8-state micro-interaction polish across full catalog + 10 pure-`.fret` staples (`SegmentedControl`, `RadioGroup`, `Combobox`, `SearchInput`, `ProgressBar`/`Spinner`, `Alert`/`EmptyState`, `Kbd`/`Tag`, `ConfirmDialog`, `PasswordInput`), real Settings draft/validation/conflict, restrained motion clock, 9 named-fixture Visual QA tests (`ink` probe + deterministic work budgets), and non-bypassable release sign-off gates (`B1` 1–2 draws / `0` allocs, `B3` `0` allocs, `local_update_10k` `< 0.5 ms`, 10k 120 Hz `<= 8.33 ms`, real Chromium WebGPU Reverse-Z DPR 1/2, and 12 `.crate` packaged `builtin` + FSEvents `fs_overlay` smoke). Interactive OS titlebar drag across DPI boundaries remains a manual desktop smoke check on visible macOS/Windows monitors. |
| **`F6c`** | `[DONE]` | `fret-core`, `fret-host`, `fret-widgets`, `registries/`, `kits/`, `examples/`, `tools/check_boundaries.py`, `docs/` | Real-window ergonomics & App/Studio craft overhaul driven by live desktop review: phased trackpad scroll target lock with macOS momentum handoff & `WHEEL` capture preservation, text padding-box self-clipping, native `system-ui`/`ui-monospace` resolution, `fret-host` input/resize coalescing + Retina locked `MouseMotion` scaling + single-window drag fast path, `DragNumber` inline bounded range `fill` bar & safe scrub cursor unlock, full Studio `BuiltInspector` skinning & `PROPERTY | VALUE` divider, modernized `@fret-ui/app` & `@fret-ui/studio` Light/Dark/HC themes, virtualized `TreeOutliner` hover, 3 new Visual QA tests (12 total), `--dump-dir` screenshot exports for `gallery` & `editor`, version-agnostic `docs/roadmap.md`, and unbinding artificial 7-crate/LOC caps in `tools/check_boundaries.py`. |

---

## Post-`v0.2.0` Strategic Roadmap (2026 Q4 – 2028+, Additive & Hostless Forever)

For the full version-agnostic, actionable backlog across all tracks (immediate App/Studio craft, downstream engine integration from Nara M15B, Blender/Godot/ImGui studio depth, game HUD runtime polish, WESL/Vello/motion, tooling/AI closed loop, and adjacent GPU verticals), see **[`docs/roadmap.md`](./roadmap.md)**.

Guided by Fret's strategic anchor — **Engine-First, Asset-Driven, Hostless Forever** (open-source pure-Rust NoesisGUI + unified runtime/editor Unity UI Toolkit for `wgpu` games and 3D GPU workbenches) — all post-`v0.2.0` expansion grows modularly via clean, focused workspace crates and kits while keeping core strictly hostless:

| Horizon | Target | Focus & Exit Milestones |
| --- | --- | --- |
| **Phase 1: Trust & Ecosystem Breakout** | `v0.3` – `v0.4` | Public human line-by-line core audit sign-off (all core crates, zero-`unsafe`, retiring legacy `fret-render-wgpu` naming on crates.io), official `bevy_fret` RenderNode + `bevy_reflect` bridge, dual-`wgpu`-version feature strategy, `play.fret` zero-install WebGPU interactive playground, `fret-lsp` (VS Code / Zed over `fret check`), reproducible cross-framework benchmarks (`Fret` vs `egui` with/without AccessKit vs `bevy_ui`), Lighthouse #1 (3D/Spine Asset Inspector Workbench), [offscreen driving and contract tooling](#offscreen-driving-and-contract-tooling) |
| **Phase 2: Expressiveness & AI-Native Loop** | `v0.5` – `v0.8` | Native `.wesl` shader pipeline, Rive-inspired declarative `state-machine` animation layer, `kits/fret-canvas` (`Painter2D` over `CustomMaterial`), `vello_cpu` deterministic CI fallback + `velato` (Lottie), Visual Inspector live `DataStore` mocking + `PatchOp` writeback, `fret-mcp` (`PatchOp` sandbox, AccessKit, offscreen visual self-check loop, and deterministic work-count budgets), [keymap and accent tooling](#keymap-and-accent-tooling), Lighthouse #2 (`bevy_fret` RPG HUD/3D Showcase) |
| **Phase 3: Stability & Adjacent GPU Verticals** | `v1.0+` | Frozen `.fret` KDL v2 grammar, `DrawList` ABI & core crate APIs, evaluate Linebender `subduction` OS compositor integration, audio VST (`nih-plug`) and CAD/robotics 3D workbench kits |

### Offscreen driving and contract tooling

Phase 1 adds an optional Agent-First Offscreen Driver Harness. `fret drive` and `.fret-test`
share one CLI and script interface over `kits/fret-test` with zero overhead in the core.
The driver reports input routing through `blockedBy`, `moved_target` and `clipped_target`,
and motion through `settled` and `reasons`. Add `UiSnapshot` layout diagnostics (`zeroSize`,
`overflow`, `truncated`, `clipped`), on-demand schema lookup through `fret docs <symbol>`, and
`perf` budgets based on deterministic work counts. Add reverse property-effectiveness contract
tests in `schema.rs` and fold wheel deltas onto the supported axis of one-axis scroll views.

### Keymap and accent tooling

Phase 2 connects `fret-mcp` to the offscreen driver for the visual self-check loop in
[ADR-0012](./adr/0012-foundation-contracts-overlays-and-local-actions.md) and adds deterministic
work-count budgets to the same workflow.
Unify built-in editing and navigation shortcuts with App Command bindings in one collision
catalog and render platform-specific chords in `Kbd`. Add automated WCAG contrast checks for
custom accents in `fret tokens`.

---

## Completed Foundation History (Archived in Git History)

| Era | Status | Summary |
| --- | --- | --- |
| **`P1` – `P6`** | `[DONE]` | `v0.2.0` first fearless refactor wave (`docs/plan/v0.2.0-fearless-refactor.md`): WESL-ready shader ABI, compact SoA + `SpatialCache` + `A11yCursor`, hand-written zero-copy KDL v2 parser, `WIDGET_TAGS` + `UiReflect` + `VirtualAxis`, `macos_fsevents` + multi-window `Dockspace`, 6 kits & initial 28 App/Studio registry components |
| **`W7-Prep` – `W9` + `a2df1bd`** | `[DONE]` | `Send + Sync` runtime, `RemovalCursor`/lock-free `UiObserver`/`TextureLease`, unified `Length::Percent`, stationary hover/capture/hit_slop/overlays/multi-seat/OS file drops, password masking/BiDi/multiline `TextArea`/Undo/IME/scroll physics/`u16` `PseudoState`/`EditMode`/stable AccessKit `TextRun`s/roving tabindex, sRGB/dynamic `GlyphAtlas`/rounded clips/quad polish/`SaveLayer`/`Vello` transactions, hostless `fret_data::atlas` & `fret_render::QUAD_SHADER_PRELUDE` (Nara merge `72de416`), and explicit `fret-host` `GpuOwnership::{Owned, External}` & safe `Surface`/`Instance` recovery (`a2df1bd`) |
| **`P1-U1` – `W6-Fix`** | `[DONE]` | Taffy layout bridge, Parley shaping, `fret-wgpu` + `BoundsTree`, reactive `DataStore` + KDL v2 + themes/i18n/hot-reload, unified input/Keymap/UiCue/behaviors, 12 headless primitives, hostless `fret-a11y` extraction (`7` core crates), `B1`–`B7` benchmarks |
