# Plan `W4` (`W3-Polish + P1–P3`): `v0.2.0` Final Polish, Cross-Framework Benchmarks, `virtualizer` + Headless `Table`/`Grid`/DX & Official `.fret` Registries

- **Status**: `[DONE]`
- **Owning ADRs**: [ADR-0001](../adr/0001-hostless-topology-and-budgets.md), [ADR-0004](../adr/0004-drawlist-and-lean-wgpu-pipeline.md), [ADR-0005](../adr/0005-incremental-layout-text-ime-and-a11y.md), [ADR-0006](../adr/0006-headless-behaviors-widgets-and-reflection.md), [ADR-0007](../adr/0007-unified-input-focus-keymaps-and-dnd.md), [ADR-0008](../adr/0008-theming-i18n-assets-and-sandbox.md), [ADR-0009](../adr/0009-extension-boundaries-testing-macros-and-ecosystem.md), [ADR-0010](../adr/0010-performance-registries-and-non-goals.md)

> [!IMPORTANT]
> **Hard Core Isolation & Budget Rules (Enforced by `tools/check_boundaries.py`)**:
> 1. **Core 6 crates stay frozen**: Never add a 7th crate to root `Cargo.toml`'s `[workspace].members`. Keep core LOC under tight ceilings (`fret-core <= 5,650`, `fret-data <= 4,550`, `fret-host <= 3,150`, `WGSL <= 5`, `ADRs <= 12`, `unsafe_code = "forbid"`, zero direct `syn`/`quote`/`proc-macro2` in core).
> 2. **Isolated sibling workspaces inside the repo**: Place peer benchmarks in `benches/fret-bench/` (its own `[workspace]`) and external ecosystem crates in `kits/` (its own `[workspace]`), and add `exclude = ["benches/fret-bench", "kits"]` to root `Cargo.toml` so peer frameworks (`egui`, `gpui`, `slint`) and proc-macro/test kits never enter the 6-crate core dependency graph.
> 3. **Recommended commit cadence**: Execute cleanly in order `Part 0 → Part A → Part B → Part C` directly on `main` (landing separate clean commits per part is encouraged so each phase is independently verifiable).

---

## Part 0 (`W3-Polish`): Close `W3` Review `[P1]`/`[P2]` & Finalize `v0.2.0`

### 0A. Fix Remaining 3 `fret-host` `[P1]` Edge Cases
1. **Non-macOS `Alt+<char>` suppression, dead `alt_graph` removal & synthetic key filter (`crates/fret-host/src/session.rs:1301,1441-1479`, `crates/fret-host/examples/live_hud/window.rs:174-176`)**:
   - Remove the dead `modifiers.ralt_state()` check (always `Unknown` on Windows/X11/Wayland in `winit 0.30.13`).
   - On macOS (`cfg!(target_os = "macos")`), allow `Option` (`alt`) printable text while suppressing `ctrl || meta`; on non-macOS, suppress `ctrl || meta || alt` so unbound `LeftAlt + letter` shortcuts never commit stray text into focused editors (while winit's AltGr / XKB Level3 handling still clears `CONTROL | ALT` for real AltGr printable characters).
   - Ignore `WindowEvent::KeyboardInput { is_synthetic: true, .. }` so Windows focus-gain synthetic repeats never double-commit text or re-fire shortcuts.
   - Add regression tests in `crates/fret-host/tests/keyboard.rs` covering non-macOS `alt` suppression, macOS `Option`, `is_synthetic`, `Space`/`Enter`/`Tab`/`Backspace`/`Key::Dead`/`Shift+Key`/`""`, and full `HostSession` clipboard/editing precedence.
2. **Clean up `floating_drag` & click-through on mid-drag close/retire/dock (`crates/fret-host/src/session.rs:562-594,718-725,1034-1044`)**:
   - Extract a shared cleanup helper called by `HostSession::retire`, `HostSession::shutdown`, `Driver::close`, and surface-move transitions: clear `floating_drag`/`drag_window` if they reference the affected window/surface, restore `passthrough(id, false)`, restore `DeviceEvents::WhenFocused`, and cancel active `UiTree` drags.
   - Add a regression test in `crates/fret-host/tests/dock.rs` proving retiring/closing/docking mid-`floating_drag` leaves no window stuck in click-through or swallowing mouse events.
3. **Linux (X11/Wayland) floating dock drop & Wayland passthrough fallback (`crates/fret-host/src/session.rs:485-486,1034-1044,1322-1346`)**:
   - Provide a geometric non-macOS/Windows fallback in `native_drop_target` across live non-source host windows using window `inner_position()`/`outer_position()` and `inner_size()` (preferring most-recently-focused window order) when screen cursor position is known, and ensure `CursorLeft`/focus-loss safely restores `passthrough(id, false)` on Wayland where `DeviceEvent::Button` is unavailable.

### 0B. Surgical `[P2]` Cleanups & `.crate` License Tarballs
- Move `prepass.submitted(&_submission)` immediately after `gpu.queue.submit` (`session.rs:892-899`); restore `DeviceEvents::WhenFocused` when intra-tree drags terminate outside `Mouse::Up` (`session.rs:988-1010`); fix the 4-space outdent on `session.rs:984`.
- Add a mid-word split crossing grapheme `255` stepped via `accesskit_consumer::Tree` in `crates/fret-host/tests/a11y.rs`.
- Pre-check `Str` arg lengths against `inputs.max_bytes` before `host.format` in `crates/fret-data/src/expr.rs:216-231`; trim property names (`name.trim()`) in `crates/fret-widgets/src/inspector.rs:1250`; add a mid-prepass `InvalidSize` preservation test in `crates/fret-wgpu/tests/vello_layer.rs`.
- Bundle `LICENSE-MIT` and `LICENSE-APACHE` in all 6 core `.crate` tarballs (verified via `cargo publish --workspace --dry-run` + `tar -tzf target/package/fret-*-0.2.0.crate`).

### 0C. Real-World Engine & App Integration Seams (From Nara DX12/Vulkan Dogfooding + App Audit)
1. **Reverse-Z & custom depth comparison in `PassTargetKey` (`fret-wgpu`, [ADR-0004](../adr/0004-drawlist-and-lean-wgpu-pipeline.md))**:
   - Add `pub depth_compare: Option<wgpu::CompareFunction>` to `PassTargetKey` (plus `PassTargetKey::new(color_format, depth_format, sample_count)` defaulting to `LessEqual` when `depth_format.is_some()`, and `.with_depth_compare(CompareFunction::GreaterEqual)`).
   - Normalize `depth_compare` to `None` when `depth_format.is_none()` so 2D passes never duplicate cached pipelines, include it in `FxHashMap<PassTargetKey, PipelineSet>` keys, and wire it into `wgpu::DepthStencilState::depth_compare` (`crates/fret-wgpu/src/renderer/resources.rs:283`).
   - **Test**: Add a Reverse-Z (`GreaterEqual`) `WorldSpace3D` depth-occlusion GPU pixel test in `crates/fret-wgpu/tests/pixel_tests.rs`.
2. **Steady-frame zero-upload `prepare` fast-path (`fret-render` + `fret-wgpu`, [ADR-0004](../adr/0004-drawlist-and-lean-wgpu-pipeline.md))**:
   - Add a monotonic `revision: u64` on `DrawList` bumped when extraction writes or mutates commands/glyphs; cache the last prepared signature `(draw_list_rev, surface, target, atlas_rev, external_rev, gamma, hdr_white_scale, target_encoding)` on `UiPassState` (bumping `external_rev` on texture/material registration/update/unregistration).
   - When unchanged, `prepare` / `prepare_with_fonts` skips instance/staging upload and returns `Ok(stats)` with `upload_bytes == 0`.
   - **Test**: Verify preparing an unchanged non-empty `DrawList` twice uploads `0` bytes on the second call while producing identical pixels, and that `DrawList` mutation or `update_external_texture` invalidates the cache.
3. **Public host IME query & hostless clipboard helpers (`fret-core` + `fret-host`, [ADR-0005](../adr/0005-incremental-layout-text-ime-and-a11y.md))**:
   - Add `ImePurpose { Normal, Password }`, `ImeQuery { pub node: NodeId, pub purpose: ImePurpose, pub cursor_area: Rect, pub marked_range_utf16: Option<Range<usize>> }`, and `UiTree::ime_query(&self) -> Option<ImeQuery>` (using `marked_range_utf16` or `caret_utf16..caret_utf16` in surface-local logical pixels, falling back to node content rect first-line height when empty, clipped to the editor clip rect, and mapping `SemanticsFlags::SECRET` to `ImePurpose::Password`).
   - Add hostless clipboard helpers on `UiTree`: `copy_selection(&self) -> Option<&str>`, `cut_selection(&mut self, source: ChangeSource) -> Option<String>`, and `paste_text(&mut self, text: &str, source: ChangeSource) -> bool` (honoring `is_text_editing`, active IME preedit guard, and `SemanticsFlags::SECRET` redaction).
   - Refactor `fret-host/src/session.rs` (`update_ime` and `clipboard_key`) to call these `fret-core` APIs directly.
   - **Tests**: Unit tests in `crates/fret-core/tests/text.rs` for `ime_query` (empty input, caret, preedit range, `SECRET` -> `Password`) and clipboard copy/cut/paste (`SECRET` blocked, preedit blocked).
4. **Expanded `CursorIcon`, `PointerLeave`, multi-controller `seat`, idle scheduling & `complex-scripts` feature (`fret-core` + `fret-host`, [ADR-0005](../adr/0005-incremental-layout-text-ime-and-a11y.md), [ADR-0007](../adr/0007-unified-input-focus-keymaps-and-dnd.md))**:
   - Expand `CursorIcon` with standard resize & status cursors (`EwResize`, `NsResize`, `NeswResize`, `NwseResize`, `ColResize`, `RowResize`, `Move`, `NotAllowed`, `Wait`, `Progress`, `Help`, `Copy`, `ZoomIn`, `ZoomOut`) and map all variants in `fret-host`.
   - Add `InputEvent::PointerLeave { id: PointerId }` cleanly clearing `:hover` chains for `id` (wired in `fret-host` on `WindowEvent::CursorLeft`).
   - Add `UiTree::set_input_seat(&mut self, seat: u32)` (default `0`) propagated into `UiCue::seat: u32` so multi-controller games route rumble to the exact activating controller.
   - Expose `UiTree::has_dirty_visuals(&self) -> bool` and `UiTree::has_active_animations(&self) -> bool` for battery-friendly on-demand redraw scheduling.
   - Add opt-in Cargo feature `complex-scripts = ["parley/complex-scripts"]` in `crates/fret-core/Cargo.toml` (forwarded in `fret-data`, `fret-widgets`, and `fret-host`, default OFF) and verify `cargo check -p fret-core --features complex-scripts` passes.

---

## Part A (`P1`): Isolated Cross-Framework Benchmark Suite (`benches/fret-bench/`) & Profile-Driven Optimizations

### 1. Standardized Workloads (`B1`–`B7`) Across Peer Frameworks
Create an isolated `[workspace]` under `benches/fret-bench/` (added to root `Cargo.toml` `exclude`) comparing **Fret** head-to-head against **`egui`**, **`slint`**, and **`gpui`** (note clearly in the report if any peer crate requires a specific feature/toolchain constraint or skips a workload that it cannot run headless):
- **`B1`** 10k nodes + 2k text — 1 local paint update (steady retained efficiency & 0-alloc gate);
- **`B2`** 10k nodes + 2k text — contained text edit + glyph reshape + batch reorder;
- **`B3`** 10k-row list — selection move (`row[i] -> row[j]`, `O(1)` 2-node selector fanout vs `O(N)` rebuild);
- **`B4`** 100k-row variable-height list / 2D grid continuous scroll (constant `NodePool` + 120fps frame times);
- **`B5`** 500-node nested Flex/Grid + wrapped text viewport resize (incremental `taffy` + `parley` cache hit rate);
- **`B6`** 1,000-node deep diamond reactive DAG flush (topological `rank` + equality cutoff);
- **`B7`** 500-node live `.fret` hot-reload latency (parse + reconcile preserving focus/scroll/drafts vs peer rebuild baseline).

Emit reproducible JSON + Markdown tables (`benches/fret-bench/RESULTS.md`) reporting: `median`/`p95`/`p99` CPU ms, Rust heap allocations (`allocation-counter`), GPU draw calls, uploaded bytes, resident RSS, plus cold compile time, 1-line edit incremental build/reload latency, and stripped release binary size.

### 2. Profile-Driven Core Optimizations (Strictly Evidence-Gated)
Only land core optimizations proven by before/after `B1`–`B7` numbers while staying within `W3` LOC caps:
- 2–4 slot `glyph_pins` ring in `fret-wgpu` for 0 steady-frame heap allocations under multi-frame pipelined GPU submits (without `device.poll(Wait)`);
- Remove unnecessary `Pipeline::External` batch barrier when `ExternalTexture` shares standard premultiplied shader clipping;
- Delta/overlay journal for `DataStore::draft()` **only** if `B6`/`B7` proves `StoreState::clone()` is a real bottleneck at 1k–10k paths;
- Any additional hot-path cache-locality or allocation trim directly justified by `B1`–`B7`.

---

## Part B (`P2`): `virtualizer` Alignment, Headless `fret-table` / `fret-grid` & DX Kits (`kits/`)

Create an isolated `[workspace]` under `kits/` (added to root `Cargo.toml` `exclude`), keeping all 6 core crates clean:

1. **`Latias94/virtualizer` (+ `virtualizer-adapter`) Evaluation & Integration**:
   - Evaluate crates.io `virtualizer` / `virtualizer-adapter` against 3 gates: (a) zero `unsafe` + clean `wasm32-unknown-unknown`, (b) monotonic non-drifting variable-size prefix math under repeated point resizes, (c) feature coverage (`lanes`, `sticky_headers`, `pinned_indices`, `ScrollAnchor::End`).
   - Use `virtualizer` as the geometry engine in `fret-table` and `fret-grid` (and optionally replace `fret-widgets/src/virtual_list.rs`'s inline `SegmentTree` only if all 3 gates pass cleanly without regressing existing `fret-widgets` tests; otherwise document the exact gaps cleanly in `kits/README.md` while building `fret-table`/`fret-grid` over `VirtualAxis` + `virtualizer`).
2. **`kits/fret-table`** (TanStack Table "Brain vs Body" functional pipeline):
   - Pure headless pipeline: `RawData -> Filter -> Sort -> Group / TreeExpand -> ColumnPin -> Dual-Axis Virtualizer -> Visible Window`.
   - Column defs (`size`, `min/max`, interactive divider resize via `PointerCapture`, visibility toggle, left/right pinning), multi-column sorting, row/cell selection (`SelectionModel`), `CustomTagSpec` + `MountDelta` integration, zero visual styles in Rust.
3. **`kits/fret-grid`** (2D virtualized asset browser & RPG inventory grid):
   - Responsive lane grid (`lanes = floor(viewport_w / tile_w)`) and arbitrary `R × C` dual-axis grid, `DragSession` item transfer/reorder, marquee selection, sticky category headers, `CustomTagSpec` + `MountDelta`, zero visual styles in Rust.
4. **DX Companion Crates (`kits/`)**:
   - **`kits/fret-test`**: Standalone Flutter-grade headless `FretTester` (`pump(dt)`, `pump_until_settled()`, semantic/key `Finder`, `warn_if_missed` hit-test verified clicks/drags, L1–L4 `Rgba8UnormSrgb` golden PNG runner, optional `ddmin` shrinker).
   - **`kits/fret-derive`**: `#[derive(UiReflect)]` proc-macro emitting `UiSchema` + `UiReflect` impls.
   - **`kits/fret-bindgen`**: Manifest-only generator reading `UiBlueprint::extract_manifest()` to emit typed `PathKey<T>` / `ActionId` Rust handles (preserving 0ms `.fret` hot-reload).
   - **`kits/fret-fluent`**: Zero-alloc `fluent-rs` adapter implementing `fret_data::Localizer` with plural/variable formatting tests.

---

## Part C (`P3`): Official Pure-`.fret` Component Registries (`registries/`)

Follow the 3-layer separation from [ADR-0010](../adr/0010-performance-registries-and-non-goals.md) with **zero visual design-system code in Rust** and **100% binding to the 36 Canonical Semantic Tokens** (supporting both `@fret-ui/...` `import` and copy-into-project ownership):

1. **`registries/fret-ui-app/`** (Modern Crisp Desktop, WebGPU & Tool UI):
   - Light / Dark / High-Contrast token themes (`themes/{light,dark,high-contrast}.fret`) + RTL-ready logical edges (`padding-start`/`padding-end`).
   - Particles: `button.fret`, `badge.fret`, `card.fret`, `field.fret` (`Input`/`NumberField`), `checkbox.fret`, `switch.fret`, `slider.fret`, `select.fret`, `dialog.fret`, `popover.fret`, `tooltip.fret`, `menu.fret`, `tabs.fret`, `accordion.fret`, `toast.fret`, `command_palette.fret`, plus `data_table.fret` & `data_grid.fret` skins for `fret-table`/`fret-grid`.
2. **`registries/fret-ui-studio/`** (High-Density Pro-Editor / DCC / Game Engine UI):
   - Compact 22–26px rows, 1px hairline dividers, tabular `font.mono` readouts, Light/Dark Studio themes.
   - Particles: `inspector_section.fret`, `property_row.fret`, `scrub_number.fret`, `vec3_row.fret`, `tree_outliner.fret`, `asset_grid.fret`, `log_console.fret`, `dock_tab_bar.fret`, `tool_strip.fret`, `status_bar.fret`.
3. **Automated Verification (via `kits/fret-test`)**:
   - Every `.fret` file in `registries/fret-ui-app/` and `registries/fret-ui-studio/` parses, validates against the 36 Canonical Semantic Tokens, hot-reloads cleanly, and passes L1 (a11y/focus/semantics), L2 (actions & cue isolation), and L4 (sRGB golden PNG across Light, Dark, and RTL) tests.

---

## Final Verification Gates

1. **Core workspace (all 7 gates)**:
   - `cargo fmt --all -- --check`
   - `cargo test --workspace && cargo test -p fret-wgpu --features vello && cargo test -p fret-host --features vello`
   - `cargo clippy --workspace --all-targets -- -D warnings && cargo clippy -p fret-wgpu --all-targets --features vello -- -D warnings && cargo clippy -p fret-host --all-targets --features vello -- -D warnings`
   - `python3 tools/check_boundaries.py` (`fret-core <= 5,650`, `fret-data <= 4,550`, `fret-host <= 3,150`, `WGSL <= 5`, `ADRs <= 12`)
   - Compilation:
     - `cargo check -p fret-core --features complex-scripts && cargo check -p fret-host --features complex-scripts`
     - `cargo check --target wasm32-unknown-unknown -p fret-render -p fret-core -p fret-data -p fret-wgpu -p fret-widgets && cargo check --target wasm32-unknown-unknown -p fret-wgpu --features vello && cargo check --target wasm32-unknown-unknown -p fret-wgpu --example embedded_3d_sandbox`
   - `RUSTDOCFLAGS="-D warnings" cargo doc --workspace --no-deps`
   - `cargo publish --workspace --dry-run` (verifying `LICENSE-MIT`, `LICENSE-APACHE`, and `README.md` inside every `.crate` archive)
2. **Isolated workspaces**:
   - `cargo test --manifest-path kits/Cargo.toml --workspace` & `cargo clippy --manifest-path kits/Cargo.toml --workspace --all-targets -- -D warnings`
   - Reproducible benchmark run in `benches/fret-bench/` with saved `benches/fret-bench/RESULTS.md`.
3. Update `docs/development-plan.md` marking `W4` `[DONE]`.

### Verification record

The seven core gates passed on Apple M4 with Metal and Rust 1.100.0. The publish dry run used a
fresh `CARGO_TARGET_DIR` after Cargo reused artifacts for older archives with the same version.
All six resulting `.crate` archives contain byte-identical copies of `LICENSE-MIT`,
`LICENSE-APACHE`, and the workspace `README.md`. The kits passed tests and Clippy, including
eight sRGB golden comparisons (seven registry fixtures and one tile). `fret-table` and
`fret-grid` also passed the wasm32 check.

The dedicated 10k paint gate passed three consecutive runs at 0.324–0.468 ms p95 with two draws
and zero Rust allocations through instance preparation. The separate four-framework report uses
its own scenes and timing phases. [Benchmark results](../../benches/fret-bench/RESULTS.md)
