# Plan `W7-Prep`: `W6-Fix` Closure + `v0.1.0` Public API Foundation (`Send + Sync`, WASM Safety, Semver & Frame-Loop Ergonomics)

- **Status**: `[DONE]`
- **Base Commit**: `58457e4` (`W6-Fix`)
- **Owning ADRs**: [ADR-0001](../adr/0001-hostless-topology-and-budgets.md), [ADR-0002](../adr/0002-three-tier-state-and-reactive-bindings.md), [ADR-0004](../adr/0004-drawlist-and-lean-wgpu-pipeline.md), [ADR-0005](../adr/0005-incremental-layout-text-ime-and-a11y.md), [ADR-0007](../adr/0007-unified-input-focus-keymaps-and-dnd.md), [ADR-0009](../adr/0009-extension-boundaries-testing-macros-and-ecosystem.md)

> [!IMPORTANT]
> **Why `W7-Prep` Runs Before `W7`–`W11`**:
> 1. Closes all **2 `[P0]`** (including the Linux CI build failure!) and **7 `[P1]`** defects from the `W6-Fix` review immediately.
> 2. Locks in the clean `v0.1.0` Rust API ergonomics (`Send + Sync`, WASM safety, `#[non_exhaustive]`, `#[must_use]`, unified `Length::Percent`, typed setters/events, `layout_tree_with_text`, `UiSurfaceRuntime`, `FontResolver`, `render_screen`) **once** so `W7`–`W11` author directly against final `v0.1.0` signatures with zero double-churn.
> 3. Execute cleanly `Part 1 -> Part 4` on `main`, landing **one clean, independently verified commit per Part**.

---

## Part 1: `W6-Fix` Review Closure (2 `[P0]` + 7 `[P1]`)

1. **`[P0]` Linux CI `unused_imports` build failure (`crates/fret-host/src/session/window.rs:12`)**:
   - Gate `use winit::raw_window_handle::{HasWindowHandle, RawWindowHandle};` with `#[cfg(any(target_os = "macos", target_os = "windows"))]`.
2. **`[P0]` Fix `interaction_root(id)` making `self.input.root` inert (`crates/fret-core/src/{behaviors/focus.rs,behaviors/layers.rs,tree.rs,paint.rs,input/*,text/*}`)**:
   - Thread explicit `root: NodeId` directly through `TextLayoutCache::paint`, `pointer` (`focus_in`), `activate`, `dispatch_keys`, `preedit_text`, `commit_text`, and `edit_text_key`.
   - Record the originating surface root alongside `layers.open`'s saved focus target so `close_layer_at` rejects detached return targets and validates open layers against the real surface root's availability.
   - In `reparent`, when `old_root != new_root` (moving a branch out of the active surface root into a detached off-tree container), cancel focus, text editing, pointer captures, and drags on the moved branch.
3. **`[P1]` Fix remaining 7 `W6-Fix` edge cases**:
   - **`reset_interactive_subtrees` (`behaviors/layers.rs:180-224`)**: Preserve saved return-focus targets when closing anchored/detached layers instead of discarding them into an unsatisfiable `restore_focus(..., popup)` scope; also re-focus an exposed lower blocking layer (`Modal1`) even when the closing top layer (`Modal2`) had `focused == None`.
   - **`wants_keyboard(root)` (`input/keyboard.rs:66-68`)**: Check both `[input_scope, focused_editor]` instead of short-circuiting on a `DISABLED`/`HIDDEN` blocking layer beneath a live `Popover { block_shortcuts: false }`.
   - **`focus_trap_in` (`behaviors/focus.rs:209-234`)**: Honor a topmost `Popover { block_shortcuts: false }`'s own `FocusScope { trap: true }` even when a `Modal`/`Menu` sits beneath it.
   - **Recursive sandbox `max_string_bytes` (`input/mod.rs:332-340`, `store.rs:593-597`)**: Validate string lengths recursively inside `UiValue::List` and `UiValue::Object` keys/values (matching `sandbox.rs:270-280`).
   - **Unfocused programmatic edit cancellation (`semantics.rs:124`, `tree.rs:581,594-609`)**: Cancel unfocused programmatic text edits (`is_text_editing == true`) in `set_semantics(READ_ONLY)` AND when reparenting under `DISABLED`/`HIDDEN` ancestors.
   - **`fret-host` eager `a11y.update` (`session/driver.rs:382-385`)**: Run `window.a11y.update(...)` lazily inside `window.accesskit.update_if_active(...)` so async AT-SPI deactivation races do not clear `a11y_dirty` or drop deltas.
   - **7-crate docs & `fret-a11y` re-export**: Add `pub use accesskit;` in `crates/fret-a11y/src/lib.rs`, fix doc wording at `lib.rs:64`, and update stale `"6 core crates"` wording + local WASM `-p fret-a11y` command in `README.md`, `docs/adr/0008`, `docs/adr/0009`, and `kits/README.md`.

---

## Part 2: `Send + Sync` Parallel ECS Support & WASM Runtime Safety

1. **Make `DataStore`, `MountedBlueprint`, `VisualInspector`, `HostedSurface`, and `FretTester` unconditionally `Send + Sync`**:
   - Eliminate `Rc<RefCell<MountChanges>>` (`crates/fret-data/src/patch/reconcile.rs:91`) and `Weak<RefCell<MountChanges>>` (`crates/fret-data/src/store.rs:59,266`) by storing per-mount `MountChanges` inside `DataStore` keyed by `MountToken(u64)` (drained on `MountedBlueprint::flush` and cleaned up on `unmount` / `DataStore::remove_mount`).
   - Bound `pub trait Localizer: Send + Sync` (`crates/fret-data/src/i18n.rs:27`).
   - Replace bare `mpsc::Receiver<NodeId>` (`crates/fret-core/src/tree.rs:456-460`, `crates/fret-data/src/store.rs:74`) with a non-blocking, `Send + Sync`, 100% WASM-safe **`RemovalCursor`** API (`tree.drain_removals(&mut cursor)`), eliminating both `!Sync` and the `wasm32` blocking `.recv()` panic!
   - Add compile-time `fn assert_send_sync<T: Send + Sync>() {}` tests in every core crate and `kits/fret-test` covering `DrawList`, `UiTree`, `TextLayoutCache`, `Accessibility`, `DataStore`, `MountedBlueprint`, `Widgets`, `BuiltInspector`, `VisualInspector`, `HostedSurface`, and `FretTester`.
2. **Eliminate all remaining WASM runtime traps & Cargo feature-unification hazards**:
   - **Lock-free `UiObserver::on_frame` (`crates/fret-core/src/observe.rs:79-161`)**: Never hold a `std::sync::Mutex` across user callbacks (`on_frame` re-entrancy panics immediately on `wasm32` and permanently poisons `UiTree`!). Store `Option<Arc<dyn UiObserver>>` or take-and-restore safely, and avoid poison panics across all internal caches (`paint.rs`, `text/edit.rs`, `renderer.rs`).
   - **Portable `TextureLease` (`crates/fret-wgpu/src/renderer/resources.rs:314`, `vello_layer.rs:218-222`)**: Define `#[cfg(not(target_arch = "wasm32"))] pub type TextureLease = Arc<dyn Any + Send + Sync>; #[cfg(target_arch = "wasm32")] pub type TextureLease = Arc<dyn Any>;` + `ExternalTextureDesc::from_texture(...)` helper so WebGPU textures work identically on native and `wasm32` without caller `#[cfg]` hacks.
   - **Explicit `system_fonts: false` in `TextLayoutCache::new()` (`crates/fret-core/src/text/cache.rs:89-91`)**: Construct `fontique::Collection::new(CollectionOptions { shared: false, system_fonts: false })` explicitly so Cargo unifying `parley/system` from a sibling crate can never silently scan OS fonts or turn `TextLayoutCache: !Sync` on Linux; provide an explicit opt-in `TextLayoutCache::with_system_fonts()` when desired.

---

## Part 3: `v0.1.0` Public API Ergonomics, Type Safety & Panic Elimination

1. **Semver-ready `#[non_exhaustive]` & `#[must_use]` audit across all 7 core crates**:
   - Add `#[non_exhaustive]` to all public error enums, event/action/command enums, `FieldKind`, `SemanticsRole`, `BatchBreakReason`, `FrameStats`, `CoreFrameStats`, `ExternalTextureDesc`, `PassTargetKey`, `NodeStyle`, `TextStyle`, `Layer`, `SemanticsNode`, `CustomTagSpec`, `HostConfig` (ensuring ergonomic constructors/defaults/builders exist everywhere).
   - Add `#[must_use]` to pure value transforms (`Rect`, `Color`, `Corners`), fallible/bool mutation statuses, `dispatch_input*`, `Accessibility::{update, action}`, `Dockspace::plan_*`, and a linear `#[must_use] StagingUploadToken` returned by `WgpuUiRenderer::prepare_with_staging` (matching `VelloPrepass`).
2. **Fix unit, encoding, stringly-typed, and boolean-blindness footguns**:
   - **Unify `Length::Percent(f32)` to `0.0..=100.0`** (matching `Length::Vw`/`Vh` and CSS, eliminating the 100x ratio-vs-percent trap; update Taffy conversion, `.fret` parser, and all tests cleanly!).
   - **Clarify UTF-16 APIs**: introduce `Utf16Range` / consistent `_utf16` suffixes across `text_for_range_utf16`, `char_index_for_point_utf16`, `bounds_for_range_utf16`, `edit_semantic_text` so UTF-8 byte offsets and UTF-16 code units can never be confused.
   - **Typed events, setters & non-clobbering theme binding**:
     - Introduce `pub enum EventKind { Click, PointerDown, PointerUp, PointerMove, Wheel, KeyDown, KeyUp, Cancel, Dismiss, Expand, Collapse, Custom(SmolStr) }`;
     - Add typed `UiTree` setters (`set_text_color`, `set_opacity`, `set_border`, `set_corners`, `spawn_child`, `find_by_key`, `take_actions`/`retain_actions`, `keymap(&self)`), make optional sparse setters accept `Option<T>` (`set_cursor`, `set_focus_scope`, `set_nav_neighbors`, `set_text_style`, `set_material_parameters`, `set_click_action`), and fix `apply_property` bugs (`"bottom-left"` -> `AlignItems::START`, `"nine-slice"` field-order mismatch);
     - Make `Widgets::bind_theme` take `WidgetThemePaths` and merge rather than clobber existing bindings; expose `Widgets::is_tree_row_expanded` / `tree_row_parts` so callers never hardcode `TreeView` DOM child indices; add configurable `Toggle`/`TreeView` indicator strings and customizable `DragPreview`.
   - **Eliminate boolean blindness & opaque returns**:
     - `SelectionOp { Replace, Toggle, Extend }`, `FocusStep { direction, wrap }`, `CloseDecision { Allow, Cancel, Defer }`, `RedrawPolicy { OnDemand, Continuous }`, `BandInsert<'a> { Uniform(usize), Variable(&'a [f64]) }` returning `Result<(), VirtualAxisError>`, `KeyChord { Single(KeyStroke), Sequence(KeyStroke, KeyStroke) }`, `HostApp::on_cues`, and public `HostWindowId::PRIMARY` / `SurfaceId::ROOT` / `DragKindId::DOCK`.
3. **Eliminate reachable public panics, leaky internals & `UiValue` friction**:
   - `UiTree::viewport_content_rect(&self, id) -> Option<Rect>`; guard `TextLayoutCache::semantic_lines` against removed/foreign `NodeId`; return `Result` from `VisualInspector` & `MountedBlueprint::reconcile` (`PatchError::MissingNode`) instead of `.expect(...)`; make `Accessibility::update_if_active` never panic if called more than once.
   - Validate `PassTargetKey` (`sample_count >= 1`, returning `Result` or clamping cleanly), `ViewportMetrics` finiteness & non-negativity, `SurfaceCoordinates` finite & `> 0.0`, `KeyframeTrack` sorted/finite offsets; prevent `DataStore::try_key` from mutating the interner on `Err`; reject `DataStore::set_privacy` on `PathOrigin::Token` / `PathId::LOCALE_REV`; check `TreeId` in `Accessibility::action` & `Widgets`; return `Result` or error on `UiTree::open_layer` update instead of silently discarding updated `Layer` config.
   - Hide leaky upstream/internal types in public signatures: replace `SparseSecondaryMap` return on `a11y_dirty()` with an iterator + `has_a11y_dirty()`, wrap `SandboxPolicy` `FxHashSet`/`FxHashMap` behind builder methods, hide `#[doc(hidden)] Program<A>` / `Expr` behind opaque newtypes, replace raw tuples/arrays with `FontScope`, `DrawListCacheKey`, `BoxModel`, `Affine2d`, `BatchBreakCounts`, make `VelloLayerId` a distinct newtype, add `WgpuUiRenderer::material_id(&str)`, remove or complete zombie `TransitionTrack`, and make `ValidationIssue` implement `Display + Error`.
   - Add `UiValue::as_{bool,i64,f64,color,vec2,vec3,vec4,texture,list,object}` + `From<T>` impls, implement `UiValueCodec` for `String`, `u32`, `u64`, `usize`, `i32`, `f32`, add `PartialEq`/`Eq`/`Hash` on `PathKey<T>` / `StoreId`, `Serialize`/`Deserialize` on `MaterialId`/`Rect`/`Corners`/`NineSliceInsets`/`UvRect`, and re-export primary `fret-widgets` types at crate root (`Primitive`, `Tabs`, `Dropdown`, `DragNumber`, `TreeView`, `TreeItem`, `Widgets`).

---

## Part 4: Zero-Footgun Frame-Loop, Canonical Text Layout & Renderer Ergonomics

1. **Canonical `layout_tree_with_text` & on-demand editor geometry (`crates/fret-core/src/{layout.rs,text/}`)**:
   - Ship `layout_tree_with_text(&mut tree, metrics, &mut text, scale)` and `layout_tree_with_text_and_measure(...)` properly honoring `known.width` / `known.height` and auto-detecting `text.font_db_rev()` changes — migrate all 4 official callers (`fret-host`, `fret-test`, `embedded_3d_sandbox`, `live_hud`) onto it immediately!
   - Compute `TextEditState.geometry` / `semantic_lines` / `inline_boxes` on demand when stale so `ime_query`, `char_index_for_point_utf16`, `bounds_for_range_utf16`, and `Accessibility::update` work reliably right after `layout_tree` even before `extract_draw_list` runs!
   - Add `vertex_count: u32` (default `4`) to `NodeKind::Custom` / `MaterialParameters` so callers never mutate `DrawList::commands_mut()` post-extraction.
2. **`FontResolver` trait, `TextLayoutCache::register_font_bytes`, `render_screen` & `UiSurfaceRuntime`**:
   - Add `pub trait FontResolver` in `fret-render` (implemented by `TextLayoutCache`), `TextLayoutCache::register_font_bytes(&mut self, bytes: &[u8])`, and `WgpuUiRenderer::{prepare_with_resolver, render_screen, render_with_projection}` (removing manual `ortho_projection` and `FontSource` closure boilerplate across all examples and `fret-host`).
   - Add a lightweight, hostless **`UiSurfaceRuntime`** coordinator (in `fret-widgets` or `fret-data`+`fret-widgets`) wiring `UiTree` + `DataStore` + `Widgets` + `TextLayoutCache` with one canonical frame step (`prune_removed -> mounts/pseudo -> store.flush -> tick_animations -> layout -> extract -> clear_dirty`), eliminating split-brain flush bugs and `TextLayoutCache`/`Widgets` leak drift across embedded engines!

---

## Verification Gates

Run all workspace, `fret-a11y`, `vello`, `complex-scripts`, `clippy`, `rustdoc`, `wasm32` (including `-p fret-a11y`), `kits` (`--workspace`, `--no-default-features`, `--no-default-features --features golden`), `benches/fret-bench`, and `python3 tools/check_boundaries.py` gates (including compile-time `assert_send_sync` tests and Linux-safe `#[cfg]` audit), then mark `W7-Prep` `[DONE]` in `docs/development-plan.md`.
