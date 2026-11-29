# Plan `W4-Fix`: Review Fixes + Final Pre-`v0.2.0` Fearless Refactors

- **Status**: `[DONE]`
- **Owning ADRs**: [ADR-0001](../adr/0001-hostless-topology-and-budgets.md), [ADR-0004](../adr/0004-drawlist-and-lean-wgpu-pipeline.md), [ADR-0005](../adr/0005-incremental-layout-text-ime-and-a11y.md), [ADR-0007](../adr/0007-unified-input-focus-keymaps-and-dnd.md), [ADR-0009](../adr/0009-extension-boundaries-testing-macros-and-ecosystem.md), [ADR-0010](../adr/0010-performance-registries-and-non-goals.md)

---

## Part 1: Pre-`v0.2.0` Fearless Refactors (Clean Up Before Public API Freeze)

1. **Axis-Aligned Clipped-Subtree Culling in `extract_draw_list` (`crates/fret-core/src/paint.rs`)**:
   - Track the active intersected clip rectangle (`Option<Rect>`) during axis-aligned (`!transformed`) extraction.
   - When a node's visual bounds expanded by its drop shadow (`3.0 * shadow_blur.max(0.0)`) and border do not intersect the active clip rect:
     - Skip `paint_node(...)` for that node;
     - If `clip == true` (the node itself clips its descendants), jump `index = end` in `O(1)` to skip the entire off-screen subtree.
   - Preserve exact behavior for unclipped overflow children, non-zero `scroll_offset` (transforming bounds into clip space), and `transformed == true` subtrees.
   - **Test (`crates/fret-core/tests/paint.rs`)**: verify a 10,000-row clipped `ScrollView` emits only visible rows (plus shadow/border overlap margin), unclipped overflow badges still render, and scrolling updates the culled window accurately.

2. **Public Top-Level Re-Exports & Non-Draining Paint Verification (`crates/*/src/lib.rs`, `crates/fret-core/src/paint.rs`)**:
   - **`fret-core`**: re-export Day-1 host/app types at crate root (`CursorIcon`, `UiCue`, `CueId`, `CueTrigger`, `HapticKind`, `KeyCode`, `KeyStroke`, `Modifiers`, `Keymap`, `KeyBinding`, `ImeQuery`, `ImePurpose`) and add `paint::extract_draw_list_unobserved(...)` (identical to `extract_draw_list` without calling `tree.observe_frame`) so test/diagnostic callers never drain pending `CoreFrameStats`.
   - **`fret-widgets`**: re-export `Widgets`, `VirtualAxis`, `NodePool`, and `VisualInspector` at crate root.
   - **`fret-wgpu`**: re-export `atlas::FontSource` and (`#[cfg(feature = "vello")]`) `VelloLayerError`, `VelloLayerId`, `VelloLayerRenderer`, `VelloPrepass` at crate root.

3. **Restore Healthy Hard/Soft LOC Headroom (`tools/check_boundaries.py`)**:
   - Restore hard caps in `tools/check_boundaries.py` to match `ADR-0001` & `AGENTS.md` (`fret-core: 6_000`, `fret-data: 5_000`, `fret-host: 3_500`, `fret-render: 2_000`, `fret-wgpu: 6_000`, `fret-widgets: 5_000`, `TOTAL: 27_500`), while printing a non-fatal `[NEAR CAP]` notice above 90% so bugfixes never force unreadable single-line code-golf. Target keeping `fret-core <= 5,750`, `fret-data <= 4,600`, `fret-host <= 3,200`.

4. **Unify Official Registry Class Prefixes Before Users Copy Templates (`registries/fret-ui-app/`)**:
   - Standardize all 18 `fret-ui-app` components to `.app-*` (converting the 8 `.fret-app-*` files: `button`, `badge`, `card`, `checkbox`, `field`, `select`, `slider`, `switch`) matching `fret-ui-studio`'s consistent `.studio-*` convention.

---

## Part 2: Close `[P0]` Benchmark Fairness & Benchmark Methodology Polish (`benches/fret-bench/`)

1. **`[P0]` Align Fret `B3` (`10k-row list selection move`) to full-frame peer parity (`benches/fret-bench/src/bin/fret.rs:89-138`)**:
   - Build the same `960×768` clipped `ScrollView` + 10,000 `20px`-tall filled rows as `egui`/`slint`/`gpui`, toggle 2 visible rows per sample, keep `assert_eq!((bindings_evaluated, bindings_patched), (2, 2))`, and measure full `store.flush + layout_tree + extract_draw_list` (benefiting directly from Part 1's real clip-culling!).
2. **`[P1]` Slint `B5` wrap assertion & fair release measurement (`benches/fret-bench/src/bin/slint.rs`, `benches/fret-bench/run.py`)**:
   - Fix Slint `B5` to assert the 2-line ↔ 1-line wrap transition on `960 ↔ 992` resize (matching Fret/egui/GPUI); where feasible, run Slint `B1`–`B6` via AOT `slint!` while keeping `slint-interpreter` for `B7` (if kept on interpreter, keep disclosure explicit).
   - Remove `CARGO_INCREMENTAL=1` from runtime and stripped-binary-size `--release` builds in `run.py` (keep `CARGO_INCREMENTAL=1` strictly on the separate 1-line incremental build timing so release inlining matches true `--release`), add a backend scope footnote on the binary-size table, and regenerate `benches/fret-bench/RESULTS.json` + `benches/fret-bench/RESULTS.md` together.

---

## Part 3: Close All Remaining `[P1]` & Key `[P2]` Review Findings

### A. Core / Host (`crates/fret-host/src/session.rs`)
1. **`[P1]` Flush-triggered transition redraw stall (`session.rs:875-876,918`)**:
   - Change `if continuous || animated` at line 918 to `if continuous || ui.tree.has_active_animations()` so `:hover`/`:focus` and data-driven transitions started during `store.flush` immediately schedule the next frame (and completed one-shot animations stop cleanly). Add a regression test verifying a `store.flush`-triggered transition reports `has_active_animations() == true`.
2. **`[P2]` Linux X11/Wayland `CursorLeft` during `Drag::Floating` (`session.rs:497-521,998-1005,1255-1274`)**:
   - Avoid clearing `cursor_window` / eagerly cancelling `Drag::Floating` inside `CursorLeft` when another host window may immediately receive `CursorEntered`; defer Wayland `CursorLeft` cancellation to `about_to_wait` when no live window reports cursor entry.

### B. Kits (`kits/`)
3. **`[P1]` `fret-table` cell-before-row reconciliation (`kits/fret-table/src/mount.rs:182-226`)**:
   - Reconcile/detach `self.cells` before `self.rows.reconcile` removes or recycles row nodes so `Cell(PoolChange::Remove)` always fires **pre-deletion** while cell children are intact, cell recycling works across `3×1 -> 1×3` reshapes, and `Data -> Group` row recycling never destroys live pooled cells. Add regression tests in `kits/fret-table/tests/mount.rs`.
4. **`[P1]` `fret-test` non-draining `check_retained_paint` (`kits/fret-test/src/lib.rs:360-366`)**:
   - Switch `check_retained_paint` to `extract_draw_list_unobserved(...)` so it never drains pending `CoreFrameStats` before subsequent L3 `Budget::check` assertions. Add a regression test asserting `check_retained_paint()` preserves pending `spawned`/`layout_passes`/`input_events` counters.
5. **`[P1]` `fret-derive` `Type::Group` / `Expr::Group` unwrapping (`kits/fret-derive/src/lib.rs:214-263`)**:
   - Peel invisible `syn::Type::Group` and `syn::Expr::Group` wrappers in `segment`/`infer_type` (and qualify array `.iter()` via `::core::iter::IntoIterator::into_iter` + `::core::primitive::f32::is_finite`). Add a `macro_rules!`-generated struct test in `kits/fret-derive/tests/reflect.rs`.
6. **`[P2]` `fret-grid` & `fret-test` hygiene**:
   - `kits/fret-grid`: reject adjacent no-op local drops (`if local && from == to { return None; }`) in `prepare_drop`; clamp extreme `lanes()` to prevent `usize::MAX` saturation; add `Matrix::remove_cell` & `clear_selection`.
   - `kits/fret-test/src/golden.rs`: add atomic counter to temp/failure filenames to eliminate parallel-test collisions, fold alpha delta into `diff.png`, and fix pixel-diff reporting on size mismatch.

### C. Official `.fret` Registries (`registries/` + `kits/fret-test/tests/registries.rs`)
7. **`[P1]` Fix Accordion missing-glyph tofu `▯` (`registries/fret-ui-app/components/accordion.fret:44,73`)**:
   - Render the collapse indicator with `$font.ui` or ASCII `"-"` (instead of `U+2212` under ASCII-only `FiraMono-subset.ttf`) and regenerate the 4 App sRGB golden PNGs (`app-{light,dark,high-contrast,rtl}.png`) verifying zero `.notdef` glyphs.
8. **`[P1]` Fix `menu.fret` Cue URI contract (`registries/fret-ui-app/components/menu.fret:4,75`)**:
   - Change relative `"cues/menu-select"` to `"@fret-ui/app/cues/menu-select"` matching all other App components and `registries/README.md:31-32`, and assert resolved `extract_manifest().assets` / `CueId` parity in package-vs-copy tests.
9. **`[P1]` Fix `slider.fret` & `select.fret` style-block locals leaking into `BlueprintManifest` (`registries/fret-ui-app/components/{slider,select}.fret`)**:
   - Move `{stop <= value ? ...}`, `{stop == value ? ...}`, and `{option == value ? ...}` from top-level `style` rules onto the template nodes inside `for` loops so `extract_manifest().read_paths` contains zero leaked local names (`stop`, `option`, `value`), keeping both `Sandbox::validate` and `fret-bindgen` clean!
10. **`[P1]` Replace remaining 4 hardcoded spacing literals & tighten token validator**:
    - Replace `checkbox.fret:2` (`padding-start 36`), `select.fret:21` (`padding-end 36`), `switch.fret:3,25` (`padding-end 54`, `padding 2`), `dock_tab_bar.fret:50` (`gap=1`), and `tree_outliner.fret:67` (`* 12` -> `* $space.xl`) with canonical `$space.*` tokens (or token expressions).
    - Tighten `kits/fret-test/tests/registries.rs` `check_references` to reject hardcoded spacing/radius/font literals and hex colors inside bindings/expressions, decouple pure-CPU checks from `#![cfg(feature = "golden")]`, and expand L1/L2/kit coverage (`bind:value`, `on-pointer-down`, `on-dismiss`/`on-cancel`, `app-key`/`studio-key`, `CueId`/`HapticKind`, multi-step `Tab` + `:disabled`, `DataGrid` matrix branch, subdirectory copy + `as="ui"` alias parity).
    - Fix `[P2]` polish: `scrub_number.fret:42` `:focus-visible` -> `:focus`; preserve `SemanticsFlags::DISABLED` on disabled `menu.fret` items; sync `README.md:30` B7 p95 with refreshed `RESULTS.md` and `w4` golden count (`7` registry + `1` tile = `8`).

---

## Final `v0.2.0` Release Gate

Run and verify ALL pass cleanly with zero warnings:
1. `cargo fmt --all -- --check && cargo fmt --manifest-path kits/Cargo.toml --all -- --check`
2. `cargo test --workspace && cargo test -p fret-wgpu --features vello && cargo test -p fret-host --features vello`
3. `cargo clippy --workspace --all-targets -- -D warnings && cargo clippy -p fret-wgpu --all-targets --features vello -- -D warnings && cargo clippy -p fret-host --all-targets --features vello -- -D warnings`
4. `python3 tools/check_boundaries.py` (`fret-core <= 5,750`, `fret-data <= 4,600`, `fret-host <= 3,200`, `WGSL <= 5`, `ADRs <= 12`)
5. `cargo check --target wasm32-unknown-unknown -p fret-render -p fret-core -p fret-data -p fret-wgpu -p fret-widgets && cargo check --target wasm32-unknown-unknown -p fret-wgpu --features vello && cargo check --target wasm32-unknown-unknown -p fret-wgpu --example embedded_3d_sandbox && cargo check -p fret-core --features complex-scripts && cargo check -p fret-host --features complex-scripts`
6. `RUSTDOCFLAGS="-D warnings" cargo doc --workspace --no-deps`
7. `cargo publish --workspace --dry-run` (verifying `LICENSE-MIT`, `LICENSE-APACHE`, and `README.md` in all 6 `.crate` tarballs)
8. `cargo test --manifest-path kits/Cargo.toml --workspace && cargo test --manifest-path kits/Cargo.toml --no-default-features -p fret-test && cargo clippy --manifest-path kits/Cargo.toml --workspace --all-targets -- -D warnings && cargo check --manifest-path kits/Cargo.toml --target wasm32-unknown-unknown -p fret-table -p fret-grid -p fret-fluent`
9. Re-run `benches/fret-bench/run.py` to sample the matrix. Replay the saved samples to a separate
   output path with `--replay RESULTS.json` and compare each report byte for byte. Fresh wall-clock
   and RSS measurements vary across runs.
10. Mark `W4-Fix` `[DONE]` in `docs/development-plan.md`.

### Verification record

The ten gates completed on Apple M4 with Metal and Rust 1.100.0. Workspace and kit builds,
Clippy, and Rustdoc produced zero diagnostics. The three LOC targets finished at 5,749 for
`fret-core`, 4,559 for `fret-data`, and 3,171 for `fret-host`. The boundary check counted four
built-in WGSL files and ten ADRs.

The publish dry run used a fresh target directory and verified all six crates. Each `.crate`
contained byte-identical copies of `LICENSE-MIT`, `LICENSE-APACHE`, and `README.md`. Cargo
reported the expected dry-run upload cancellations. Linux host cross-compilation passed.

The kits compared eight sRGB goldens, including four regenerated App fixtures with zero `.notdef`
glyphs. The four-framework benchmark used 128 samples and 16 warmup frames. Fret B3 reported
0.0575 ms median and 0.0650 ms p95 with zero Rust allocations. Replay reproduced the saved JSON
and Markdown byte for byte. Slint used the runtime interpreter for B1–B7. GPUI 0.2.2's transitive
`block` and `proc-macro-error2` dependencies produced Cargo future-incompatibility notices.
[Benchmark results](../../benches/fret-bench/RESULTS.md)
