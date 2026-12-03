# Plan 10: Retire Legacy `crates/fret-widgets` & Eliminate All Dual-Runtime Shims

- **Priority**: P0 (Pre-1.0 tech-debt removal before stabilizing grammar, CLI, or LSP)
- **Status**: Ready
- **Owning ADRs**: [ADR-0006](../adr/0006-headless-behaviors-widgets-and-reflection.md), [ADR-0010](../adr/0010-performance-registries-and-non-goals.md), [ADR-0013](../adr/0013-modular-layering-skin-agnostic-contracts-and-portable-core.md)
- **Scope**: Delete `crates/fret-widgets/`, remove all `base_*` tag aliases from `crates/fret-base/`, migrate all remaining callers (`kits/fret-table`, `kits/fret-grid`, `crates/fret-host`, `kits/fret-test`, `kits/fret-cli`, `crates/fret-a11y`, `registries/`, `tools/`), and enforce strictly ONE authoritative headless control runtime (`fret-base`).

---

## Goal
Eliminate the dual-generation compatibility layer between legacy `crates/fret-widgets` and the modern modular stack (`fret-base` + `fret-inspector` + `fret-devtools` + `fret-dock` + `fret-canvas`). Pre-1.0 Fret must ship with **zero legacy widget crate**, **zero `base_*` disambiguation aliases**, and **strictly one control runtime & tag catalog (`fret_base::CONTROL_TAGS`)**.

---

## 1. Remove All `base_*` Aliases & Unify `fret_base::CONTROL_TAGS` (`crates/fret-base`)
1. Remove `base_toggle`, `base_slider`, `base_tabs`, `base_menu`, `base_drag_number`, and `control_tags_with` from `crates/fret-base/src/registry.rs` — every control uses strictly its single canonical tag name (`toggle`, `slider`, `tabs`, `menu`, `drag_number`, `scroll_area`, `tree_view`, `popover`, `dialog`, etc.).
2. Ensure any remaining utility still referenced from `fret-widgets` has a clean home in its owning crate:
   - `EditHistory` -> already owned by `crates/fret-inspector` (or `crates/fret-base` if shared by non-inspector controls; check exact callers).
   - `UiSurfaceRuntime` frame helper -> unify directly on `BaseRuntime` + `fret_data::frame::SurfaceFrame`.
   - Virtualization (`VirtualAxis` / `VirtualList` / `SegmentTree`) -> already owned by `crates/fret-base`.
   - `ToastId` / `ToastViewport` -> already owned by `crates/fret-base`.
3. Migrate all unique behavioral regression tests from `crates/fret-widgets/tests/` that are not yet duplicated in `crates/fret-base/tests/`, `crates/fret-inspector/tests/`, or `crates/fret-devtools/tests/` so zero coverage is lost when deleting `crates/fret-widgets/`.

## 2. Migrate Remaining Callers Off `fret-widgets` (Parallelizable After Step 1 Gate)
- **Track A (`kits/fret-table`, `kits/fret-grid`)**:
  - Replace `fret-widgets` dependency with `fret-base` (using `fret_base::VirtualAxis` / `BaseRuntime` / `CONTROL_TAGS`).
- **Track B (`crates/fret-host`)**:
  - Replace `HostedSurface.widgets: Widgets` with `BaseRuntime` (single control runtime on `HostedSurface`!).
  - Replace legacy `fret-widgets` F12 `VisualInspector` / `visual_inspector.fret` integration in `crates/fret-host/src/session/inspector.rs` with `crates/fret-devtools` (skin-agnostic zero-idle-cost 5-view DevTools!).
  - Update `crates/fret-host/Cargo.toml` (`devtools = ["dep:fret-devtools"]`, `complex-scripts = ["fret-core/complex-scripts"]`) and `crates/fret-host/examples/{gallery*,editor*,phantom_hud*}`.
- **Track C (`kits/fret-test`, `kits/fret-cli`, `crates/fret-a11y`, `registries/`, `kits/fret-ui-assets`, `tools/`)**:
  - Collapse `FretTester` in `kits/fret-test/src/lib.rs` to ONE single `BaseRuntime` (no dual `widgets` + `base` paths, no `enable_base_controls` toggle).
  - Update `registries/fret-ui-app/` and `registries/fret-ui-studio/` (and byte-exact `kits/fret-ui-assets/assets/` mirrors) to replace every `base_toggle`, `base_slider`, `base_tabs`, `base_menu`, `base_drag_number`, and legacy `modal` / `dropdown` / `scroll_view` widget tag with canonical `fret-base` tags.
  - Update `kits/fret-cli/src/main.rs` (`standard_tags()` uses `fret_base::CONTROL_TAGS` + table/grid/inspector/devtools directly — zero `WIDGET_TAGS`).
  - Update `crates/fret-a11y` dev-dependencies, `tools/check_boundaries.py`, `tools/test_check_boundaries.py`, `tools/smoke_packaged_crates.py`, `tools/packaged_smoke/`, `.github/workflows/ci.yml`, `AGENTS.md`, and `docs/`.

## 3. Delete `crates/fret-widgets/` & Verify Zero Regressions
- Remove `crates/fret-widgets/` from disk, root `Cargo.toml`, and `kits/Cargo.toml`.
- Verify `rg -n "fret-widgets|fret_widgets|WIDGET_TAGS|base_slider|base_tabs|base_toggle|base_menu|base_drag_number" crates/ kits/ registries/ examples/ tools/` returns **0 hits**.

## Mandatory Acceptance Criteria
- `crates/fret-widgets/` no longer exists in the repository.
- Zero `base_*` alias tags remain anywhere in Rust or `.fret` sources.
- `python3 tools/check_boundaries.py`, `cargo fmt --all -- --check` (root + kits + fuzz), `cargo clippy --workspace --all-targets -- -D warnings` (root + kits + `backend-cpu`), `cargo test --workspace`, `kits` tests + all 83+ Metal `registry-goldens` (visually re-verified if any pixel changes), `fuzz` corpus, `wasm32-unknown-unknown`, and `check_package.py` + `smoke_packaged_crates.py` all pass 100%.
- `authored_tree_heap` remains within `<= 8.35 MB` pre-layout / `<= 8.60 MB` post-layout, built-in WGSL strictly `5 / 5`, `unsafe_code = "forbid"`.
