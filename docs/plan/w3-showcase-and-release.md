# Plan `W3` (`W2-Fix + M7`): W2 Security & Host Hardening, 3-Crate Compression, Flagship Showcases (Native + WebGPU), Integration Guide & `0.2.0` Release Gate

- **Status**: `[NEXT]`
- **Owning ADRs**: [ADR-0001](../adr/0001-hostless-topology-and-budgets.md), [ADR-0004](../adr/0004-drawlist-and-lean-wgpu-pipeline.md), [ADR-0005](../adr/0005-incremental-layout-text-ime-and-a11y.md), [ADR-0008](../adr/0008-theming-i18n-assets-and-sandbox.md), [ADR-0009](../adr/0009-extension-boundaries-testing-macros-and-ecosystem.md)
- **Target Files**:
  - `Cargo.toml`, `crates/*/Cargo.toml` (crates.io metadata, centralize `fret-widgets` & shared dev-deps, `vello_gpu` shader feature flags)
  - `crates/fret-core/src/{text.rs,tree.rs,input.rs,behaviors.rs,layout.rs,semantics.rs}`
  - `crates/fret-data/src/{sandbox.rs,patch.rs,store.rs,expr.rs,blueprint.rs,motion.rs,asset.rs,value.rs}`
  - `crates/fret-host/src/{session.rs,dock.rs,a11y.rs,hot_reload/{atlas.rs,fs.rs}}`
  - `crates/fret-wgpu/src/{vello_layer.rs,atlas.rs}`, `crates/fret-wgpu/tests/{support/{golden.rs,headless.rs},headless.rs,vello_layer.rs,goldens/}`
  - `crates/fret-widgets/src/inspector.rs`, `crates/fret-widgets/tests/visual_inspector.rs`
  - `examples/`, `docs/engine-integration.md`, `README.md`

---

## Part 0: `W2` Security & Correctness Hardening + 3-Crate LOC Compression

### 0A. Fix All 4 `[P0]` Ship-Stoppers
1. **Native keyboard character typing in `HostSession` (`crates/fret-host/src/session.rs:1443-1464`)**:
   - In `winit 0.30`, non-IME ASCII/digit/punctuation typing arrives via `WindowEvent::KeyboardInput { event.text }`, not `Ime::Commit`. On `ElementState::Pressed` (when not handled by clipboard/keymap/editing command, not composing, and `!(ctrl || meta)` while preserving AltGr/Option text), emit `InputEvent::TextCommit(text)` filtering out control chars (`!c.is_control()`).
2. **AccessKit 256-grapheme `u8` wraparound infinite loop (`crates/fret-core/src/text.rs:1175`, `crates/fret-host/tests/a11y.rs`)**:
   - Change `clusters.chunks(256)` to `clusters.chunks(usize::from(u8::MAX))` (`255`) so end-of-run `character_index` (`<= 255`) never wraps `256usize as u8 == 0u8` inside `accesskit_consumer`'s `word_starts.binary_search`, and add a regression test stepping words across a 255-grapheme run boundary.
3. **Sandbox exponential "Billion Laughs" string OOM bomb (`crates/fret-data/src/{sandbox.rs,patch.rs,expr.rs}`)**:
   - Enforce `SandboxLimits::max_string_bytes` inside `EvalScratch::eval` (`Format`/`Localize` output) before appending past the cap, AND validate evaluated `state` defaults in `Expansion::install` against `SandboxLimit::StringBytes`.
4. **Sandbox arbitrary GPU `TextureId` forging (`crates/fret-data/src/sandbox.rs:354-367`)**:
   - Reject raw `UiValue::Texture(_)` literals in `Sandbox::scan` / `SandboxLimits::value` so untrusted mounts can only obtain textures through allowlisted `readable_host_paths` (preventing unauthorized sampling of host 3D viewports or Vello offscreen surfaces).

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

## Part A: Three Flagship Showcase Demos (Native + WebGPU)

1. **Game HUD + `WorldSpace3D` Diegetic UI + Custom WGSL + Additive Particle Vertex-Pull + Theme/Locale Hot-Swap**
   - Runs natively on desktop AND compiles cleanly to **`wasm32-unknown-unknown` WebGPU** (with a minimal browser/WASM entry example + instructions in `examples/README.md`).
   - Showcases 9-slice atlas, custom WGSL glow/cooldown, single-draw additive UI particles (`vertex_count`), `WorldSpace3D` raycast with `WorldUiHit` depth occlusion, gamepad `SpatialNav`, `UiCue` feedback, and live theme + `Localizer` RTL/locale switching.
2. **0ms `.fret` Live Hot-Reload + Self-Hosted Visual UI Inspector**
   - Live `.fret`/theme/WGSL editing preserving focus, scroll, and draft state (`< 16 ms`) paired with toggleable Visual Inspector (`DEBUG_OVERLAY`, click-to-pick, 4-layer box-model, live `CoreFrameStats` + `batch_breaks` HUD, `:hover`/`:focus`/`:active` toggles, `PatchOp` edit + valid KDL diff export).
3. **Zero-Copy 3D Engine Editor**
   - Upgrades `crates/fret-host/examples/editor` with `dockspace` multi-window tear-out, native keyboard typing in `UiReflect` Inspector + single-step Undo, 10k Scene Hierarchy, 100k streaming `ScrollAnchor::End` Console, and optional `--features vello` multi-layer vector curve overlay in one `CommandEncoder`.

---

## Part B: Engine Integration Guide & `0.2.0` Release Gate

### 1. Engine Interop & Ecosystem Integration Guide (`docs/engine-integration.md`)
Concise ~300-LOC reference adapter blueprint covering:
- Embedding Fret into `nara` or custom `wgpu` engines (4-stage frame loop, `LockOwner` / `EngineCapture` / `WorldUiHit` click arbitration, `ExternalTextureDesc` GPU leases);
- `fluent-rs` `Localizer` adapter (~35 LOC);
- External custom kits (`fret-nodes`, `fret-table`, `RadialMenu` via `MaterialDesc` + `MountDelta` + `VirtualAxis` + 36 Canonical Semantic Tokens + `@<pkg>/...` URIs);
- Bidirectional RenderTextures, curved 3D mesh UV input, VR/XR multi-eye stereo rendering, Spine2D/Live2D hooks, and `vello_gpu` pre-pass compositing.

### 2. Packaging Polish & `0.2.0` Release Gate
- Populate crates.io metadata across `Cargo.toml` and all 6 core crates (`description`, `license`, `repository`, `documentation`, `readme`, `keywords`, `categories`) and refresh root `README.md` with accurate capabilities, architecture diagram, and showcase run commands.
- Verify EVERY release gate passes cleanly:
  1. `cargo fmt --all -- --check`
  2. `cargo test --workspace` AND `cargo test -p fret-wgpu --features vello`
  3. `cargo clippy --workspace --all-targets -- -D warnings` AND `cargo clippy -p fret-wgpu --all-targets --features vello -- -D warnings`
  4. `python3 tools/check_boundaries.py` (with `fret-core <= 5,650`, `fret-data <= 4,550`, `fret-host <= 3,150`, `<= 5` WGSL, `<= 12` ADRs)
  5. `cargo check --target wasm32-unknown-unknown -p fret-render -p fret-core -p fret-data -p fret-wgpu -p fret-widgets` AND `cargo check --target wasm32-unknown-unknown -p fret-wgpu --features vello`
  6. `cargo doc --workspace --no-deps` (zero broken intra-doc links or rustdoc warnings)
  7. `cargo publish --dry-run` verified cleanly (or workspace packaging `cargo package --list` / dependency-order dry-run verification) for all 6 crates: `fret-render` → `fret-core` → `fret-data` → `fret-wgpu` → `fret-widgets` → `fret-host`.
- Mark `W2` and `W3` `[DONE]` in `docs/development-plan.md`.
