# Plan `W3-Polish`: Close `W3` Review `[P1]`/`[P2]` Edge Cases & Finalize `v0.2.0` Release

- **Status**: `[NEXT]` (small, surgical pre-`v0.2.0` polish pass; executes directly on `main`)
- **Owning ADRs**: [ADR-0001](../adr/0001-hostless-topology-and-budgets.md), [ADR-0004](../adr/0004-drawlist-and-lean-wgpu-pipeline.md), [ADR-0005](../adr/0005-incremental-layout-text-ime-and-a11y.md), [ADR-0007](../adr/0007-unified-input-focus-keymaps-and-dnd.md), [ADR-0010](../adr/0010-performance-registries-and-non-goals.md)
- **LOC Budget Guard**: Stay strictly under `W3` compressed ceilings (`fret-core <= 5,650`, `fret-data <= 4,550`, `fret-host <= 3,150`, `WGSL <= 5`, `ADRs <= 12`).
- **Target Files**:
  - `crates/fret-host/src/session.rs`, `crates/fret-host/examples/live_hud/window.rs`, `crates/fret-host/tests/{keyboard.rs,a11y.rs,dock.rs}`
  - `crates/fret-data/src/expr.rs`, `crates/fret-widgets/src/inspector.rs`, `crates/fret-wgpu/tests/vello_layer.rs`
  - `crates/*/Cargo.toml` (ensure `LICENSE-MIT` and `LICENSE-APACHE` are bundled in every `.crate` tarball)
  - `docs/development-plan.md`

> [!NOTE]
> The 2 doc/packaging `[P1]`s (`docs/engine-integration.md` `viewport_hit` + animation clock, and `README.md` absolute crates.io URLs + accurate `.fret` preview) are already fixed before this unit.

---

## Part 1: Close All 3 Remaining Code `[P1]` Issues (`fret-host`)

1. **Non-macOS `Alt+<char>` suppression & dead `alt_graph` cleanup (`crates/fret-host/src/session.rs:1441-1479`, `crates/fret-host/examples/live_hud/window.rs:174-176`)**:
   - In `winit 0.30.13`, `modifiers.ralt_state()` is always `Unknown` on Windows/X11/Wayland, making the current `alt_graph` check dead code while allowing unbound `LeftAlt + letter` shortcuts to insert stray text into focused text inputs.
   - Fix:
     - On macOS (`cfg!(target_os = "macos")`), allow `Option` (`alt`) printable characters while suppressing `ctrl || meta`;
     - On non-macOS (`!cfg!(target_os = "macos")`), suppress `ctrl || meta || alt` for ordinary `Alt+<char>` shortcuts (note: `winit 0.30` on Windows `LayoutCache::get_agnostic_mods` and Linux XKB `ISO_Level3_Shift` already clear `CONTROL | ALT` when physical `AltGr` produces a printable character; keep the logic clean and free of dead `ralt_state()` code);
     - Filter `is_synthetic == true` on `WindowEvent::KeyboardInput` (`session.rs:1301`) so Windows focus-gain synthetic repeats never double-commit text or re-fire shortcuts.
   - **Regression tests (`crates/fret-host/tests/keyboard.rs`)**: test non-macOS `alt` suppression vs macOS `Option` text commit, `is_synthetic` suppression, `Space`/`Enter`/`Tab`/`Backspace`/`Key::Dead`/`Shift+Key`/`""`, and full `HostSession` clipboard/editing precedence.

2. **Clean up `floating_drag` & click-through state when a window closes/retires/docks mid-drag (`crates/fret-host/src/session.rs:562-594,718-725,1034-1044`)**:
   - Extract a shared cleanup helper invoked from `HostSession::retire`, `HostSession::shutdown`, `Driver::close`, and surface-move transitions:
     - If `floating_drag` or `drag_window` references the closing/retired window or moved surface, clear `floating_drag`/`drag_window`, call `passthrough(id, false)`, restore `DeviceEvents::WhenFocused`, and cancel any active `UiTree` drag cleanly.
   - **Regression test**: verify retiring/closing or docking a floating window mid-`floating_drag` immediately clears click-through and allows subsequent mouse events on remaining windows.

3. **Linux (X11/Wayland) floating dock drop & Wayland passthrough fallback (`crates/fret-host/src/session.rs:485-486,1034-1044,1322-1346`)**:
   - On non-macOS/Windows platforms where OS-level window hit-testing under cursor is unavailable, compute a geometric fallback drop target across live non-source host windows using each window's `outer_position()` / `inner_position()` and `inner_size()` (respecting most-recently-focused window order) when a screen-space cursor position is known, AND ensure Wayland/X11 `CursorLeft` / focus loss / window leave safely restores `passthrough(id, false)` so a floating window can never stay wedged in click-through without `DeviceEvent::Button`.

---

## Part 2: Surgical `[P2]` Cleanups & Tarball License Inclusion

1. **`fret-host/src/session.rs`**:
   - Call `prepass.submitted(&_submission)` (`session.rs:892-899`) immediately after `gpu.queue.submit` before returning any validation error so GPU submission tracking never drifts;
   - Restore `DeviceEvents::WhenFocused` whenever an intra-tree drag ends outside `Mouse::Up` (`session.rs:988-1010`), and fix the 4-space outdent on `session.rs:984`.
2. **`fret-core` / `fret-host` A11y test**:
   - Add a mid-word split case crossing grapheme `255` to `crates/fret-host/tests/a11y.rs` stepped through `accesskit_consumer::Tree`.
3. **`fret-data` / `fret-widgets` / `fret-wgpu` minor polish**:
   - Pre-check `Str` arg lengths against `inputs.max_bytes` before calling `host.format` in `EvalScratch::eval` (`crates/fret-data/src/expr.rs:216-231`);
   - Trim property names (`name.trim()`) in `VisualInspector::visual_property` (`crates/fret-widgets/src/inspector.rs:1250`);
   - Add a mid-prepass `InvalidSize` preservation assertion to `crates/fret-wgpu/tests/vello_layer.rs` verifying an earlier valid layer in the same `VelloPrepass` stays intact.
4. **Bundle `LICENSE-MIT` and `LICENSE-APACHE` in all 6 `.crate` tarballs**:
   - Ensure `cargo package --list -p <crate>` includes both license files for every core crate (`fret-render`, `fret-core`, `fret-data`, `fret-wgpu`, `fret-widgets`, `fret-host`) — e.g., via thin crate-level license files or Cargo `include` rules verified cleanly by `cargo publish --workspace --dry-run`.

---

## Acceptance & Final `v0.2.0` Gate

Run all 7 gates and confirm zero warnings/failures:
1. `cargo fmt --all -- --check`
2. `cargo test --workspace && cargo test -p fret-wgpu --features vello && cargo test -p fret-host --features vello`
3. `cargo clippy --workspace --all-targets -- -D warnings && cargo clippy -p fret-wgpu --all-targets --features vello -- -D warnings && cargo clippy -p fret-host --all-targets --features vello -- -D warnings`
4. `python3 tools/check_boundaries.py` (`fret-core <= 5,650`, `fret-data <= 4,550`, `fret-host <= 3,150`, `WGSL <= 5`, `ADRs <= 12`)
5. `cargo check --target wasm32-unknown-unknown -p fret-render -p fret-core -p fret-data -p fret-wgpu -p fret-widgets && cargo check --target wasm32-unknown-unknown -p fret-wgpu --features vello && cargo check --target wasm32-unknown-unknown -p fret-wgpu --example embedded_3d_sandbox`
6. `RUSTDOCFLAGS="-D warnings" cargo doc --workspace --no-deps`
7. `cargo publish --workspace --dry-run` (and verify `tar -tzf target/package/fret-*-0.2.0.crate` contains `LICENSE-MIT`, `LICENSE-APACHE`, and `README.md`)
8. Mark `W3-Polish` `[DONE]` in `docs/development-plan.md`.
