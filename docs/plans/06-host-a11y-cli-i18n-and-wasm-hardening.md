# Plan 06: Host Session Hardening, Accessibility Completeness, CLI Split, i18n Tooling & WASM Verification

- **Priority**: P1 (Parallel Track alongside Plans `04b` & `05`, after Plan `04a`)
- **Status**: Ready
- **Owning ADRs**: [ADR-0001](../adr/0001-hostless-topology-and-budgets.md), [ADR-0005](../adr/0005-incremental-layout-text-ime-and-a11y.md), [ADR-0008](../adr/0008-theming-i18n-assets-and-sandbox.md), [ADR-0009](../adr/0009-extension-boundaries-testing-macros-and-ecosystem.md), [ADR-0013](../adr/0013-modular-layering-skin-agnostic-contracts-and-portable-core.md)
- **Crates**: `fret-host`, `fret-data`, `fret-a11y`, `fret-core`, `kits/fret-bindgen`, `kits/fret-cli`, `kits/fret-ui-assets`, `fuzz/`, `tools/check_boundaries.py`

---

## 1. Reclaim Hostless Code & Harden `fret-host`
1. **Shared `TextLayoutCache` on `HostSession`**:
   - Hoist `TextLayoutCache` (and `font_namespace`) from `HostedSurface` (`crates/fret-host/src/session/mod.rs:149`) up to `HostSession` so multi-window / multi-pane apps share one font collection and one `GlyphAtlas` namespace (`1x` font RAM instead of `Nx` across 6+ docked panels!).
2. **Reclaim Hostless Utilities**:
   - Move `LiveBlueprint` + `ErrorBanner` out of `fret-host::hot_reload` into `fret-data` (leaving only `FsAssetProvider` + `notify` in `fret-host` behind optional `feature = "hot-reload"`).
   - Move `document_direction` (BCP-47 -> `Direction`) from `fret-host::session::environment` into `fret-data::i18n`.
3. **Runtime Window Control & Custom Titlebar (CSD) `HostCommand`s**:
   - Add `SetTitle`, `SetIcon`, `SetMaximized`, `SetMinimized`, `SetFullscreen`, `DragWindow`, `DragResizeWindow(ResizeDirection)`, `SetWindowLevel`, `RequestUserAttention`, and `SetDocumentEdited`.
4. **Cross-Platform OS Accessibility Preferences**:
   - Replace the empty Linux accessibility stub (`crates/fret-host/src/session/environment.rs:116`) with Linux XDG Desktop Portal (`org.freedesktop.portal.Settings`) preference reads (`color-scheme`, `contrast`, `reduced-motion`, `text-scaling-factor`).
   - Wire cross-platform `prefers-reduced-transparency` (`$env.reduced-transparency`) and OS `text_scale_factor` -> `$env.font-scale` / `root_font_size`.
5. **Clean Feature & Target Gating**:
   - Gate `fret-devtools` behind optional `feature = "devtools"` on `fret-host` and gate `notify` behind `feature = "hot-reload"`.
   - Move `winit` under `[target.'cfg(not(target_arch = "wasm32"))'.dependencies]` in `crates/fret-host/Cargo.toml`.

## 2. Accessibility Completeness & Zero-Copy Projection (`fret-core`, `fret-a11y`)
1. **Missing `SemanticsRole`s & Properties**:
   - Add `MenuBar`, `MenuItemRadio`, `Toolbar`, `Meter`, `Tooltip`, `Heading`, `Link`, `List`, `ListItem`, `Grid`, `GridCell`, `Navigation`, `Main`, `Region`, `Form`.
   - Add `valuetext`, `error_message`, `required`, `busy`, `sort_direction`, `keyshortcuts`, `current`.
   - Add imperative `UiTree::announce(surface, text, LiveRegion)` for screen-reader live announcements (toasts, save completion, error summaries — never per-frame FPS!).
2. **Eliminate Per-Node `NodeStyle` Cloning in `fret-a11y`**:
   - Add zero-copy `UiTree::node_scrolls(id) -> bool` and `UiTree::node_clips_children(id) -> bool` and replace `tree.style(id)` clones in `crates/fret-a11y/src/lib.rs:603`.

## 3. Lean `kits/fret-bindgen` vs Standalone `kits/fret-cli` & Relocated Registry QA
1. **Split `kits/fret-cli` from `kits/fret-bindgen`**:
   - Keep `kits/fret-bindgen` as a lean `[build-dependencies]` codegen library depending ONLY on `fret-data` (+ `thiserror`) consuming `CompiledModule` contracts directly.
   - Move the developer `fret` CLI (`check`, `tokens`, `bindgen`, `l10n`) into standalone `kits/fret-cli`.
2. **Relocate Official Registry Visual QA Suites**:
   - Move App/Studio Visual QA integration suites out of `kits/fret-grid` into `kits/fret-ui-assets` (or a dedicated QA test crate) while preserving every existing contrast/geometry/budget assertion.

## 4. i18n QA, Fuzzing & Lean Boundary Checks
1. **Localization Tooling**:
   - Ship `PseudoLocalizer` (+35% text expansion, accented Latin glyphs, RTL mirroring) in `fret-data::i18n` for automated overflow/RTL testing.
   - Add `fret l10n` subcommand in `kits/fret-cli` to verify missing keys, unused keys, and parameter mismatches across `.fret` and `.ftl` assets.
2. **Fuzzing (`fuzz/`)**:
   - Add `cargo-fuzz` / libFuzzer targets for untrusted KDL v2 parsing (`parse_blueprint`), expression parsing (`parse_expr`), `PatchOp` + `SandboxPolicy` validation, and `AssetUri` / `protocol://` parsing.
3. **Update Lean `tools/check_boundaries.py`**:
   - Register the exact unidirectional allowed/forbidden dependency graph for all workspace crates (`fret-render`, `fret-dock`, `fret-core`, `fret-canvas`, `fret-data`, `fret-base`, `fret-inspector`, `fret-devtools`, `fret-wgpu`, `fret-a11y`, `fret-host`).
   - Enforce strictly: hostless isolation, unidirectional layering, `<= 5` built-in `.wgsl` files, `unsafe_code = "forbid"`, zero UI proc-macros — zero arbitrary crate-count or LOC caps.

## Acceptance Criteria
- Multi-panel `HostSession` test confirms shared `TextLayoutCache` (`1x` font collection & namespace across panels).
- `fret-a11y` tests verify all new roles/properties, `announce`, and zero `NodeStyle` cloning.
- `cargo tree -p fret-bindgen` confirms zero `fret-base`/`fret-inspector`/`fret-table`/`fret-grid`/`fret-ui-assets` dependencies.
- `cargo check --target wasm32-unknown-unknown` passes cleanly across every hostless and GPU crate (`fret-render`, `fret-dock`, `fret-core`, `fret-canvas`, `fret-data`, `fret-base`, `fret-inspector`, `fret-devtools`, `fret-wgpu`, `fret-a11y`, plus `fret-table`, `fret-grid`, `fret-fluent`, `fret-ui-assets`).
- All 4 mandatory checks + `tools/check_package.py` green.
