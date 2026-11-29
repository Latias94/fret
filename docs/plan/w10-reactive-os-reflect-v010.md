# Plan `W10`: Declarative `.fret` Expressiveness, Visibility-Aware Lazy Reactivity, Live OS Environment, Deep Reflection & `v0.1.0` Production Launch

- **Status**: `[PLANNED]`
- **Prerequisite**: `W9` (`[DONE]`)
- **Owning ADRs**: [ADR-0002](../adr/0002-three-tier-state-and-reactive-bindings.md), [ADR-0003](../adr/0003-fret-kdl-grammar-and-hot-reload.md), [ADR-0009](../adr/0009-extension-boundaries-testing-macros-and-ecosystem.md), [ADR-0010](../adr/0010-performance-registries-and-non-goals.md)
- **Reference Patterns**: `repo-ref/RmlUi` (`DataViewDefault.cpp`, `DataControllerDefault.cpp`), `repo-ref/slint/internal/core` (`properties.rs`, `model/repeater.rs`, `winitwindowadapter.rs`), `repo-ref/nara` (`ADR-007`, `nara_editor_core/src/field_draft.rs`)

> [!IMPORTANT]
> Execute cleanly `Part 1 -> Part 4` on `main`, landing **one clean, independently verified commit per Part**.

---

## Part 1: `.fret` `for` Two-Way Bindings, Action Parameters, Lazy Hidden Subtrees & External Widget Polish (`fret-data` + `fret-core`)

1. **Granular `for` loops, loop index & two-way row bindings (`fret-data`)**:
   - Expose optional loop index variable (`index=i`) inside `for` loops.
   - Support declarative two-way `bind:` targeting `for` row fields and nested subfield paths (aliasing each keyed row to a live path/row-address instead of forbidding `"cannot bind to a loop variable"`), and reconcile single-row field edits without re-expanding untouched rows.
2. **Parameterized `on-*` actions & event payloads (`fret-data` + `fret-core`)**:
   - Allow `.fret` `on-*` handlers to pass evaluated literal/scoped parameters (e.g., `on-click="equip" arg="{row.id}"` or structured `UiAction::Trigger` payload carrying optional `payload: UiValue` + event metadata such as pointer button, wheel delta, key/modifiers, and enclosing row key) so hosts never need fragile `parent()` walks to identify which row's button fired.
3. **Visibility-aware lazy `computed` & binding evaluation + `Local` `Session` cancel rollback (`fret-data`)**:
   - Defer `flush_bindings` patching and skip unreferenced `computed` recomputation for `Display::None` subtrees, parked `Tabs` (`KeepLifecycle::Keep`/`Release`), and closed layers, flushing them seamlessly the moment they become visible again.
   - Fix `DataStore::route_action` on `EditPhase::Cancel` for `Local` `CommitPolicy::Session` paths to restore the pre-session snapshot rather than leaving `EditPhase::Live` mutations stuck.
4. **External widget ergonomic polish (`fret-core` + `fret-data`)**:
   - Allow `CustomTagSpec` to declare default `NodeKind`, focusability, and `SemanticsNode` metadata so external controls work cleanly from initial mount without imperative post-flush patching.
   - Add node-scoped `UiTree::request_anim_frame(id)` / lightweight tick notification so custom widgets (spinners, caret blink, shader time uniforms, spring scroll) animate cleanly without global `HostApp::before_frame` hacks.
   - Add a post-children paint overlay slot on `NodeStyle` / `DrawList` extraction (e.g., overlay scrollbars, drop markers, selection marquees, unclipped focus rings) and a coordinate-dependent dynamic cursor resolver hook (for inline `RichText` links, split-pane resize edges, and canvas tools).
5. **Tests**: Editable `for` list with two-way `bind:value="row.name"` mutates row 3 without re-expanding rows 0..2; `on-click` inside multi-button `for` row delivers exact row key/payload; hidden `Display::None` / parked tab skips binding flushes while hidden and catches up on reveal; `Local` `Session` `EditPhase::Cancel` reverts live edits cleanly.

---

## Part 2: Live OS Environment Synchronization (`fret-host` + `fret-data`)

1. **OS theme, contrast, motion, locale, font-scale & safe-area plumbing**:
   - Wire `WindowEvent::ThemeChanged` in `fret-host` to publish `$env.color-scheme` (`"light"` / `"dark"`) reactively to `DataStore` (updating `.fret` theme rules live on OS dark/light switches!).
   - Detect and expose `$env.high-contrast`, OS `reduced-motion` (`$env.reduced-motion`), initial OS locale (`Localizer` default), dynamic OS/accessibility `root_font_size` scaling (`ViewportMetrics`), and mobile/notch `safe_area` insets.
2. **Tests**: `ThemeChanged(Dark -> Light)` flips `$env.color-scheme` and re-resolves themed `.fret` styles immediately; `root_font_size` scaling updates `rem` layout and paint; `safe_area` insets apply to logical safe-edge padding.

---

## Part 3: Deep `UiReflect` & Multi-Selection Mixed `BuiltInspector` (`fret-data` + `fret-widgets` + `kits/fret-derive`)

1. **Recursive reflection shapes (`fret-data/src/reflect.rs` + `kits/fret-derive`)**:
   - Extend `FieldKind` and `UiReflect` with `Optional(Box<FieldKind>)`, `List(Box<FieldKind>)`, `Map { key, value }`, and nested `Record(UiSchema)` shapes, updating `#[derive(UiReflect)]` in `kits/fret-derive` to generate them cleanly with full compile-fail & round-trip tests.
2. **Multi-selection Shared / Mixed `BuiltInspector` (`fret-widgets/src/inspector.rs`)**:
   - Allow `BuiltInspector` to bind to `&mut [&mut dyn UiReflect]` (or multi-target slice):
     - Identical field values across selected objects display the shared value;
     - Differing field values display a clear `Mixed` / `Indeterminate` indicator (`SemanticsFlags::MIXED` / placeholder `"—"`), and committing an edit writes to all selected targets as one coalesced Undo transaction.
3. **Tests**: `#[derive(UiReflect)]` round-trips `Option<T>`, `Vec<T>`, `BTreeMap<K, V>`, and nested structs; multi-selection `BuiltInspector` displays shared vs mixed fields accurately and batch-applies edits across 3 targets without clobbering untouched mixed fields.

---

## Part 4: `v0.1.0` Public Launch Alignment, Benchmarks, Goldens & Full Release Verification

1. **Version Alignment to `0.1.0`**:
   - Align workspace version in root `Cargo.toml`, `kits/Cargo.toml`, internal crate dependency versions (`fret-render`, `fret-core`, `fret-a11y`, `fret-data`, `fret-wgpu`, `fret-widgets`, `fret-host`), `benches/fret-bench/Cargo.toml`, `docs/`, `README.md`, and `CHANGELOG.md` to **`0.1.0`** (so the first public crates.io launch is a genuinely production-grade `v0.1.0`!).
2. **Re-verify Benchmarks & Visual Goldens**:
   - Re-run `B1`–`B7` benchmarks in `benches/fret-bench/` and regenerate `RESULTS.json` + `RESULTS.md` from one fresh run;
   - Re-verify all 7 sRGB registry goldens (`app-{light,dark,rtl,high-contrast}`, `studio-{light,dark,rtl}`) with zero `.notdef` tofu and zero unexpected regressions;
   - Verify all 3 native/headless showcases (`embedded_3d_sandbox`, `live_hud`, `editor --features vello`).
3. **Final Documentation & Packaging Audit**:
   - Ensure `README.md`, `docs/contracts.md`, `docs/architecture.md`, `docs/why-fret.md`, `docs/engine-integration.md`, `docs/fret-language-spec.md`, `skills/fret-authoring/SKILL.md`, and all ADRs accurately describe the 7-crate `v0.1.0` architecture and APIs;
   - Run `cargo publish --workspace --dry-run` in a clean build directory and byte-verify `LICENSE-MIT`, `LICENSE-APACHE`, and `README.md` inside every `.crate` tarball (all 7 core crates!).

---

## Verification Gates

1. `cargo fmt --all -- --check && cargo fmt --manifest-path kits/Cargo.toml --all -- --check`
2. `cargo test --workspace && cargo test -p fret-wgpu --features vello && cargo test -p fret-host --features vello && cargo test -p fret-core --features complex-scripts`
3. `cargo clippy --workspace --all-targets -- -D warnings && cargo clippy -p fret-wgpu --all-targets --features vello -- -D warnings && cargo clippy -p fret-host --all-targets --features vello -- -D warnings`
4. `python3 tools/check_boundaries.py`
5. `cargo check --target wasm32-unknown-unknown -p fret-render -p fret-core -p fret-data -p fret-wgpu -p fret-widgets && cargo check --target wasm32-unknown-unknown -p fret-wgpu --features vello && cargo check --target wasm32-unknown-unknown -p fret-wgpu --example embedded_3d_sandbox`
6. `RUSTDOCFLAGS="-D warnings" cargo doc --workspace --no-deps`
7. `cargo test --manifest-path kits/Cargo.toml --workspace && cargo test --manifest-path kits/Cargo.toml --no-default-features -p fret-test && cargo test --manifest-path kits/Cargo.toml --no-default-features --features golden -p fret-test && cargo test --manifest-path kits/Cargo.toml -p fret-grid --features registry-goldens && cargo clippy --manifest-path kits/Cargo.toml --workspace --all-targets -- -D warnings`
8. `cargo check --manifest-path benches/fret-bench/Cargo.toml --features fret --bin fret`
9. `cargo publish --workspace --dry-run` (all 7 core crates verified)
10. Mark `W10` `[DONE]` in `docs/development-plan.md`.
