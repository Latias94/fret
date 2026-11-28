# Fret Development Plan (Codex-Executable Milestone Roadmap)

This document is the authoritative execution plan for **Fret** through `0.2.0` release readiness.
Work is organized into **large, cohesive vertical Milestone Units (`M1`–`M7`)** so each Codex run
delivers a complete, testable end-to-end subsystem while staying strictly inside the 6-crate LOC,
shader, and ADR budgets. Because Fret is pre-release, refactor fearlessly to clean canonical types
with zero backwards-compatibility shims.

---

## Codex Execution Protocol

- **Trunk-based workflow**: Implement directly on `main` (no feature branches or worktrees unless requested).
- **One Milestone Unit per session**: Pick the next unfinished milestone (`M1`, `M2`, ...), read the cited ADRs and `AGENTS.md`, keep all changes inside the declared files/budgets, and finish with all 4 gates green:

```bash
cargo fmt --all -- --check
cargo test --workspace
cargo clippy --workspace --all-targets -- -D warnings
python3 tools/check_boundaries.py
```

Prompt template:

> Implement **`<MILESTONE-ID>`** directly on `main` strictly according to `docs/development-plan.md`,
> the cited ADRs in `docs/adr/`, and all rules in `AGENTS.md`. Stay within the crate LOC and shader
> caps, do not add workspace crates or weaken lints, and verify all 4 required checks pass before finishing.

---

## Completed Foundation Units

### `P1-U1`: Incremental `taffy` Layout Bridge `[DONE]`
- Persistent 1:1 `TaffyTree<NodeId>` mirror, containment-boundary local re-solve, per-solve leaf measure cache (`crates/fret-core/src/layout.rs`, `crates/fret-core/src/tree.rs`).

### `P1-U2`: Native `parley` Text Shaping & Two-Tier Cache `[DONE]`
- Native `parley::Layout::break_all_lines`, `measure_intrinsic` vs `shape_glyph_runs`, monotonic `GlyphFonts` interning, validated `glyphs(...)` lookup, WASM-clean (`crates/fret-core/src/text.rs`).

---

## Milestone Roadmap (`M1` – `M7`)

### `M1`: End-to-End GPU Pipeline, Embedded 3D Sandbox & 10k Performance Gate `[DONE]`
- **Owning ADRs**: [ADR-0001](./adr/0001-hostless-topology-and-budgets.md), [ADR-0004](./adr/0004-drawlist-and-lean-wgpu-pipeline.md)
- **Target Files**:
  - `Cargo.toml`, `crates/fret-core/src/{paint.rs,tree.rs}`, `crates/fret-render/src/draw_list.rs`
  - `crates/fret-wgpu/Cargo.toml`, `crates/fret-wgpu/src/{renderer.rs,batch.rs,atlas.rs}`
  - `crates/fret-wgpu/src/shaders/{sdf_quad.wgsl,sprite.wgsl,glyph.wgsl,external_texture.wgsl}`
  - `crates/fret-wgpu/examples/embedded_3d_sandbox.rs` (or workspace example/bench targets without adding new core crates)
  - `crates/fret-wgpu/benches/local_update_10k.rs`
- **Deliverables**:
  1. **Dirty-Aware Extraction (`fret-core::paint`)**: `extract_draw_list(tree, root, text_cache: &mut TextLayoutCache, scale_factor, out: &mut DrawList)` traversing visible nodes in deterministic z/paint order, invoking `shape_glyph_runs` (0-alloc on cache hits), emitting `SdfQuad`, `Sprite` (with `NineSliceInsets`), `GlyphRun`, `ExternalTexture`, `CustomMaterial`, and balanced `PushClip`/`PopClip` only for `clip_children == true`. Steady-frame extraction performs **0 heap allocations**.
  2. **Lean `fret-wgpu` GPU Renderer (≤ 4 built-in WGSL files)**:
     - Single grow-only `STORAGE | COPY_DST` instance buffer + procedural `TriangleStrip 0..4` (zero vertex buffers).
     - `@group(0)` uniform (`view_proj: mat4x4<f32>`, `viewport_size`, `premultiplied_alpha`, `GammaParams`); 2 pipeline variants per primitive (2D depthless vs 3D depth-tested `CompareFunction::LessEqual`, `depth_write_enabled: false`).
     - `sdf_quad.wgsl`: analytical rounded rect + border + `SIMPLE_PRIMITIVE_FLAG` fast path + Raph Levien `erf7` single-draw drop/inset shadow + per-instance `clip_rect`.
     - `sprite.wgsl`: fragment-shader 9-slice UV remapping (1 instance instead of 9 quads) + tint + `clip_rect`.
     - `glyph.wgsl`: `R8Unorm` monochrome contrast/gamma mask + `Rgba8Unorm` color emoji + `clip_rect` (positioning from pen/baseline origin `(x, y)` per `fret-core::text`).
     - `external_texture.wgsl`: zero-copy caller `wgpu::TextureView` quad + `clip_rect`.
  3. **Balanced Overlap-Aware Batching (`fret-wgpu::batch`)**: Balanced R-tree `BoundsTree` (`MAX_CHILDREN = 12`, upward node splitting keeping `O(log N)` height on ordered grids/lists, capacity-preserving `clear()`) + permutation sort coalescing non-overlapping primitives by `(order, pipeline, texture_id)`, preserving barriers at `CustomMaterial` and `ExternalTexture`.
  4. **Glyph Atlas (`fret-wgpu::atlas`)**: `etagere::BucketedAtlasAllocator` managing `R8Unorm` and color pages, 1px transparent padding, q4 subpixel binning, batched `queue.write_texture` flush, frame-serial LRU eviction, rasterizing via `swash`/`skrifa` from `TextLayoutCache::font(font_id)`.
  5. **Hard Phase 1 Verification Gate**:
     - Headless `wgpu` offscreen pixel tests covering SDF rect/shadow, 9-slice sprite, glyph rendering, external texture, and 3D perspective quad.
     - Embedded 3D rotating-cube `wgpu` sandbox running simultaneously: Screen HUD overlay + zero-copy embedded 3D scene `ExternalTexture` viewport + interactive `WorldSpace3D` panel clickable via `ray_plane_to_ui_point`.
     - 10,000 visible nodes + 2,000 text nodes benchmark with 1 local edit: **< 0.5 ms CPU** (paint-only), fast `O(N log N)` reordering on `--text-edit`, **< 10 draw calls**, **0 steady-frame heap allocations**.
     - `cargo check --target wasm32-unknown-unknown -p fret-render -p fret-core -p fret-data -p fret-wgpu -p fret-widgets` passes cleanly.
- **References**: `repo-ref/zed/crates/gpui_wgpu/src/{wgpu_renderer.rs,wgpu_atlas.rs,shaders.wgsl}`, `repo-ref/zed/crates/gpui/src/{bounds_tree.rs,scene.rs}`, `repo-ref/vello/glifo/src/atlas/cache.rs`.
- **Prohibitions**: ≤ 5 WGSL files; no hardware `set_scissor_rect` per text label; no speculative GPU chunk-reassembly cache; no extra core crates.

---

### `M2`: Reactive Data-Driven Engine, Complete `.fret` KDL v2 Grammar, Theming/i18n/Units & 0ms Hot-Reload
- **Owning ADRs**: [ADR-0002](./adr/0002-three-tier-state-and-reactive-bindings.md), [ADR-0003](./adr/0003-fret-kdl-grammar-and-hot-reload.md), [ADR-0005](./adr/0005-incremental-layout-text-ime-and-a11y.md), [ADR-0007](./adr/0007-unified-input-focus-keymaps-and-dnd.md), [ADR-0008](./adr/0008-theming-i18n-assets-and-sandbox.md)
- **Target Files**: `crates/fret-render/src/types.rs`, `crates/fret-core/src/{tree.rs,layout.rs,text.rs,paint.rs,input.rs}`, `crates/fret-data/src/{value.rs,expr.rs,store.rs,blueprint.rs,patch.rs,i18n.rs,asset.rs}`
- **Deliverables**:
  1. **Foundational Pre-Lock Cleanups**:
     - Reconcile `UiAction` into the canonical enum (`Trigger`, `SetPath`) with `ActionInterner`, plus `PathKey<T>`, `ValueKind`, and `UiValueCodec`.
     - Add explicit `Color::from_srgb8` / `from_srgb` / `from_linear` constructors in `fret-render`.
     - Upgrade `NodeStyle` with `Length` (`Auto|Px|Percent|Vw|Vh|Vmin|Vmax|Rem|SafeInset`), 4-sided logical `EdgeInsets`, `LayoutDirection`, `ViewportMetrics` (`size`, `safe_area`, `root_font_size`) + `UnitFlags`, `opacity: f32` (folded in `extract_draw_list`), `PointerEvents::{Auto, BoxNone, None}`, `PseudoState` bitflags, and `tab_index`.
     - Fix RTL `TextLayoutCache` `!wrap && Alignment::Start` width-key bug (`text.rs`), wire `taffy::Style::direction` and `parley` `set_base_direction` / `StyleProperty::Locale`, fix unclipped-overflow descent in `hit_test` (`tree.rs`), and add `DirtyFlags::A11Y` on `append_child`/`remove_subtree` parent with separate `a11y_dirty` tracking.
  2. **Static-DAG `CompiledExpr` & Hostless `Localizer` (`fret-data::{expr, i18n}`)**:
     - `Direct(PathId)`, reusable-buffer `Format`, compact RPN `StackOps` (`+ - * / % == != < <= > >= && || ! ?: clamp min max round`), and `Localize { key, attr, args, fallback }`.
     - Zero-dep `Localizer` trait (`revision`, `locale`, `direction`, zero-alloc `format`) with `$locale.rev` subscription for `O(localized)` runtime language hot-swap.
  3. **Glitch-Free `DataStore` (`fret-data::store`)**:
     - `SlotKind::Source | Derived { expr, rank }` with cycle rejection and ascending-`rank` topological `DataStore::flush(&mut UiTree)` with equality cutoff.
     - `PathOrigin::{Host, Local, Token}` (tokens & `$env.*` / `$locale.rev` / `ui.input.device` excluded from host Undo drain; `MountId` namespace prefixing ready for sandboxing).
     - `vercel-ui`-style O(1) value-indexed selector fanout (`selects`) and `nsh`-style O(k) swap-remove reverse subscriptions.
  4. **Full `.fret` KDL v2 Grammar & Sans-IO `AssetProvider` (`fret-data::{blueprint, asset}`)**:
     - Strict KDL v2 parsing (retain all entries & `entry.ty()`; `$token`/`$ns::token`, quoted hex `"#rrggbb[aa]"`, quoted units `"50%"`/`"180ms"`/`"safe-top+12"` or type annotations `(pct)50`/`(ms)180`/`(t)"key"`).
     - Top-level `import` (via Sans-IO `AssetProvider`, cycle-checked, tracking `dependencies`), `tokens`, composable `theme` stack (`SmallVec<[SmolStr; 4]>`), `style` (pseudo-states, `transition`, `animation`, `cue-*` + `haptic`, `pointer-events`, `material`), `state`, `computed`, `keyframes`, `template` (`if`, keyed `for`, `use`, `slot`, `bind:*`, `commit`, `on-*`), optional `extern`/`action` contracts, `SourceSpan` provenance, and `UiBlueprint::extract_manifest()`.
  5. **0ms In-Place Hot-Reload & Style Cascade (`fret-data::patch`)**:
     - 4-tier style cascade (`BaseStyle < PseudoState < Inline/BoundProp < ActiveTransition`).
     - `mount_blueprint` and `patch_blueprint` preserving `NodeId`, transient SoA state, and `DataStore` across reloads; keyed `for` reconciliation; intact live UI with exact `SourceSpan` diagnostics on syntax error.
- **References**: `repo-ref/RmlUi/`, `repo-ref/bevy_cobweb_ui/`, `repo-ref/fluent-rs/`, `repo-ref/vercel-ui/packages/core/src/foundation/kernel/`, `repo-ref/nsh/crates/nsh-core/src/{reactive.rs,element/flow.rs}`.
- **Acceptance Gate**: Unit + benchmark tests proving diamond DAG glitch-freedom, cycle rejection, O(1) 2-node selector fanout out of 10k rows, keyed reorder identity preservation, composable theme stack + RTL/`Localizer` runtime hot-swap, `SafeInset`/`Vw`/`Percent` responsive layout, `AssetProvider` `Pending -> Ready` loading, and 500-node `.fret` hot-reload in **< 16 ms** with preserved focus/state.

---

### `M3`: Unified Input/Keymaps/Behaviors, Multi-Window/MSAA `fret-wgpu` Upgrade, Custom WGSL Materials & Live Gamepad HUD
- **Owning ADRs**: [ADR-0003](./adr/0003-fret-kdl-grammar-and-hot-reload.md), [ADR-0004](./adr/0004-drawlist-and-lean-wgpu-pipeline.md), [ADR-0006](./adr/0006-headless-behaviors-widgets-and-reflection.md), [ADR-0007](./adr/0007-unified-input-focus-keymaps-and-dnd.md), [ADR-0008](./adr/0008-theming-i18n-assets-and-sandbox.md), [ADR-0009](./adr/0009-extension-boundaries-testing-macros-and-ecosystem.md)
- **Target Files**: `crates/fret-render/src/{types.rs,draw_list.rs}`, `crates/fret-core/src/{behaviors.rs,input.rs,observe.rs,tree.rs,paint.rs}`, `crates/fret-data/src/{macros.rs,patch.rs}`, `crates/fret-wgpu/src/{renderer.rs,batch.rs,atlas.rs}`, `crates/fret-host/src/hot_reload.rs`, `examples/hud.fret`
- **Deliverables**:
  1. **Unified Input Routing, 3D Depth Hit, `Keymap` & `UiCue` (`fret-core::{input, tree}`)**:
     - Complete `InputEvent` (`PointerId::{Mouse, Touch, Pen, Ray}`, `PointerMove` with `delta`, `Modifiers`, `KeyDown`/`KeyUp`, `Ime`, `PointerCancel`, `WindowFocus`, `Navigate`), `InputResponse { consumed, target, viewport_hit, cursor, pointer_lock }`, and upgrade `ray_plane_to_ui_point` to return `Option<WorldUiHit { x, y, distance, front_facing }>`.
     - Reverse-paint-order & `LayerStack` hit-testing with capture-before-release non-leakage, `SmallVec<[PointerCapture; 4]>`, `ActiveInputDevice` (4px deadzone mirrored to `"ui.input.device"`), pure-data context-scoped `Keymap`, and separate `UiTree::drain_cues()` (`UiCue` audio/haptic queue).
     - Sparse `Transform2d` + cached `world_inv_affine` emitted via `DrawCmd::PushTransform` (`DirtyFlags::PAINT | HIT` only).
  2. **Composable Behaviors, Lightweight `observe` Spine & External Widget/Macro Seams (`fret-core`, `fret-data`)**:
     - `RovingFocus` + `FocusScope` (modal trap) + `FocusRecovery` + scoped `SpatialNav` (explicit `NavNeighbors` + ScrollView-first geometric projection).
     - `SelectionModel` (single, multi, Shift-range over external `RowKey`s).
     - `LayerStack` (persistent toasts, popovers, menus, modals with light-dismissal, `block_shortcuts`, modal shielding) + `compute_placement` (flip/shift anchor positioning).
     - Pure-data `Curve` (`Linear | CubicBezier | Spring | Steps`), analytic `SpringSolver`, `TransitionTrack`, `keyframes` runner, and `reduced_motion` enforcement.
     - `KeepLifecycle` (`Keep | Release | Destroy`) and `fret-core::observe` (~220 LOC: `InvalidationCause`, `CoreFrameStats` with `semantics_fingerprint`/`draw_list_fingerprint`, opt-in `UiObserver`, `UiSnapshot`).
     - Zero-dep `macro_rules!` helpers (`fret_paths!`, `fret_actions!`, `fret_schema!`) and `MountedBlueprint::take_delta() -> MountDelta` + `CustomTagSpec` in `fret-data`.
  3. **Production `fret-wgpu` Upgrade, Batchable/Vertex-Pulled Custom Materials & `BatchBreakReason` (`fret-wgpu`)**:
     - Split device-shared `WgpuUiRenderer` (`FxHashMap<PassTargetKey, PipelineSet>` supporting MSAA `sample_count`, mixed `Bgra8UnormSrgb`/`Rgba8Unorm`/`Rgba16Float` HDR, shared `GlyphAtlas`) from per-surface `UiPassState`.
     - Upgrade color emoji atlas pages to `Rgba8UnormSrgb`, add `Globals::{target_encoding, hdr_white_scale}`, fix affine `PushTransform` clipping & quantized transform-scale glyph crispness, and add `FrameStats::batch_breaks: [u32; 6]` + `external_texture_count()`.
     - Replace global `premultiplied_alpha` with per-texture `ExternalTextureDesc { view, transfer, alpha, filter, owner }` + `update_external_texture` + `on_submitted_work_done` lease retention.
     - Implement string-interned `register_material("@pkg/name", MaterialDesc { shader_clipped, batchable, extra_layout })` + POD `DrawCmd::CustomMaterial::vertex_count: u32` (default `4` for instanced batching; `!= 4` for single-draw vertex-pulled UI particles or Spine2D meshes with arbitrary caller `BlendState` & `@group(2)`), demonstrated with a glowing/radial-cooldown custom WGSL shader.
  4. **`tex-packer` Atlas Loader + `notify` Live Watcher**: Parse `tex-packer` JSON into `ResourceMap` (`UvRect` + `NineSliceInsets`); `fret-host::hot_reload` implements `FsAssetProvider` watching `.fret` (and transitive `import`s), atlases, fonts, and `.wgsl` on disk.
- **References**: `repo-ref/vercel-ui/packages/core/src/foundation/`, `repo-ref/RmlUi/Source/Core/`, `repo-ref/bevy/crates/{bevy_picking,bevy_input_focus}`, `repo-ref/zed/crates/gpui/src/keymap.rs`, `repo-ref/nara/docs/architecture/adr/ADR-003-shared-gpu-rendering-and-color.md`.
- **Acceptance Gate**: Deterministic unit suite for input/capture/Keymap/UiCue/behaviors/`observe`/`MountDelta`/`fret_paths!` + GPU tests verifying shared 1-atlas multi-surface rendering, 4x MSAA pass compatibility, `ExternalTextureDesc` mixed alpha/lease retention, batchable & vertex-pulled `CustomMaterial` (100 instances = 1 draw call; additive particle vertex pull in 1 draw call), `batch_breaks` attribution, and live demo editing `examples/hud.fret` / `.wgsl` on disk with **< 16 ms** reload and mouse-free Gamepad navigation.

---

### `M4`: Text Editing / UTF-16 CJK IME, All 12 Primitives, Typed DnD, 100k `VirtualList` & `UiReflect` Inspector
- **Owning ADRs**: [ADR-0002](./adr/0002-three-tier-state-and-reactive-bindings.md), [ADR-0005](./adr/0005-incremental-layout-text-ime-and-a11y.md), [ADR-0006](./adr/0006-headless-behaviors-widgets-and-reflection.md), [ADR-0007](./adr/0007-unified-input-focus-keymaps-and-dnd.md)
- **Target Files**: `crates/fret-core/src/{text.rs,input.rs,tree.rs}`, `crates/fret-widgets/src/{primitives.rs,inspector.rs,virtual_list.rs}`
- **Deliverables**:
  1. **Text Editing & UTF-16 IME (`fret-core::text`)**:
     - UTF-8 grapheme/word/line navigation (`unicode-segmentation`).
     - Sparse `SecondaryMap<NodeId, TextEditState>` (draft buffer, selection/caret, IME `marked_range`, `is_editing`).
     - Platform UTF-16 IME query/mutation contract (`selected_range_utf16`, `marked_range_utf16`, `text_for_range`, `bounds_for_range`, `char_index_for_point`, `replace_text_in_range_utf16`).
     - Read-gating so incoming `DataStore` updates never clobber active typing, plus rejection of conflicting a11y edits during active IME preedit.
  2. **Host-Neutral Transfer Drag-and-Drop (`fret-core::input`)**:
     - `DragKindId`, `DragPayload { kind, handle, text }`, `DropZone::{Inside, Before, After}`, sparse `drag_sources`/`drop_targets`, top-layer `PointerEvents::None` drag preview, `UiAction::DragDrop`, and `take_drag_session` / `resume_drag_session` for M5 cross-window handoff.
  3. **All 12 Canonical Primitives (`fret-widgets::primitives`)**: Complete interaction + state wiring for `Box`, `Text`, `Sprite` (9-slice), `Button`, `TextInput`, `ScrollView`, `DragNumber` (Unity-style pointer-locked drag-scrubbing numeric control), `Toggle`, `Dropdown`, `TreeView`, `Tabs`, and `Viewport` (with explicit `uv` + letterbox/content sub-rect input mapping).
  4. **Composable 100k+ Virtualization (`fret-widgets::virtual_list`)**: Expose pure-math `VirtualAxis` (`SizeModel::Uniform` `O(1)` + `SizeModel::Variable(FenwickTree<f64>)` `O(log N)`, `lanes`, `sticky_headers`, `pinned_indices`, `ScrollAnchor::End` + same-frame resize/prepend `scroll_delta` compensation) + keyed `NodePool<K>` maintaining a fixed `visible + 2*overscan*lanes + pinned` pool of retained `NodeId` rows, with selection/fold state stored externally in `SelectionModel` (ready for downstream 2D grids & multi-column TreeTables).
  5. **Full `UiReflect` Inspector (`fret-widgets::inspector`)**: Collapsible categories + typed editors (`Bool` → `Toggle`, `Int`/`Float`/`Vec3` → `DragNumber`, `Enum` → `Dropdown`, `String` → `TextInput`, `Color` → swatch/fields), emitting `UiAction::SetPath` with `EditPhase::{Begin, Live, Commit, Cancel}` for single-step Undo/Redo coalescing.
- **Prohibitions**: Strictly ≤ 12 primitives; zero hardcoded shadcn/Material 3 styles.
- **Acceptance Gate**: Unit tests for CJK IME preedit/commit/cancel, emoji/grapheme cursor motion, typed `DragSession` reparenting & cancel, 100k-row `VirtualList` constant pool count, `DragNumber` `Begin..Live..Commit` Undo coalescing, and `UiReflect` round-trip edits.

---

### `M5`: Multi-Window `winit` Host, Incremental `accesskit`, Full `dockspace` Protocol & Vertical Editor Slice
- **Owning ADRs**: [ADR-0001](./adr/0001-hostless-topology-and-budgets.md), [ADR-0005](./adr/0005-incremental-layout-text-ime-and-a11y.md), [ADR-0006](./adr/0006-headless-behaviors-widgets-and-reflection.md), [ADR-0007](./adr/0007-unified-input-focus-keymaps-and-dnd.md)
- **Target Files**: `crates/fret-core/src/semantics.rs`, `crates/fret-host/src/{session.rs,dock.rs,a11y.rs}`, `examples/editor.fret`
- **Deliverables**:
  1. **Host-Neutral Semantics & Incremental `accesskit`**: Sparse `SemanticsNode` column (`SemanticsRole`, `SemanticsFlags` incl. `SECRET`/`AGENT_HIDDEN`/`CONFIRM_REQUIRED`/`DEBUG_OVERLAY`, `SemanticsActions`) consuming `a11y_dirty` in `fret-core::semantics`; `fret-host::a11y` emits lazy incremental `accesskit::TreeUpdate` patches (with bit-63 synthetic 256-grapheme `Role::TextRun` children & `TreeId` subtrees for tear-out windows) and routes `ActionRequest` into `UiAction` (`ChangeSource::Programmatic`).
  2. **Multi-Window `winit` Host (`fret-host::session`)**: Single shared `SharedGpuContext` (`DeviceErrorState` fan-out) + single `WgpuUiRenderer` across multiple OS windows (each owning a `UiPassState`, independent DPI/zoom, focus, IME, and `LayerStack`), full OS IME (`winit::event::Ime`), clipboard, cursor/pointer-lock, and `accesskit` adapter integration.
  3. **Full `dockspace` Multi-Viewport Integration (`fret-host::dock`)**: Align `DockHostPort` with `dockspace`'s full protocol — separate logical `SurfaceId` vs `HostWindowId`, two-step atomic `PresentationReceipt` (`Presented`/`Dropped`), first-live child admission barrier, `SetPointerPassthrough` for dragged tear-out windows, fail-closed `PointerClearance`, deferred `ClosePlan`, `KeepLifecycle` tab suspension, cross-window `DragSession` transfer, and GPU-drained quiescent window retirement.
  4. **Vertical Engine-Editor Slice Demo**: Live runnable editor combining 10k-row Scene Hierarchy + zero-copy 3D Scene Viewport (`ExternalTextureDesc` lease) + Reflection Inspector with Undo stack + 100k-row Log Console + tear-out floating window.
- **Acceptance Gate**: Incremental `TreeUpdate` & `TextRun` unit tests + multi-window tear-out smoke verification + smooth 120fps interaction on the editor slice.

---

### `M6`: Optional `vello_gpu` Offscreen Vector Seam, Self-Hosted Visual Inspector & Sandboxed Streaming `PatchOp`
- **Owning ADRs**: [ADR-0003](./adr/0003-fret-kdl-grammar-and-hot-reload.md), [ADR-0004](./adr/0004-drawlist-and-lean-wgpu-pipeline.md), [ADR-0008](./adr/0008-theming-i18n-assets-and-sandbox.md)
- **Target Files**: `crates/fret-wgpu/Cargo.toml`, `crates/fret-wgpu/src/vello_layer.rs`, `crates/fret-data/src/patch.rs`, `crates/fret-widgets/src/inspector.rs`
- **Deliverables**:
  1. **Optional `vello_gpu` Offscreen Vector Escape Hatch (`--features vello`)**: Pre-pass offscreen layer renderer using `vello_gpu::Renderer::render` into cached `wgpu::TextureView`s composited via standard `DrawCmd::ExternalTexture` (`ColorTransfer::Srgb`, `AlphaMode::Premultiplied`, working identically in `ScreenOverlay`, `Offscreen`, and `WorldSpace3D`). Default build without `--features vello` has zero `vello_gpu` dependency.
  2. **Self-Hosted Live Visual UI Inspector Overlay**: Built from embedded `.fret` (`EmbeddedAssets`) tagged `SemanticsFlags::DEBUG_OVERLAY` (auto-skipped by picker & AccessKit). Click any live `NodeId` to draw a 4-layer `SdfQuad` box-model highlight (zero extra WGSL), inspect `UiSnapshot`, `SourceSpan` style cascade provenance, and capped `DataStore` entries (≤ 50/collection), toggle forced pseudo-states, edit properties live through `PatchOp`, and export `.fret` KDL diffs.
  3. **Sandboxed Streaming `PatchOp` & Headless Semantic Testing**: Complete `SandboxLimits` + `SandboxPolicy` (default-denying `Viewport`/`Custom`/Host writes, `MountId` namespace isolation, action allowlists, `SECRET` redaction) + shadow `BlueprintDraft` atomic validate→commit→rollback returning `Vec<ValidationIssue>` — ready for `extism` WASM plugins, game mods, and LLM streaming UI with zero JS VM. Include headless semantic query/action helpers (`find_by_role`/`label`/`key`, `check_a11y_invariants`).
- **Acceptance Gate**: Headless `vello_gpu` vector composite test (2D + 3D), default-feature zero-`vello` dep verification, live inspector round-trip test, and streaming `PatchOp` sandbox/rollback fuzz tests.

---

### `M7`: Flagship Showcase Demos (Native + WebGPU), Engine Adapter Guide & `0.2.0` Release Readiness
- **Owning ADR**: [ADR-0001](./adr/0001-hostless-topology-and-budgets.md)
- **Deliverables**:
  1. **Three Flagship Showcase Demos**:
     - **Game HUD + 3D WorldSpace Diegetic UI + Custom WGSL Shader + Theme/Locale Hot-Swap** (runs on native desktop AND WebGPU in browser);
     - **0ms `.fret` Live Hot-Reload + Self-Hosted Visual UI Inspector**;
     - **Zero-Copy 3D Engine Editor (`dockspace` + Reflection Inspector + 100k Virtual Console + optional `vello_gpu` curve overlay)**.
  2. **Engine Interop & Ecosystem Guide (`docs/engine-integration.md`)**: Concise ~300-LOC reference adapter blueprint showing how to embed Fret into `nara`, `bevy_reflect` / custom `wgpu` engines, `fluent-rs` `Localizer`, custom node/curve canvases (`MaterialDesc`), and offscreen hooks (e.g., `spine2d` animated UI).
  3. **`0.2.0` Release Gate**:
     - `cargo fmt --all -- --check`, `cargo test --workspace`, `cargo clippy --workspace --all-targets -- -D warnings`, `python3 tools/check_boundaries.py`;
     - `wasm32-unknown-unknown` build green for all 5 core/renderer crates;
     - `cargo doc --workspace --no-deps` zero broken links/warnings;
     - `cargo publish --dry-run` verified in dependency order (`fret-render` → `fret-core` → `fret-data` → `fret-wgpu` → `fret-widgets` → `fret-host`).
