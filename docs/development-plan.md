# Fret Development Plan (Index & Execution Protocol)

This document is the single index for **Fret**'s path to its production-grade **`v0.1.0`** public release.
All previous fragmented milestone plans (`M2`–`W9`) are completed in git history and replaced by **one unified fearless-refactor master plan**: [`docs/plan/v0.1.0-fearless-refactor.md`](./plan/v0.1.0-fearless-refactor.md).

Because Fret is pre-`v0.1.0`, **full breaking changes are encouraged** wherever they yield a cleaner, faster, safer canonical architecture with zero backwards-compatibility shims.

---

## Execution Protocol

- **Trunk-based workflow**: Implement directly on `main` (no feature branches or worktrees unless requested).
- **One Phase per session**: Read the active Phase (`P1`–`P6`) in [`docs/plan/v0.1.0-fearless-refactor.md`](./plan/v0.1.0-fearless-refactor.md), its cited ADRs in `docs/adr/`, [`docs/design-system.md`](./design-system.md), and [`AGENTS.md`](../AGENTS.md).
- **Non-negotiable invariants**: Strictly 7 core crates, hostless core, `unsafe_code = "forbid"`, zero core proc-macros, `<= 12` orthogonal headless primitives in `fret-widgets`, and **`<= 5` built-in `.wgsl` files** in `crates/fret-wgpu/src/shaders/`.
- **Full gates before committing**: Run all verification gates at the bottom of [`docs/plan/v0.1.0-fearless-refactor.md`](./plan/v0.1.0-fearless-refactor.md) (including `fmt`, `test`, `atlas`, `vello`, `complex-scripts`, `clippy -D warnings`, `rustdoc -D warnings`, `wasm32`, `kits/`, all 3 headless showcases, `cargo package --list -p fret-wgpu`, and `python3 tools/check_boundaries.py`).

Prompt template:

> Implement **`<PHASE-ID>`** directly on `main` strictly according to `docs/plan/v0.1.0-fearless-refactor.md`,
> `docs/design-system.md`, the ADRs in `docs/adr/`, and all rules in `AGENTS.md`. Refactor fearlessly with
> full breaking changes and zero backwards-compatibility shims, stay within the 7-crate hostless topology
> and `<= 5` `.wgsl` shader cap, never weaken lints, and verify all mandatory gates pass before committing
> locally on `main` (do not push).

---

## Active `v0.1.0` Master Plan (`docs/plan/v0.1.0-fearless-refactor.md`)

| Phase | Status | Owner Crates | Scope Summary |
| --- | --- | --- | --- |
| **`P1`** | `[NEXT]` | `fret-render`, `fret-wgpu`, `fret-core/src/paint*` | Finish paused render polish (`P1.0`), lock WESL-ready `v0.1.0` Shader ABI (`@group(0)` dynamic uniform ring + dedicated `clips` + shrunk instances + slim `DrawCmd`), coalesce per-pass GPU fences (fix WebGPU Promise storm), bucket `BackdropBlur`, unify single-backend `Vello`, and add Reverse-Z 3D & WebGPU capability contracts |
| **`P2`** | `[PLANNED]` | `fret-core`, `fret-a11y`, `fret-widgets` | Cut per-node RAM 60–70% (split `NodeStyle` hot/cold columns + fix 5 dense `SecondaryMap`s), cache `taffy::Style`, canonical `SpatialCache` (`local_bounds` + forward affine), pull-based `A11yCursor` (`&UiTree` read-only multi-root), bounded multi-tree `TextLayoutCache`, `NodeEligibility` + `on_lifecycle_transition` hubs, clean breaking `UiTree` API & residual W8 fixes |
| **`P3`** | `[PLANNED]` | `fret-data`, `fret-core/src/behaviors/motion.rs` | Hand-written zero-copy KDL v2 parser (drop `kdl 6.5.0`, ~100× fewer `B7` allocs, depth/diamond DoS guards), `UiBlueprint -> CompiledModule + PropSchema + Indexed StyleSheet + NodeStyleState + Exiting`, span-free diffing, full `.fret` language/composition/expressions/declarative `layer`/`part`, velocity `Spring` + `exit` animations, pending assets, RTL & offline `atlas` cooking |
| **`P4`** | `[PLANNED]` | `fret-widgets`, `fret-data/src/reflect.rs` | Unify `.fret` ↔ `Widgets` via `WIDGET_TAGS` + `Widgets::sync_mount` (`part="..."`) + `Widgets::sync_store` (`DataStore` single source of truth), split `inspector.rs` into `property_inspector.rs` + `devtools.rs`, recursive multi-selection `UiReflect` + `BuiltInspector`, complete `VirtualAxis` + virtual `ScrollBar` + `EditHistory` |
| **`P5`** | `[PLANNED]` | `fret-host` | macOS `macos_fsevents` (eliminate 256-FD `EMFILE` & full-tree disk reads), host-owned `Clipboard`/X11, fix FPS pointer lock/1000Hz redraw/macOS minimize/Vello sync stall/flash/Wayland popups, split `driver.rs`, production multi-window `Dockspace` + `serde` `WorkspaceLayout`, live OS `$env` sync & rich clipboard |
| **`P6`** | `[PLANNED]` | `kits/`, `registries/`, `examples/`, `docs/` | Remove redundant `virtualizer` from `fret-table`/`fret-grid`, harden all 6 `kits/`, rebuild all 28 App (Coss) & Studio (Nara) registry components on real `WIDGET_TAGS` + `part` + declarative `layer` + dual-registry same-window goldens, align to `0.1.0`, refresh benchmarks/docs & pass `cargo publish --dry-run` |

---

## Completed Foundation History (Archived in Git History)

| Era | Status | Summary |
| --- | --- | --- |
| **`P1-U1` – `M3`** | `[DONE]` | Taffy layout bridge, Parley shaping, `fret-wgpu` + `BoundsTree`, reactive `DataStore` + KDL v2 + themes/i18n/hot-reload, unified input/Keymap/UiCue/behaviors |
| **`W1` – `W6-Fix`** | `[DONE]` | 12 headless primitives, `VirtualAxis`/`UiReflect`, multi-window `winit`/`Dockspace`/`vello`/Visual Inspector, 3 showcases, `B1`–`B7` benchmarks, 6 companion kits, App/Studio registries, hostless `fret-a11y` extraction (`7` core crates) |
| **`W7-Prep` – `W9` + `a2df1bd`** | `[DONE]` | `Send + Sync` runtime, `RemovalCursor`/lock-free `UiObserver`/`TextureLease`, unified `Length::Percent`, stationary hover/capture/hit_slop/overlays/multi-seat/OS file drops, password masking/BiDi/multiline `TextArea`/Undo/IME/scroll physics/`u16` `PseudoState`/`EditMode`/stable AccessKit `TextRun`s/roving tabindex, sRGB/dynamic `GlyphAtlas`/rounded clips/quad polish/`SaveLayer`/`Vello` transactions, hostless `fret_data::atlas` & `fret_render::QUAD_SHADER_PRELUDE` (Nara merge `72de416`), and explicit `fret-host` `GpuOwnership::{Owned, External}` & safe `Surface`/`Instance` recovery (`a2df1bd`) |
