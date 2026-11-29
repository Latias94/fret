# Plan `W4-P2`: `virtualizer` Integration, Headless `fret-table` / `fret-grid` & DX Companion Crates

- **Status**: `[ROADMAP]` (external companion crates outside the 6 frozen core crates; optional `virtualizer` alignment evaluated cleanly against core boundaries)
- **Owning ADRs**: [ADR-0001](../adr/0001-hostless-topology-and-budgets.md), [ADR-0006](../adr/0006-headless-behaviors-widgets-and-reflection.md), [ADR-0009](../adr/0009-extension-boundaries-testing-macros-and-ecosystem.md), [ADR-0010](../adr/0010-performance-registries-and-non-goals.md)

---

## Part 1: Evaluate & Integrate `Latias94/virtualizer` (+ `virtualizer-adapter`)

Audit `virtualizer` (crates.io) against Fret's virtualization invariants before unifying:
1. **Safety & Portability Gate**: Confirm zero `unsafe`, zero GPU/OS/proc-macro deps, and clean `wasm32-unknown-unknown` compilation.
2. **Numeric Monotonicity Gate**: Verify variable-size prefix/offset math under repeated point resizes avoids floating-point cancellation drift (matching `fret-widgets`'s non-subtractive `SegmentTree<f64>` invariant from `W1`/`W2`).
3. **Feature Parity Gate**: Verify or upstream into `virtualizer` / `virtualizer-adapter`:
   - `lanes` (uniform 2D grids), `sticky_headers` push-off planning, `pinned_indices` (left/right/top/bottom pinning), and `ScrollAnchor::End` same-frame prepend/resize compensation.
4. **Integration**: Use `virtualizer` as the shared headless geometry engine for `fret-table` and `fret-grid` (and optionally replace the 472-LOC inline `SegmentTree` in `fret-widgets/src/virtual_list.rs` to reclaim ~300 LOC inside `fret-widgets`).

---

## Part 2: Modern Headless Data Engines (`fret-table` & `fret-grid`)

Both crates live **outside** the 6 core crates, contain **zero hardcoded visual styling**, register typed `CustomTagSpec`s + consume `MountDelta` so they work natively inside `.fret` files with 0ms hot-reload, and render cleanly into any `.fret` skin (`fret-ui-app` or `fret-ui-studio`).

1. **`fret-table`** (TanStack Table "Brain vs Body" functional pipeline):
   - Composable pure-Rust row-model stages: `RawData -> Filter -> Sort -> Group / TreeExpand -> ColumnPin -> Dual-Axis Virtualizer -> Visible Window`.
   - Column definitions (`size`, `min/max`, interactive divider resize via `PointerCapture`, visibility toggle, left/right pinning), multi-column sorting, row/cell selection (backed by `SelectionModel`), keyboard navigation, and 100k-row × 200-column dual-axis virtualization (`virtualizer` + keyed `NodePool`).
2. **`fret-grid`** (2D virtualized asset browser, texture shelf & RPG inventory grid):
   - Responsive lane grid (`lanes = floor(viewport_w / tile_w)`) and arbitrary `R × C` dual-axis grid;
   - Typed `DragSession` item reorder/transfer, rubber-band marquee selection, sticky category headers, and keyboard/gamepad 2D `SpatialNav`.

---

## Part 3: Foundational DX & Authoring Companion Crates

All strictly external to the 6 core crates (preserving 0 core proc-macros and fast core compiles):
1. **`fret-test`** (`[dev-dependencies]`): Standalone Flutter-grade headless `FretTester` (`pump(dt)`, `pump_until_settled()`, semantic/key `Finder`, `warn_if_missed` hit-test verified clicks/drags, L1–L4 `Rgba8UnormSrgb` golden PNG runner + `ddmin` repro shrinker).
2. **`fret-derive`** (`#[derive(UiReflect)]`): Opt-in proc-macro crate emitting `UiSchema` + `UiReflect` impls without pulling `syn`/`quote`/`proc-macro2` into core.
3. **`fret-bindgen`**: Manifest-only generator consuming `UiBlueprint::extract_manifest()` to emit typed `PathKey<T>` / `ActionId` Rust handles (never emitting UI trees — preserving 0ms `.fret` hot-reload while eliminating path typo risk).
4. **`fret-fluent`**: Zero-allocation `fluent-rs` adapter implementing `fret_data::Localizer` (~50 LOC + plural/variable formatting tests).
5. **`.fret` Editor LSP (`fret-lsp` + VS Code / Zed grammar)**: Thin KDL v2 + `fret-data` parser/validator language server delivering syntax highlighting, live `SourceSpan` diagnostics, hover docs, and autocomplete for built-in tags, style properties, and all 36 Canonical Semantic Tokens.
