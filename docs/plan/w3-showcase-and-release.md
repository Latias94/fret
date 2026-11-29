# Plan `W3` (`W2-Fix + M7`): W2 Security & Host Hardening, 3-Crate Compression, Flagship Showcases (Native + WebGPU), Integration Guide & `0.2.0` Release Gate

- **Status**: `[DONE]`
- **Owning ADRs**: [ADR-0001](../adr/0001-hostless-topology-and-budgets.md), [ADR-0004](../adr/0004-drawlist-and-lean-wgpu-pipeline.md), [ADR-0005](../adr/0005-incremental-layout-text-ime-and-a11y.md), [ADR-0008](../adr/0008-theming-i18n-assets-and-sandbox.md), [ADR-0009](../adr/0009-extension-boundaries-testing-macros-and-ecosystem.md), [ADR-0010](../adr/0010-performance-registries-and-non-goals.md)
- **Target Files**:
  - `Cargo.toml`, `crates/*/Cargo.toml` (crates.io metadata, centralize `fret-widgets` & shared dev-deps, `vello_gpu` shader feature flags, optional `fret-host` `vello = ["fret-wgpu/vello"]` forwarding feature)
  - `crates/fret-core/src/{text.rs,tree.rs,input.rs,behaviors.rs,layout.rs,semantics.rs}`
  - `crates/fret-data/src/{sandbox.rs,patch.rs,store.rs,expr.rs,blueprint.rs,motion.rs,asset.rs,value.rs}`
  - `crates/fret-host/src/{session.rs,dock.rs,a11y.rs,hot_reload/{atlas.rs,fs.rs}}`
  - `crates/fret-wgpu/src/{vello_layer.rs,atlas.rs}`, `crates/fret-wgpu/tests/{support/{golden.rs,headless.rs},headless.rs,vello_layer.rs,goldens/}`
  - `crates/fret-widgets/src/inspector.rs`, `crates/fret-widgets/tests/visual_inspector.rs`
  - `crates/fret-wgpu/examples/embedded_3d_sandbox.rs`, `crates/fret-host/examples/{live_hud,editor}/`, `examples/`, `docs/engine-integration.md`, `README.md`

> [!IMPORTANT]
> **Mechanical Guardrail Reminders for `W3`**:
> - **Do NOT place showcase `.wgsl` files inside `crates/fret-wgpu/`** — `tools/check_boundaries.py` counts every `*.wgsl` under `crates/fret-wgpu/` against the `5`-file built-in shader cap (`4 / 5` currently used in `crates/fret-wgpu/src/shaders/`). Place custom example shaders in top-level `examples/` (e.g. `examples/hud_glow.wgsl`, `examples/hud_particles.wgsl`).
> - **Do NOT add a 7th workspace crate** — upgrade the 3 existing examples in place (`embedded_3d_sandbox`, `live_hud`, `editor`).
> - **Keep `vello_gpu` strictly opt-in** behind `--features vello` with zero default dependency impact.

---

## Part 0: `W2` Security & Correctness Hardening + 3-Crate LOC Compression

### 0A. Fix All 4 `[P0]` Ship-Stoppers (Each With Dedicated Regression Test)
1. **Native keyboard character typing in `HostSession` (`crates/fret-host/src/session.rs:1443-1464`)**:
   - In `winit 0.30`, non-IME ASCII/digit/punctuation typing arrives via `WindowEvent::KeyboardInput { event.text }`, not `Ime::Commit`. On `ElementState::Pressed` (when not handled by clipboard/keymap/editing command, not composing, and `!(ctrl || meta)` while preserving AltGr/Option text), emit `InputEvent::TextCommit(text)` filtering out control chars (`!c.is_control()`).
   - **Regression test**: verify printable ASCII/digit/punctuation keyboard events emit `TextCommit` into a focused text field, Ctrl/Meta shortcuts & control chars do not, and active IME preedit suppresses duplicate raw commits.
2. **AccessKit 255-grapheme `u8` wraparound infinite loop (`crates/fret-core/src/text.rs:1175`, `crates/fret-host/tests/a11y.rs`)**:
   - Change `clusters.chunks(256)` to `clusters.chunks(usize::from(u8::MAX))` (`255`, matching [ADR-0005](../adr/0005-incremental-layout-text-ime-and-a11y.md)) so end-of-run `character_index` (`<= 255`) never wraps `256usize as u8 == 0u8` inside `accesskit_consumer`'s `word_starts.binary_search`.
   - **Regression test**: step words forward/backward across a `> 255`-grapheme text node through `accesskit_consumer` and assert bounded termination and exact word boundaries.
3. **Sandbox exponential "Billion Laughs" string OOM bomb (`crates/fret-data/src/{sandbox.rs,patch.rs,expr.rs}`)**:
   - Enforce `SandboxLimits::max_string_bytes` inside `EvalScratch::eval` (`Format`/`Localize` output) before appending past the cap, AND validate evaluated `state` defaults in `Expansion::install` against `SandboxLimit::StringBytes`.
   - **Regression test**: chained doubling `state`/`Format` expressions abort cleanly with `SandboxLimit::StringBytes` without allocating unbounded memory.
4. **Sandbox arbitrary GPU `TextureId` forging (`crates/fret-data/src/sandbox.rs:354-367`)**:
   - Reject raw `UiValue::Texture(_)` literals in `Sandbox::scan` / `SandboxLimits::value` so untrusted mounts can only obtain textures through allowlisted `readable_host_paths` (preventing unauthorized sampling of host 3D viewports or Vello offscreen surfaces).
   - **Regression test**: untrusted blueprint/`PatchOp` carrying a raw `UiValue::Texture(TextureId(_))` literal is rejected while an allowlisted `readable_host_paths` texture binding succeeds.

### 0B. Fix High-Priority `[P1]` Issues
- **`fret-host` & `fret-core`**:
  - Separate window-move drags from ordinary intra-tree drags in `HostSession::detach_drag` (`session.rs:1123-1156`): only toggle `set_cursor_hittest(false)` for actively dragged floating windows, route floating drops through `dock.destination_through`, and cancel abandoned desktop drops / restore `passthrough(w, false)` via `DeviceEvent::Button` or focus loss across all host windows.
  - Restore `KeepLifecycle::Destroy` sibling tabs via `app.restore_tab(next)` when the active sibling moves out (`session.rs:860-882`); on `drop_frame`, clear `prepared = None` and `request_redraw()` on any other live window whose `active == Some(surface)` (`session.rs:892-908`).
  - Mark `DirtyFlags::A11Y` on `overflow` and `clip_children` updates (`fret-core/src/tree.rs:239-242`) and on `set_text_editing(id, true)` (`text.rs:731-738`).
- **`fret-wgpu` (`vello` + golden/headless)**:
  - Add scoped multi-layer pre-pass batching (`let mut prepass = layers.begin_prepass(); prepass.render(&mut encoder, ...); prepass.external_texture(clean_id); prepass.submitted(&submission);`) in `vello_layer.rs` so hosts record N dirty vector layers into one frame `CommandEncoder` and one `queue.submit()`.
  - Enable zero-dep `vello_gpu` shader features (`["wgpu", "blurred_rounded_rect", "full_image_support", "gradient_sweep"]`) in `crates/fret-wgpu/Cargo.toml:24` so re-exported `vello_gpu::Scene` never panics at runtime; add `InvalidSize`, scale-up resize, and multi-layer/opacity tests in `tests/vello_layer.rs`.
  - Upgrade L4 golden harness (`tests/support/golden.rs`, `tests/support/headless.rs`): render goldens in `Rgba8UnormSrgb` (not linear `Rgba8Unorm`), wire `prepare_with_fonts` + pinned bundled fonts (`ttf_noto_sans` / `font_test_data::AHEM`), add `max_diff_percent: f32` alongside `max_channel_delta: u8` + amplified diff output, upgrade `offscreen_ui.png` to cover rounded SDF quads + borders + pinned text, add Flutter-style `warn_if_missed` hit-test verified click/drag helpers in `Headless`, and verify `SECRET` redaction in `check_a11y_invariants`.
- **`fret-data` & `fret-widgets`**:
  - Fix `VisualInspector` `"Focus"` button to toggle `PseudoState::FOCUSED | PseudoState::FOCUS_VISIBLE` together (`inspector.rs:1036-1038`); write a proper KDL v2 string escaper in `export_diff` (no Rust `{:?}` `\'`/`\0`), forbid editing `id`/`key` & multiline literals, dedup normalized aliases (`bg` vs `background`), and reset `fret.visual.*` paths on reopen.
  - Fix `PatchOp::SetLocalState`/`SetComputed`/`UpsertStyle` on non-zero `file_id` blueprints (match by canonical namespace/name) and normalize property aliases in `PatchOp::UpdateProps`; accumulate `node.entries.len()` and per-iteration `for` `self.visits` under `SandboxLimits`; validate `manifest.assets` (including `cue-*`) in `Sandbox::validate` and set `SemanticsFlags::CONFIRM_REQUIRED` on confirmation-gated actions.
  - Centralize `fret-widgets` and shared dev-deps (`png`, `ttf-noto-sans`, `font-test-data`) in root `Cargo.toml`.

### 0C. 3-Crate LOC Compression (Reclaim Healthy Maintenance Margin)
- **`fret-core`**: **`5,997 → ≤ 5,650 / 6,000 LOC`** (compact `records!`/`accessors!` in `input.rs`, `behaviors.rs`, `text.rs`, `tree.rs`, `layout.rs`, `semantics.rs`).
- **`fret-data`**: **`4,992 → ≤ 4,550 / 5,000 LOC`** (shared `check_limit` & `mount_internal` in `patch.rs`, `issue`/`accessors!` in `sandbox.rs`, tighten `blueprint.rs`, `store.rs`, `expr.rs`, `motion.rs`).
- **`fret-host`**: **`3,499 → ≤ 3,150 / 3,500 LOC`** (crate-local `records!`/`accessors!`, `live_window` helper, compact key/role match tables in `session.rs`, `dock.rs`, `a11y.rs`, `hot_reload/atlas.rs`).

---

## Part A: Upgrade the 3 Flagship Showcase Demos (Native + WebGPU)

Upgrade the 3 existing examples in place (no redundant duplicate binaries) and document exact run, headless acceptance, and WASM/WebGPU build commands in `examples/README.md`:

1. **Demo 1 — Game HUD + `WorldSpace3D` Diegetic UI + Custom WGSL + Additive Particles + WebGPU (`crates/fret-wgpu/examples/embedded_3d_sandbox.rs`, custom shaders in `examples/`)**:
   - Showcases 9-slice atlas HUD, custom WGSL glow/cooldown, single-draw additive vertex-pulled UI particles (`vertex_count != 4`, shader in `examples/hud_particles.wgsl`), `WorldSpace3D` raycast with `WorldUiHit` depth occlusion against 3D geometry, gamepad `SpatialNav`, `UiCue` feedback, and live theme + `Localizer` RTL/locale switching.
   - Preserve `--headless` offscreen GPU verification.
   - Structure the scene/UI update & render core so `cargo check --target wasm32-unknown-unknown -p fret-wgpu --example embedded_3d_sandbox` compiles cleanly (with a clean `wasm32` WebGPU surface entry or `wasm32`-compilable showcase harness + browser setup instructions in `examples/README.md`).
2. **Demo 2 — 0ms `.fret` Live Hot-Reload + Self-Hosted Visual UI Inspector (`crates/fret-host/examples/live_hud/`, `examples/hud.fret`, `examples/hud_glow.wgsl`)**:
   - Keeps `< 16 ms` live `.fret`/theme/WGSL/atlas editing preserving focus, scroll, cooldowns, and drafts, paired with a toggleable (`F12`) **Visual UI Inspector** (`DEBUG_OVERLAY`, click-to-pick, 4-layer box-model highlight, live `CoreFrameStats` + `batch_breaks` HUD, `:hover`/`:focus`/`:active` toggles, `PatchOp` live edit + valid KDL v2 diff export).
   - Extend `--headless` / `--headless-input` acceptance tests to verify Visual Inspector toggle, click-pick, live `PatchOp` edit, and valid KDL v2 export.
3. **Demo 3 — Zero-Copy 3D Engine Editor (`crates/fret-host/examples/editor/`, `examples/editor.fret`)**:
   - Exercises real native keyboard typing in the `UiReflect` Inspector + single-step Undo coalescing, `dockspace` multi-window tear-out (`detach_drag` passthrough + `destination_through`), 10k Scene Hierarchy, 100k streaming `ScrollAnchor::End` Console, and optional `--features vello` multi-layer vector curve overlay rendered into one `CommandEncoder` via `VelloLayerRenderer::begin_prepass()`.
   - Preserve and extend headless verification (covering keyboard input + Undo + optional `vello` prepass).

---

## Part B: Engine Integration Guide & `0.2.0` Release Gate

### 1. Engine Interop & Ecosystem Integration Guide (`docs/engine-integration.md`)
Concise ~300-LOC reference adapter blueprint covering:
- Embedding Fret into custom `wgpu` game/3D engines (4-stage frame loop, `LockOwner` / `EngineCapture` / `WorldUiHit` click arbitration, `ExternalTextureDesc` GPU leases);
- `fluent-rs` `Localizer` adapter (~35 LOC);
- External custom kits (`fret-table`, `fret-grid`, `fret-nodes`, `RadialMenu`, and official `.fret` registries `fret-ui-app` / `fret-ui-studio` via `MaterialDesc` + `MountDelta` + `VirtualAxis` + 36 Canonical Semantic Tokens + `@<pkg>/...` URIs);
- Bidirectional RenderTextures, curved 3D mesh UV input, VR/XR multi-eye stereo rendering, Spine2D/Live2D hooks, and `vello_gpu` multi-layer pre-pass compositing.

### 2. Packaging Polish & `0.2.0` Release Gate
- Populate crates.io metadata across `Cargo.toml` and all 6 core crates (`description`, `license`, `repository`, `documentation`, `readme`, `keywords`, `categories`) and refresh root `README.md` with accurate flagship showcase commands and `docs/engine-integration.md` link.
- Verify EVERY release gate passes cleanly:
  1. `cargo fmt --all -- --check`
  2. `cargo test --workspace` AND `cargo test -p fret-wgpu --features vello`
  3. `cargo clippy --workspace --all-targets -- -D warnings` AND `cargo clippy -p fret-wgpu --all-targets --features vello -- -D warnings`
  4. `python3 tools/check_boundaries.py` (with `fret-core <= 5,650`, `fret-data <= 4,550`, `fret-host <= 3,150`, `<= 5` WGSL, `<= 12` ADRs)
  5. `cargo check --target wasm32-unknown-unknown -p fret-render -p fret-core -p fret-data -p fret-wgpu -p fret-widgets`, `cargo check --target wasm32-unknown-unknown -p fret-wgpu --features vello`, AND `cargo check --target wasm32-unknown-unknown -p fret-wgpu --example embedded_3d_sandbox`
  6. `cargo doc --workspace --no-deps` (zero broken intra-doc links or rustdoc warnings)
  7. Run `cargo publish --workspace --dry-run` (or, if offline in sandbox without crates.io index access, run `cargo package --workspace --allow-dirty --no-verify` + `cargo package --list` across all 6 crates in dependency order `fret-render` → `fret-core` → `fret-data` → `fret-wgpu` → `fret-widgets` → `fret-host`, and report explicitly which check ran).
- Mark `W3` `[DONE]` in `docs/development-plan.md`.
