# Plan `W11`: Production Docking, OS Env / Clipboard / DevTools, `kits/` Hardening, Deep Reflection & `v0.1.0` Public Launch

- **Status**: `[PLANNED]`
- **Prerequisite**: `W10` (`[DONE]`)
- **Owning ADRs**: [ADR-0001](../adr/0001-hostless-topology-and-budgets.md), [ADR-0002](../adr/0002-three-tier-state-and-reactive-bindings.md), [ADR-0009](../adr/0009-extension-boundaries-testing-macros-and-ecosystem.md), [ADR-0010](../adr/0010-performance-registries-and-non-goals.md)
- **Reference Patterns**: `repo-ref/dockview`, `repo-ref/egui_docking`, `repo-ref/Fyrox` (`dock/config.rs`, `editor/src/command/mod.rs`), `repo-ref/makepad` (`dock.rs`), `repo-ref/virtual`, `repo-ref/nara` (`ADR-007`, `field_draft.rs`)

> [!IMPORTANT]
> Execute cleanly `Part 1 -> Part 4` on `main`, landing **one clean, independently verified commit per Part**.

---

## Part 1: Production Multi-Window `Dockspace` Fixes & Serializable Workspace Layout Tree (`fret-host`)

1. **Close all 6 `[P0]` & 5 `[P1]` docking bugs (`crates/fret-host/src/dock.rs`, `crates/fret-host/src/session/{driver.rs,window.rs}`)**:
   - **macOS cross-window `Drag::Transfer` (`driver.rs:511-522`)**: Route `Drag::Transfer` through `native_drop_target(&self.session, source)` (matching `Drag::Floating`) so cross-window item drags (`fret-grid`, tabs, assets) complete reliably on macOS & implicit-grab X11/Wayland!
   - **Wayland `Drag::Floating` (`driver.rs:498-586`, `window.rs:190-213`)**: Handle Wayland lack of global window coordinates / `DeviceEvent::Button` gracefully (e.g., Wayland `drag_window()` / explicit pointer-surface drop handoff + committing surface before acknowledging `PointerPassthroughAck::Applied`, and retrying transient `PointerPassthrough::Unknown`).
   - **`PRIMARY` last-tab tear-out zombie fix (`driver.rs:236-250,471-484`, `dock.rs:274-278`)**: Clear swapchain to background (or empty-workspace placeholder) when `PRIMARY.active == None`, and route `Dockspace::destination` by `HostWindowId` so an empty `PRIMARY` window accepts drag-back drops!
   - **`0×0` / occluded presentation deadlock fix (`driver.rs:283-296,677-683`, `dock.rs:292`)**: Abort/settle pending `PresentationTicket` cleanly on `0×0` or `Acquire::Occluded` instead of permanently locking `presenting == true` and swallowing `CloseRequested`.
   - **`PRIMARY` close / `HostCommand::Exit` teardown (`driver.rs:197-199`, `window.rs:259-271`)**: Run `app.on_close` and `self.suspend(..., true)` across all floating child windows' surfaces before shutting down (honoring unsaved-document close vetoes and cleaning `DataStore` tree registrations!).
   - **Non-re-entrant `settle_frame` (`driver.rs:201-257`)**: Queue commands emitted by `suspend()` and execute them *after* `settle_frame` finishes detaching sources, retiring empty windows, and restoring focus.
   - **Fix `P1` state bugs**: Clear stale `window.pending` when `Show` returns to the already-active surface; detach `KeepLifecycle::Destroy` tabs from `dock.surfaces(window)` when `restore_tab() == None`; allow floating window repositioning (`set_outer_position`), hover drop preview, right-click cancellation, and drops over non-modal popovers/tooltips; reject `WindowPhase::Staged` as drag source; route `HostCommand` errors to their target `HostWindowId`.
2. **Serializable workspace layout model (`serde`) (`crates/fret-host/src/dock.rs`)**:
   - Replace `BTreeSet<SurfaceId>` with user-ordered tab lists (plus MRU close-fallback successor!) and add a clean `#[derive(Serialize, Deserialize)]` `WorkspaceLayout` descriptor (recursive `DockNode::{Split { axis, ratio, first, second }, Tabs { tabs, active }}` + `FloatingWindowLayout { position, size, maximized, root }`) plus `HostConfig.position: Option<[i32; 2]>` and `HostCommand::Dock` split/insertion placement so editors save and restore workspace layouts across sessions.
3. **Tests**: Cross-window `Drag::Transfer` hits peer window; `PRIMARY` last-tab tear-out clears and accepts drag-back; `0×0`/occluded presentation settles cleanly without blocking `CloseRequested`; `PRIMARY` close honors child window `on_close` veto; `WorkspaceLayout` round-trips via `serde_json` with exact tab order and split ratios.

---

## Part 2: Live OS Environment, Rich Clipboard, Reusable Undo Stack, Visual DevTools & External Widget Ergonomics (`fret-core` + `fret-data` + `fret-widgets` + `fret-host`)

1. **Live OS environment synchronization (`fret-host` + `fret-data`)**:
   - Wire `WindowEvent::ThemeChanged` -> `$env.color-scheme` (`"light"` / `"dark"`), auto-sync `$env.vw`/`$env.vh`/`$env.bp` on resize, detect `$env.high-contrast`, OS `$env.reduced-motion`, OS locale, dynamic `root_font_size`, and `safe_area` insets.
2. **Rich clipboard, Linux primary selection & reusable `EditHistory` Undo/Redo (`fret-core` + `fret-host` + `fret-widgets`)**:
   - Extend host clipboard abstraction to support plain text, RGBA images, HTML, and custom MIME/bytes payloads (enabling `arboard` image support behind a feature or default in `fret-host`), plus Linux X11/Wayland primary selection (middle-click paste).
   - Provide a reusable, zero-bloat `EditHistory` / `TransactionCoalescer` helper (consuming `EditPhase::{Begin, Live, Commit, Cancel}`, command grouping, undo/redo stacks, and configurable history cap) so hosts and external widgets never reinvent undo coalescing.
3. **Runtime Visual DevTools upgrades (`crates/fret-widgets/src/inspector.rs` + `fret-host`)**:
   - Extend `VisualInspector` with toggleable overlays: (a) whole-tree layout wireframe / clip-rect bounds, (b) dirty-invalidation / repaint heatmap (consuming `UiObserver::on_invalidation`), (c) draw-call batch boundary visualizer (consuming `prepare_with_trace` `BatchBreak`s), and (d) interactive tree hierarchy browser (allowing inspection of `pointer-events: none` / `Display::None` nodes), plus a 1-line `HostConfig` / shortcut toggle in `fret-host`.
4. **External widget ergonomic polish (`fret-core` + `fret-data`)**:
   - Allow `CustomTagSpec` to declare default `NodeKind`, focusability, and `SemanticsNode` metadata;
   - Add node-scoped `UiTree::request_anim_frame(id)` tick registration;
   - Add a post-children paint overlay slot on `NodeStyle` / `DrawList` extraction (overlay scrollbars, drop markers, selection marquees, unclipped focus rings) and a coordinate-dependent dynamic cursor hook (inline `RichText` links, split edges).
5. **Tests**: `ThemeChanged(Dark -> Light)` flips `$env.color-scheme` live; `EditHistory` coalesces `Begin -> Live* -> Commit`, reverts on `Cancel`, and supports Undo/Redo/Group; `VisualInspector` wireframe/heatmap/hierarchy picks `pointer-events: none` nodes.

---

## Part 3: `kits/` Production Hardening, Recursive `UiReflect` & Multi-Selection Mixed `BuiltInspector` (`fret-data` + `fret-widgets` + `kits/`)

1. **`kits/fret-table` `[P0]`/`[P1]` fixes**:
   - Paint active sticky group headers ABOVE ordinary data rows (reordering to top/overlay container) and isolate left-pin / clipped-center / right-pin column containers so center cells NEVER bleed over pinned columns!
   - Fix `ScrollAnchor::Start` vs `End` compensation across `row_height` and row-count changes;
   - Eliminate `O(N)` double scans in `select_row` and `R * C` heap-string allocations in `select_cell`, decouple `set_expanded` from full `O(N log N)` filter+sort, avoid unnecessary `SegmentTree` rebuilds in `CenterAxis::resize`, prune `self.toggled` on `set_rows`, preserve active item on `set_selection_mode`, add `move_column` + serializable column layout state + variable row heights + `scroll_to_row`/`scroll_to_column`/`scroll_to_cell` + keyboard/a11y routing + `CursorIcon::ColResize` & right-click resize cancel.
2. **`kits/fret-grid` `[P0]`/`[P1]` fixes**:
   - Allow `Grid::apply_drop` local reorders after a detached-and-resumed drag (`DragDrop.source == None`) and pin the active dragged item so scrolling the source slot offscreen does not abort the drag;
   - Fix horizontal row-major grids to use horizontal drop zones (not `vertical_zones: true`), keep sticky headers below skin overlays (marquee/scrollbars) with `Overflow::Clip`, add click / `Shift+click` range / `Ctrl+click` toggle selection + arrow navigation + `scroll_to_item(key, align)`, anchor first visible item on `set_viewport` lane reflow, replace `O(rows)` `SegmentTree` in `Geometry::flow` with an `O(sections)` prefix table, and add `tree.kind(node).is_none()` pruning in `GridMounts::apply_delta`.
3. **`kits/fret-test` `[P0]`/`[P1]` fixes**:
   - Add configurable `scale_factor` (`set_scale_factor(1.25 | 1.5 | 2.0)`) across layout, paint, and `GoldenRenderer::capture`, sync `font_db_rev` + `$env` viewport tokens inside `pump()` / `set_viewport`, emit hover-in `PointerMove` + multi-step `drag_steps(...)` + modifier-click + `dispatch_input_with_drop`, accept valid `iCCP` sRGB PNGs in `RgbaImage::read_png`, verify `size` & pumped state in `GoldenRenderer::capture`, add `test_id` duplicate & invalid-numeric checks to `check_a11y_invariants`, and upgrade `ddmin` to test both chunks and complements (`O(log N)`).
4. **`kits/fret-derive`, Recursive `UiReflect` & Multi-Selection Mixed `BuiltInspector`**:
   - Extend `FieldKind` & `UiReflect` with `Optional(Box<FieldKind>)`, `List(Box<FieldKind>)`, `Map { key, value }`, and nested `Record(UiSchema)`;
   - Fix `kits/fret-derive` `[P0]`/`[P1]` bugs: support `f32`, `i8/i16/i32/i64/isize`, `u8/u16/u32/u64/usize`, type aliases/parenthesized types, const array lengths, tuple structs, `#[derive(UiReflect)]` on enums + `#[non_exhaustive]` wildcard match, fully qualified type checks (no false-matching shadowed `my_crate::Color`), strict `#[ui(...)]` validation (even with `skip`), hex/octal/binary numeric bounds, reserved-path rejection, alpha `0.0..=1.0` bounds, and clean `::core` UFCS hygiene;
   - Add multi-selection **Shared / Mixed (`Indeterminate`)** inspection & batch Undo-coalesced editing to `BuiltInspector`.

---

## Part 4: Official Registry Visual Redesign (`fret-ui-app` & `fret-ui-studio`), `v0.1.0` Public Launch Alignment, Fresh Benchmarks, Goldens & Release Verification

1. **Redesign `registries/fret-ui-app` (Coss UI Neutral) & `registries/fret-ui-studio` (Graphite Pro-Editor) strictly per [`docs/design-system.md`](../design-system.md) and [ADR-0011](../adr/0011-design-system-ui-state-and-composability.md)**:
   - **2-Tier Token Coexistence**: Upgrade all 5 themes (`app/{dark,light,high-contrast}.fret`, `studio/{dark,light}.fret`) with neutral palettes, translucent hairlines, `rim.highlight`, tinted status backgrounds, and Studio low-fatigue RGB `axis.x`/`y`/`z` tokens — keeping `$app::*` and `$studio::*` density/radius/surface tokens namespace-scoped while both follow root `$env.color-scheme`!
   - **App Priority Spine (`Field` + `InputGroup` + editable `NumberField`)**: Build `Field` to auto-wire `labelled-by` / `described-by` / `aria-invalid` across `Input`, `Select`, and `NumberField` with zero host Rust glue; build `InputGroup` sharing one outer border & `:focus-within` ring; replace `NumberField`'s giant Decrease/Increase buttons with an editable `tabular-nums` box + compact `−`/`+` icon steppers carrying accessible `"Decrease {label}"` / `"Increase {label}"` names and non-destructive invalid drafts with below-field errors!
   - **Studio Priority Spine (`PropertyRow` + Relative/Absolute Multi-Selection)**: Hoist `PropertyRow`'s label column width out of hardcoded `76px` into a shared Inspector-managed reactive path (`inspector.label_width`) driven by a draggable vertical divider (`hit_slop` 6px) so `Vec3Row`, `ColorField`, `AssetReferenceField`, `ScrubNumber`, and long CJK labels stay vertically aligned; wire relative-drag (`+0.10` on `0.20`/`0.60` -> `0.30`/`0.70`) vs absolute-typing (`0.42` -> `0.42`/`0.42`) multi-selection + `Escape` cancel + 1-transaction Undo; enforce unambiguous iconography (**short bar + reset arrow** for override, **diamond** strictly for keyframes, **dashed border** for empty asset slots / drop lines, lock + copy + reason for read-only).
   - **Refactor all 28 components & galleries**: Use compound composable templates (`param` defaults, `...rest`, caller `class` merge, `on-*` forwarding, `part="..."`, container `<button>`), Lucide vector `icon`s, real continuous `Slider`, borderless menu/select/command/checkbox/switch rows, per-side borders & rounded-rect clipping, `tabular-nums`, and proper `line-height`/`letter-spacing`. Redesign `app/gallery.fret` and `studio/gallery.fret` into cohesive showcase layouts, add a **Dual-Registry Same-Window Acceptance Test & Golden** (dark App Project Settings `Dialog` with `36px` controls opened inside a dark Studio Editor window with `26–28px` Inspector rows, verifying simultaneous dark/light switching with zero density bleed!), re-capture all sRGB goldens, verify zero `.notdef` tofu, and update `README.md` hero images!
2. **Version Alignment to `0.1.0`**:
   - Align workspace version in root `Cargo.toml`, `kits/Cargo.toml`, all 7 core crate internal deps (`fret-render`, `fret-core`, `fret-a11y`, `fret-data`, `fret-wgpu`, `fret-widgets`, `fret-host`), `benches/fret-bench/Cargo.toml`, `docs/`, `README.md`, and `CHANGELOG.md` to **`0.1.0`**.
3. **Fresh Benchmarks, Goldens & Showcases**:
   - Re-run `B1`–`B7` benchmarks in `benches/fret-bench/` and regenerate `RESULTS.json` + `RESULTS.md` from one clean run;
   - Re-verify all 7 sRGB registry goldens (`app-{light,dark,rtl,high-contrast}`, `studio-{light,dark,rtl}`);
   - Verify all 3 showcases (`embedded_3d_sandbox`, `live_hud`, `editor --features vello`) both interactively and `--headless`.
4. **Final Packaging & Documentation Audit**:
   - Update `README.md`, `docs/contracts.md`, `docs/architecture.md`, `docs/why-fret.md`, `docs/engine-integration.md`, `docs/fret-language-spec.md`, `skills/fret-authoring/SKILL.md`, and ADRs to match final `v0.1.0`;
   - Run `cargo publish --workspace --dry-run` in a clean target dir and byte-verify `LICENSE-MIT`, `LICENSE-APACHE`, and `README.md` in all 7 core `.crate` tarballs!

---

## Verification Gates

1. `cargo fmt --all -- --check && cargo fmt --manifest-path kits/Cargo.toml --all -- --check`
2. `cargo test --workspace && cargo test -p fret-wgpu --features vello && cargo test -p fret-host --features vello && cargo test -p fret-core --features complex-scripts`
3. `cargo clippy --workspace --all-targets -- -D warnings && cargo clippy -p fret-wgpu --all-targets --features vello -- -D warnings && cargo clippy -p fret-host --all-targets --features vello -- -D warnings`
4. `python3 tools/check_boundaries.py` (7-crate topology, zero proc-macro in core, `WGSL <= 5`)
5. `cargo check --target wasm32-unknown-unknown -p fret-render -p fret-core -p fret-a11y -p fret-data -p fret-wgpu -p fret-widgets && cargo check --target wasm32-unknown-unknown -p fret-wgpu --features vello && cargo check --target wasm32-unknown-unknown -p fret-wgpu --example embedded_3d_sandbox`
6. `RUSTDOCFLAGS="-D warnings" cargo doc --workspace --no-deps`
7. `cargo test --manifest-path kits/Cargo.toml --workspace && cargo test --manifest-path kits/Cargo.toml --no-default-features -p fret-test && cargo test --manifest-path kits/Cargo.toml --no-default-features --features golden -p fret-test && cargo test --manifest-path kits/Cargo.toml -p fret-grid --features registry-goldens && cargo clippy --manifest-path kits/Cargo.toml --workspace --all-targets -- -D warnings`
8. `cargo check --manifest-path benches/fret-bench/Cargo.toml --features fret --bin fret`
9. `cargo publish --workspace --dry-run` (all 7 core crates verified)
10. Mark `W11` `[DONE]` in `docs/development-plan.md`.
