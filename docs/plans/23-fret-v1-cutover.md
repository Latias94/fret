# Plan 23: `@fret(1)` Full-Repository, Layout, Component Library & Ecosystem Cutover

> **Status**: Active (active cutover branch)
> **Policy**: Pre-release fearless refactor — **zero legacy dual-track**, **zero compatibility forks**, **delete obsolete code**, **collapse all pre-release `v2`/`v3`/legacy version forks back to canonical `v1`**, **Fix Once, Ratchet Forever** (every authoring/migration friction point is captured immediately into `fret check` lints, `fret fmt`, `fret preview --check` oracles, or `tools/check_boundaries.py`), and periodically `git fetch origin main` & merge upstream `origin/main` improvements cleanly.
> **Authoritative Frozen Specs**:
> - [Core Language and Layout Specification (`v1.0-final`)](../fret-language-spec.md)
> - [Package Manifest, Binary Container ABI, and Mod Evolution Specification (`v1.0-final`)](../fret-pkg-abi-spec.md)

## Engineering Principles & Hard Gates

1. **Pragmatic Performance Tiering**:
   - **Hard Invariants**: `#![forbid(unsafe_code)]`, zero runtime panics, zero `NaN`/`±Inf` entering Taffy or `DrawList`, hot-column SoA + pooled indices (never per-node `HashMap`/`String`/pointer forests), single-pass layout, `O(1)` single-node style matching, two-level `Secret` firewall, zero-trust `.fretb` verification, and **zero global allocator calls (`malloc`/`free`) on warmed steady-state frames** (dynamic strings write via `core::fmt::Write` into reused `UiTree.frame_scratch_bytes` and pass `8 B` `Copy` `StrRef` handles; cold mount / peak growth / long text buffer growth may allocate normally).
   - **Benchmark-Guided Anti-Regression Guardrails**: `<= 8.35 MB / 8.60 MB` retained tree memory and `~200 KiB` Fret v1 delta act as structural anti-regression guardrails—not micro-bit-packing dogma. Prefer clean lossless `f32` SoA columns where clarity and precision beat bit-packing unless L2/L3 benchmarks prove a win.
2. **Taffy Decoupling, Encapsulation & 6-Probe Canary Suite**:
   - Zero `taffy::*` re-exports in public host APIs (`ViewportMetrics.direction` uses `fret_core::Direction { Ltr = 0, Rtl = 1 }`).
   - Normal semver requirement `taffy = "0.16"` (no exact `=` pin in library `Cargo.toml`) with `default-features = false, features = ["std", "flexbox", "grid", "calc"]`.
   - Dedicated `crates/fret-core/tests/taffy_invariants_canary.rs` verifying internal bridge assumptions in the native CI test matrix.
   - Enforced mechanically by `check_taffy_encapsulation` in `tools/check_boundaries.py`.
3. **Zero Legacy Tech Debt & Version Unification**:
   - Remove legacy CSS-like selector/cascade authoring (`layer base`, `style (.cls:hover)`, `@style-facts`, `$(token)`, multi-slot `min-width`/`width`/`max-width`, `flex-direction`) instead of maintaining dual models.
   - Collapse all pre-release `v2`/`v3` or compatibility version suffixes cleanly back to canonical `v1` (single `@fret(1)` language revision and single `.fretb`/`.fretpak` ABI v1).
   - Record every migration friction point into `fret check` lints, `fret fmt`, `fret preview --check` oracles, or `tools/check_boundaries.py` ratchets in the same change.
4. **Delegation, Boundary & Remote Verification Discipline**:
   - Register every new crate (`crates/fret-loader`, `crates/fret-compiler`) in root `Cargo.toml` and `tools/check_boundaries.py`.
   - High-cyber binary/sandbox/crypto/security code receives line-by-line review and adversarial regression tests; orthogonal waves run in parallel T0 worktrees with `--no-incremental --target-dir <worktree>/target` while keeping persistent `sccache` active.
   - All real-GPU/window tests (`pixel_tests`, `pixel_goldens`, `wave5c_upload_scroll`, `wave6_plan15a`) run via remote Metal verification on a display-equipped macOS host and undergo visual screenshot inspection before locking baselines.

## Execution Waves

```mermaid
flowchart TD
  W0["Wave 0: Frozen Specs & Plan (Done)"] --> W1A["Wave 1A: fret-syntax Fret v1 CST (Done)"]
  W0 --> W1B["Wave 1B: fret-loader Zero-Unsafe ABI v1 Verifier (Done)"]
  W0 --> W3A["Wave 3A: fret-core runtime + Taffy Canary + Boundary Ratchet (Done)"]
  W0 --> W3B["Wave 3B: fret-render PaintPayloadBuffer SSBO (Done)"]
  W0 --> W6A["Wave 6A: Editors (tree-sitter-fret, VS Code, Zed)"]
  W1A --> W2A["Wave 2A: fret-compiler Foundation (BLAKE3, fret.toml, Lints) (Done)"]
  W1B --> W2A
  W2A --> W2B["Wave 2B: fret-compiler Linker, Secret, .fretb/.fretpak Emitter, semver-check"]
  W3A --> W3C["Wave 3C: UiTree v1 Runtime & GPU/CPU SSBO Pipeline"]
  W3B --> W3C
  W3C --> SYNC["Sync origin/main (Wave C0 + R7-A/B/C)"]
  W2B --> SYNC
  SYNC --> W3D["Wave 3D: fret-core Fret v1 Layout Solver Cutover (solve.rs + NodeStyle)"]
  W3D --> W2C["Wave 2C: fret-data Clean Cutover + fret-base/a11y/devtools/inspector/driver/host"]
  W2C --> W4["Wave 4: CLI (check, build, fmt, semver-check), LSP, Bindgen, Test & Domain Kits"]
  W4 --> W5["Wave 5: 177 Registries (4 Batches) + Examples + MacBook Metal GPU Goldens"]
  W5 --> W6B["Wave 6B: Bridges (Bevy), FFI (fret-ffi) & Site/WASM Demos"]
  W6A --> W7["Wave 7: Fuzz, Benches, Anti-Legacy Ratchet, Docs/ADRs/Skills & Main Merge Gate"]
  W6B --> W7
```

### Completed Waves
- **Wave 0 (`b73f6aca`)**: Frozen English [Language Spec](../fret-language-spec.md) & [Pkg/ABI Spec](../fret-pkg-abi-spec.md), cleaned legacy plans.
- **Wave 1A (`34de5a11`)**: `crates/fret-syntax` — complete `@fret(1)` lexer, lossless typed CST (148 EBNF defs, all 17 directives, 9 LL(2) points, incremental `delimiter_depth`, 3 production exemplars).
- **Wave 1B (`8e400e93`, `9f57e89a`)**: `crates/fret-loader` — zero-`unsafe`, zero-panic, zero-ambient-I/O `.fretb`/`.fretpak` verifier covering `0x01..=0x0E`, `0x0A` 5-table `HostBusBindings`, `0x04` non-recursive `TypeTable`, all 32 `0x0D` opcodes, and adversarial regression tests.
- **Wave 2A (`9c6f79b9`)**: `crates/fret-compiler` foundation — pure-Rust zero-panic `blake3.rs` (cross-verified 0 B..100 KiB against official C reference), hostless `PackageFs`, `fret.toml` (`E601`/`E603`/`E604`/`E507`/`E608`/`E609`), Cargo-style `[lints]`/`[workspace.lints]` + priority/`forbid`, manifest health lints, and `fret-syntax` bridge.
- **Wave 3A (`abfec441`, `f00da320`, relaxed to `0.16` in follow-up)**: `crates/fret-core` runtime kernel, `taffy` encapsulation (later relaxed from initial `=0.16.1` pin to normal `0.16` semver + stripped features), zero-leakage `fret_core::Direction`, 6-probe `taffy_invariants_canary.rs`, `allocation_counter == 0` 120Hz test, and `check_taffy_encapsulation` ratchet.
- **Wave 3B (`6e4be994`)**: `crates/fret-render::PaintPayloadBuffer` (`GpuGradientPayload` 176 B, `GpuBgImagePayload` 48 B, dual-`@theme` cache, interleaved slot reuse, HDR premultiply, `f64`-safe nine-slice clamping).

### Active & Upcoming Waves

#### Wave 2B — `crates/fret-compiler` Full Compilation Pipeline *(In Progress)*
- `src/linker.rs` (intra/cross-package import resolution, `[exports]`, role matrix `E507`, cycles `E602`, diamond major conflict `E615`, `BLAKE3_64` collision `E616`, cross-package `enum` `E213`).
- `src/typecheck.rs` (two-level `Secret<U>` / `ContainsSecret(τ)` lattice `E501`/`E506`, expression-level `Theme` `E409`/`E413`, pure-static `Skin`/`Keyframes` `E504`/`E505`/`E416`/`E417`, three-state `inout` `<=>?`, `E410`/`E412`, `E210` `f"..."`, and Fret v1 source lints wired through `manifest.lints`).
- `src/emit.rs` (deterministic `.fretb` + `.fretpak` emitter verified round-trip by `fret-loader`, compiling all 3 frozen §6 production exemplars).
- `src/semver_check.rs` (`AbiSnapshot` & `diff_app_abi` for `fret semver-check`).

#### Wave 3C — `UiTree` v1 Runtime & GPU/CPU SSBO Pipeline *(In Progress)*
- Wire `FrameScratchBytes`/`StrRef` zero-alloc text updates, `ThemeScopePool`, `TextMetricsPool`, `NodeTypographySlots`, `IS_EXITING_SNAPSHOT` input/a11y isolation, `SplitCachePool`, and `ModRuntimeLedger` into `UiTree`.
- Carry `PaintPayloadBuffer` SSBO slices in `DrawList`, add dirty-gated SSBO upload caching in `fret-wgpu` (`QuadInstance <= 64 B`, fixed 5-shader `BUILTIN_WGSL_MANIFEST`), and matching software raster parity in `fret-cpu`.
- Verify `fret-wgpu` shaders/uploads on remote Metal GPU (`pixel_tests`, `wave5c_upload_scroll`, `wave6_plan15a`).

#### Upstream Sync Checkpoint (`origin/main`)
- Merge latest `origin/main` (including Wave C0 CI/MSVC fixes and Wave R7-A/B/C RTL, per-axis reveal, monotonic wake, and 8 vertical kits ownership fixes) into the cutover branch immediately after Wave 2B + Wave 3C land, and repeat periodic `git fetch origin main` checkpoints before Waves 4, 5, and 7.

#### Wave 3D — `crates/fret-core` Fret v1 Layout Solver Cutover (`solve.rs` & `NodeStyle`)
- **Clean break — delete legacy CSS-style layout assumptions** (`flex-direction`, competing `min-width`/`width`/`max-width` three-slot sizing, unguarded `aspect-ratio` reverse inflation).
- Wire the full Fret v1 layout specification (`docs/fret-language-spec.md` §§2, 3.1, 7.2) directly into `crates/fret-core/src/layout/solve.rs` and `crates/fret-core/src/tree/style.rs`:
  1. Six unique container topologies (`row` / `col` / `flow` / `grid` / `stack` / `frame`) + `DisplayMode(.auto | .none | .contents)` projected onto Taffy 0.16 + 4 static 1×1 Grid track slices (`AUTO`, `CLAMPED_FIT`, `FR1`, `MINMAX_ZERO_FR1`);
  2. Single-slot `AxisSizing` algebra (`fit`/`fill`/`fr`/`%`/`clamp(min, val, max)`/`calc`) with strict `Extrinsic` vs `Intrinsic` `available_space` contract;
  3. `compute_child_layout` hooks: `pre_resolve_direct_split_lead_children` (`split_scope` effective-parent pre-pass writeback + `IS_SPLIT_SCOPE_ROOT` 9-slot anti-ghosting), `derive_aspect_ratio_known_dimensions` (dual-axis lock), `resolve_definite_border_box`, and `finalize_child_placement` (RTL subtree `Direction` propagation & `inset.right` sign);
  4. Single-pass `@portal` / `@anchor_to` overlay plane (8-anchor flip & viewport clamping) and `@container` preorder query invalidation;
  5. End-to-end `UiTree::layout` regression test matrix verifying every layout primitive and invariant.

#### Wave 2C — `fret-data` Clean Cutover & Core Runtime Crates (`fret-base`, `fret-a11y`, `fret-inspector`, `fret-devtools`, `fret-driver`, `fret-host`)
- Delete legacy CSS-like selector/cascade/lowering in `crates/fret-data`; cut over cleanly to single `.fretb` ABI v1 compilation (`fret-compiler`) and zero-trust runtime mounting (`fret-loader`) into `UiTree` (including 12-pool Mod mount/rollback `W601`/`W602`/`W603`/`E612` and `FlatExprDag` evaluation using `FrameScratchBytes` `StrRef`).
- Collapse all pre-release `v2`/`v3` or compatibility forks across `crates/` cleanly to canonical `v1`.
- Align `fret-base` headless controls (`@wraps` protocols), `fret-a11y`, `fret-inspector` / `fret-devtools` (exposing `@theme` scopes, typography slots, `IS_EXITING_SNAPSHOT`, `export part` caps, Mod quotas), `fret-driver`, and `fret-host`.
- **Runtime Hot-Path & Reload Hardening (P0, integrated right after core cutover)**:
  1. Fix `diff_mask` bit alignment between `crates/fret-data/src/runtime/mount/pools.rs` and `style.rs` (`1 = paint`, `2 = metrics`, `4 = layout`) with Color-vs-Length invalidation regressions.
  2. Replace `MountedBundle::flush()` full-tree `O(N)` rescan & per-node `Projection`/`BTreeMap` churn with reverse dirty-subscription indices (`PathId` / state / `PseudoState` / `ThemeContext` -> affected node bitset), `NodeId -> index` sparse map, and pre-decoded special-property flags so warmed 10k-node updates stay `O(affected)` and `0 B` allocated.
  3. Add a **presentation-only fast path** to `MountedBundle::reload()` (skip cold `staging: UiTree::new()` rebuild when structural topology hash is unchanged, swapping ROM tables in place and dirtying only changed slots to push 5,000-node hot-reload publication from ~19 ms into `< 0.5 ms`) and replace full-tree `refresh_structure()` with **scoped incremental subtree reconciliation** for `if`/`for`/`@virtual` mutations.
- **Gate**: Root `cargo test --workspace` compiles and passes 100%.

#### Wave 4 — Toolchain (`check`, `build`, `fmt`, `semver-check`, `LSP`, `bindgen`, `test`) & Domain Kits (`kits/*`)
- **`fret-tooling` & `fret-cli`**:
  - Redesign `fret check` around `fret-compiler` + `fret.toml [lints]`/`[workspace.lints]` (retire obsolete `W138`/`W139`/`W140`/`W143`/`W144`/`W145`/`W146`/`W149`; retain control/a11y protocol checks; ship `manifest`/`layout`/`perf`/`security`/`a11y`/`mod_compat` groups);
  - **Unified Custom Control Catalog (`fret.toml` / `--catalog <path>`)**: eliminate the runtime-vs-CLI mismatch by feeding project-declared `DescriptorCatalog` / `CustomTagSpec` uniformly into `fret check`, `fret preview`, `fret-lsp`, `fret mcp`, `fret patch`, `fret skin`, `fret theme`, `fret tokens`, and `fret upgrade` instead of hardcoding `standard_tags()`;
  - Ship **`fret fmt`** (deterministic lossless `@fret(1)` CST formatter preserving trivia & comments with `--check` CI mode);
  - Ship `fret build` (`.fretb` / `.fretpak`), `fret semver-check` (App → Mod ABI diff), updated `fret preview --check` visual/layout oracles, and compact single-roundtrip JSON diagnostics for AI authoring loops.
- **`fret-bindgen` & `fret-derive`**: Consume `0x0A HostBusBindings` 5-table ABI (incl. `EntryPortDesc`), preserve `HostSchemaHash` zero-second rebuild isolation, zero `taffy::*` leakage.
- **`fret-lsp`**: Single source of truth via `fret.toml`, Fret v1 CST completion/hover/goto/diagnostics/Quick-Fixes (`E601` rename, `@mod override` completions, `fret fmt` formatting provider).
- **`fret-test` & Domain Kits**: Update `fret-test` (RTL, multi-`@theme`, Mod rollback, `Secret` firewall matrix) and migrate `fret-dockspace`, `fret-grid`, `fret-table`, `fret-datetime`, `fret-fluent`, `fret-game`, `fret-graph`, `fret-timeline` cleanly to Fret v1 (collapsing any legacy `v2`/`v3` forks to `v1`).

#### Wave 5 — Fearless Component Library (`registries/`, 177 Files) & `examples/` Refactor + Metal GPU Goldens
- Refactor all 177 `registries/` files natively into `@fret(1)` + `fret.toml` packages (no mechanical CSS translation — native `tokens`, `theme for`, `skin<...>`, `PseudoState`, `export part`, `@wraps`, `<=>`/`<=>?`, `@portal`/`@anchor_to`, `split_scope`, `Secret<String>`, logical `start`/`end` RTL) in 4 verifiable batches:
  1. **Batch 1 (Foundations)**: `fret-ui-icons` + all 4 theme/token suites (`app`, `studio`, `game`, `hud`);
  2. **Batch 2 (Primitives & Forms)**: `button`, `input`, `password_input` (`Secret<String>`), `checkbox`, `switch`, `slider`, `tabs`, `tooltip`, `popover`, `badge`, `card`, etc.;
  3. **Batch 3 (Composite, Studio & Game)**: `dialog`, `combobox`, `command_palette`, `data_table`, `data_grid`, `dockspace`, `date_picker`, `timeline`, `graph`, `fret-ui-studio` (`split_scope` + `flow` + multi-`@theme`), `fret-ui-game` & `recipes/hud` (120Hz `phase: .enter/.exit` + real `@mod override` `.fretpak` skin pack);
  4. **Batch 4 (Stories, Parity & Examples)**: All `registries/stories/*` + full mirror to `kits/fret-ui-assets/assets/` (`parity` test green) + all `examples/` (`editor.fret`, `hud.fret`, `phantom_hud.fret`, `three_kingdoms_menu.fret`, `settings-starter`, `egui-coexistence`, `embedded_3d_sandbox`).
- **Friction-to-Infrastructure Ratchet**: Every authoring/layout/skin friction hit during Batches 1–4 is immediately codified as a new `fret check` lint, `fret fmt` rule, `fret preview --check` oracle, or `check_boundaries.py` check and recorded in `docs/component-craft-standards.md` §5.
- **Visual Verification**: Run `fret-wgpu` `pixel_tests` and `fret-ui-assets` `pixel_goldens` on remote Metal GPU (`macbook --gui`), inspect rendered PNGs visually via `read_file`, and refresh golden baselines only after confirming visual craft parity/improvement.

#### Wave 6 — Surrounding Ecosystem Refactor (`editors/`, `bridges/`, `ffi/`, `site/`)
- **Wave 6A — Editors** *(Can run in parallel early!)*:
  - `editors/tree-sitter-fret/`: Rewrite `grammar.js`, highlight/indent/fold/locals queries, and corpus tests for frozen `@fret(1)` Fret v1 (17 directives, 6 layout primitives, `skin`, `tokens`, `theme for`, `@mod override`, `f"..."`, `Secret<T>`, `<=>`/`<=>?`, `?.`/`??`).
  - `editors/vscode/`: Update TextMate grammar (`syntaxes/`), `language-configuration.json`, `package.json` (`fret.toml` schema/triggers, `fret fmt`), and `extension.test.cjs`.
  - `editors/zed/`: Align language grammar/highlights/LSP hook to `@fret(1)` and `fret.toml`.
- **Wave 6B — Bridges, FFI & Site** *(After Wave 4/5)*:
  - `bridges/fret-bevy/`: Align to Fret v1 `UiTree`, `fret_core::Direction`, and `.fretb` mount API.
  - `ffi/fret-ffi/`: Align C/C++ FFI surface to `0x0A` 5-table ABI + `fret_core::Direction` (zero `taffy` leakage), clean `v1` naming.
  - `site/`: Migrate `site/demos/`, `site/wasm-demos/`, and landing copy to `@fret(1)` and verify `site/verify_site.py`.

#### Wave 7 — Fuzzing, Benchmarks, Anti-Legacy Ratchets, Docs/ADRs/Skills & Main Merge Gate
- **`fuzz/`**: Update/add targets for `@fret(1)` lexer + incremental CST, `fret-loader` `.fretb`/`.fretpak` zero-trust decoder, and `fret-compiler` DAG/Secret verifier; update corpus & verify `cargo test --manifest-path fuzz/Cargo.toml --locked --test corpus`.
- **`benches/fret-bench` & Performance Red-Gate Closure**:
  - Migrate all benchmarks (`fret_hud_bench`, `gui_bench`, `matrix`, `.fretb` consumer) to canonical `@fret(1)` `FretBundle`/`MountedBundle` and re-measure on Apple M4 + Metal (`RESULTS.md`), explicitly closing every Wave 6 red gate:
    1. `HudReload5000`: `< 0.5 ms` publication P99 via presentation-only fast path & scoped structural reconcile;
    2. `HudRejectFretb`: `< 0.1 ms` / near-`0 B` static admission rejection via `FretBundle` `0x01 StaticAdmission` header (down from 54.5 ms / 24.1 MB);
    3. `HudTelemetry`: `0 B` warmed steady-state allocations on 240 Hz numeric text updates (`crates/fret-core/src/text/cache/numeric.rs` zero-fallback path);
    4. `HudScene10k`: pool per-frame scratch `Vec`s in `crates/fret-wgpu` (`batch.rs`, `renderer/prepare.rs`, `snap.rs`, `quad_style.rs`) to eliminate the `9,349 B/frame` allocation and trim Metal net UI P99;
    5. `List10k` / `A11yScroll100k` / `Wires1000` / `GuiResize`: profile and cut transient per-frame allocations and resize spikes;
    6. Re-verify already-closed dependency gates (`fret-data --no-default-features` zero `fret-syntax`/`fret-compiler`; `fret-host` `backend-cpu` zero `wgpu`).
- **`tools/`**: Add anti-legacy-syntax ratchet in `tools/check_boundaries.py` (forbidding `@style-facts`, `layer base`, `style (.`, `$(` in `registries/` and `examples/`), update `tools/check_package.py` & `tools/smoke_packaged_crates.py` for `fret-loader`/`fret-compiler`.
- **Docs, ADRs & Skills**: Rewrite `skills/fret-authoring/SKILL.md`, `skills/fret-component-craft/SKILL.md`, `docs/ai/`, `docs/ai-authoring-eval/`, core `docs/*.md`, and update/add `docs/adr/` entries to reflect unified Fret v1 v1 with zero legacy DSL drift.
- **Final Merge Gate**: Re-sync `origin/main` and pass every check in `AGENTS.md` (root `--workspace`, `kits/` `--workspace`, `fuzz/` corpus, `fmt`, Clippy `-D warnings`, `wasm32-unknown-unknown`, `check_boundaries.py`, `check_docs.py`, and MacBook Metal `gpu-goldens`).
