# Fret Development Plan (Codex-Executable Milestone Roadmap)

This document is the authoritative execution plan for **Fret** through `0.2.0` release readiness.
Work is organized into **large, cohesive vertical Milestone Units (`M1`–`M7`)** so each Codex run
delivers a complete, testable end-to-end subsystem while staying strictly inside the 6-crate LOC,
shader, and ADR budgets.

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

### `M1`: End-to-End GPU Pipeline, Embedded 3D Sandbox & 10k Performance Gate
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
  3. **Overlap-Aware Batching (`fret-wgpu::batch`)**: GPUI-style compact `BoundsTree` (R-tree, `MAX_CHILDREN = 12`, capacity-preserving `clear()`) + permutation sort coalescing non-overlapping primitives by `(order, pipeline, texture_id)`, preserving strict barriers at `CustomMaterial` and `ExternalTexture`.
  4. **Glyph Atlas (`fret-wgpu::atlas`)**: `etagere::BucketedAtlasAllocator` managing `R8Unorm` and `Rgba8Unorm` pages, 1px transparent padding, q4 subpixel binning, batched `queue.write_texture` flush, frame-serial LRU eviction, rasterizing via `swash`/`skrifa` from `TextLayoutCache::font(font_id)`.
  5. **Hard Phase 1 Verification Gate**:
     - Headless `wgpu` offscreen pixel tests covering SDF rect/shadow, 9-slice sprite, glyph rendering, external texture, and 3D perspective quad.
     - Embedded 3D rotating-cube `wgpu` sandbox running simultaneously: Screen HUD overlay + zero-copy embedded 3D scene `ExternalTexture` viewport + interactive `WorldSpace3D` panel clickable via `ray_plane_to_ui_point`.
     - 10,000 visible nodes + 2,000 text nodes benchmark with 1 local edit: **< 0.5 ms CPU**, **< 10 draw calls**, **0 steady-frame heap allocations**.
     - `cargo check --target wasm32-unknown-unknown -p fret-render -p fret-core -p fret-data -p fret-wgpu -p fret-widgets` passes cleanly.
- **References**: `repo-ref/zed/crates/gpui_wgpu/src/{wgpu_renderer.rs,wgpu_atlas.rs,shaders.wgsl}`, `repo-ref/zed/crates/gpui/src/{bounds_tree.rs,scene.rs}`, `repo-ref/vello/glifo/src/atlas/cache.rs`.
- **Prohibitions**: ≤ 5 WGSL files; no hardware `set_scissor_rect` per text label; no speculative GPU chunk-reassembly cache; no extra core crates.

---

### `M2`: Reactive Data-Driven Engine, Complete `.fret` KDL Grammar & 0ms In-Place Hot-Reload
- **Owning ADRs**: [ADR-0002](./adr/0002-three-tier-state-and-reactive-bindings.md), [ADR-0003](./adr/0003-fret-kdl-grammar-and-hot-reload.md)
- **Target Files**: `crates/fret-data/src/{value.rs,expr.rs,store.rs,blueprint.rs,patch.rs}`, `crates/fret-core/src/{tree.rs,input.rs}`
- **Deliverables**:
  1. **Static-DAG `CompiledExpr` (`fret-data::expr`)**: `Direct(PathId)` fast-path, reusable-buffer `Format`, and compact RPN `StackOps` (`+ - * / % == != < <= > >= && || ! ?: clamp min max round`).
  2. **Glitch-Free `DataStore` (`fret-data::store`)**:
     - `SlotKind::Source | Derived { expr, rank }` with cycle rejection on register and ascending-`rank` topological `DataStore::flush(&mut UiTree)` with equality cutoff.
     - `PathOrigin::{Host, Local}`: local `UiAction::SetPath` writes auto-apply before host drain; host writes flow to engine for canonical clamping and Undo coalescing.
     - `vercel-ui`-style O(1) value-indexed selector fanout (`selects`): moving `selected_id` in a 10k-row list dirties strictly 2 nodes.
     - `nsh`-style `node_bindings` swap-remove reverse index for O(k) unsubscription.
  3. **Full `.fret` KDL v2 Directives (`fret-data::blueprint`)**: `state`, `computed`, `if`, keyed `for item="row" in="{list}" key="id"`, `use` + `slot`, `bind:*`, `commit="change|blur|enter"`, pseudo-state styles (`:hover`, `:active`, `:focus`, `:disabled`), and `transition`.
  4. **0ms In-Place Hot-Reload & Style Cascade (`fret-data::patch`)**:
     - 4-tier style cascade (`BaseStyle < PseudoState < Inline/BoundProp < ActiveTransition`).
     - `mount_blueprint` and `patch_blueprint` matching `(parent, id/key)` then `(parent, tag, ordinal)` in place so surviving nodes keep `NodeId` and all SoA transient state (`focused`, scroll, drafts, transitions) while `DataStore` (`Host` + `Local`) survives untouched.
     - Keyed `for` list reconciliation (prefix fast-path + `FxHashMap<RowKey, NodeId>`).
     - Syntax errors keep the current live UI intact and surface exact KDL source spans.
- **References**: `repo-ref/vercel-ui/packages/core/src/foundation/kernel/{selects,store,live,change}.ts`, `repo-ref/nsh/crates/nsh-core/src/{reactive.rs,element/flow.rs}`, `repo-ref/json-render/packages/core/src/`.
- **Acceptance Gate**: Unit + benchmark tests proving diamond DAG glitch-freedom, cycle rejection, O(1) 2-node selector fanout out of 10k rows, keyed reorder identity preservation, and 500-node `.fret` hot-reload in **< 16 ms** with preserved focus/state.

---

### `M3`: Headless Behavior Engines, Custom WGSL Materials, `tex-packer` Atlas & Live Gamepad HUD
- **Owning ADRs**: [ADR-0003](./adr/0003-fret-kdl-grammar-and-hot-reload.md), [ADR-0004](./adr/0004-drawlist-and-lean-wgpu-pipeline.md), [ADR-0006](./adr/0006-headless-behaviors-widgets-and-reflection.md)
- **Target Files**: `crates/fret-core/src/{behaviors.rs,input.rs}`, `crates/fret-wgpu/src/renderer.rs`, `crates/fret-host/src/hot_reload.rs`, `examples/hud.fret`
- **Deliverables**:
  1. **Composable Pure-Rust Behavior Engines (`fret-core::behaviors`)**:
     - `RovingFocus` + 2D geometric `SpatialNav` (Gamepad D-Pad/stick + keyboard) + `FocusRecovery`.
     - `SelectionModel` (single, multi, Shift-range over external `RowKey`s).
     - `LayerStack` (nested popovers, menus, modals, persistent toasts with light-dismissal and modal input shielding) + `compute_placement` (flip/shift/collision clamping for rect and virtual-point anchors).
     - Allocation-free analytic `SpringSolver` (`solve_spring`) + frame-ticked `TransitionTrack` interpolating style numeric/color properties.
     - `KeepLifecycle` (`Keep | Release | Destroy`) for pausing hidden dock tabs / off-screen HUDs without dropping state.
     - Lightweight `UiSnapshot` + optional zero-cost observer hook (~200 LOC) for deterministic headless testing and agent automation.
  2. **Custom WGSL `MaterialId` Pipeline End-to-End**: Complete `@group(0)` globals + `@group(1)` 64-byte inline uniform staging + hardware scissor barrier handling in `fret-wgpu`, demonstrated with a glowing/radial-cooldown custom WGSL shader.
  3. **`tex-packer` Atlas Loader + `notify` Live Watcher**: Minimal loader parsing `tex-packer` JSON atlas descriptors into `UvRect` + `NineSliceInsets` tables; `fret-host::hot_reload` watching `.fret` and `.wgsl` files on disk.
- **References**: `repo-ref/vercel-ui/packages/core/src/foundation/{focus,selection,motion,platform}/`.
- **Acceptance Gate**: Deterministic unit suite for all behavior engines + live demo editing `examples/hud.fret` / custom `.wgsl` on disk with **< 16 ms** flicker-free reload and complete mouse-free Gamepad menu navigation.

---

### `M4`: Text Editing / UTF-16 CJK IME, All 12 Orthogonal Primitives, 100k `VirtualList` & Full `UiReflect` Inspector
- **Owning ADRs**: [ADR-0002](./adr/0002-three-tier-state-and-reactive-bindings.md), [ADR-0005](./adr/0005-incremental-layout-text-ime-and-a11y.md), [ADR-0006](./adr/0006-headless-behaviors-widgets-and-reflection.md)
- **Target Files**: `crates/fret-core/src/text.rs`, `crates/fret-widgets/src/{primitives.rs,inspector.rs,virtual_list.rs}`
- **Deliverables**:
  1. **Text Editing & UTF-16 IME (`fret-core::text`)**:
     - UTF-8 grapheme/word/line navigation (`unicode-segmentation`).
     - Sparse `SecondaryMap<NodeId, TextEditState>` (draft buffer, selection/caret, IME `marked_range`, `is_editing`).
     - Platform UTF-16 IME query/mutation contract (`selected_range_utf16`, `marked_range_utf16`, `text_for_range`, `bounds_for_range`, `char_index_for_point`, `replace_text_in_range_utf16`).
     - Read-gating so incoming `DataStore` updates never clobber active typing, plus rejection of conflicting a11y edits during active IME preedit.
  2. **All 12 Canonical Primitives (`fret-widgets::primitives`)**: Complete interaction + state wiring for `Box`, `Text`, `Sprite` (9-slice), `Button`, `TextInput`, `ScrollView`, `DragNumber` (Unity-style drag-scrubbing numeric control), `Toggle`, `Dropdown`, `TreeView`, `Tabs`, and `Viewport`.
  3. **100k+ Pooled `VirtualList` (`fret-widgets::virtual_list`)**: Integrates `virtualizer` (or Fenwick prefix sums for variable heights) maintaining a fixed `visible + 2*overscan` pool of retained `NodeId` rows, with selection/fold state stored externally in `SelectionModel`.
  4. **Full `UiReflect` Inspector (`fret-widgets::inspector`)**: Collapsible categories + typed editors (`Bool` → `Toggle`, `Int`/`Float`/`Vec3` → `DragNumber`, `Enum` → `Dropdown`, `String` → `TextInput`, `Color` → swatch/fields), emitting `UiAction::SetPath` with `EditPhase::{Begin, Live, Commit, Cancel}` for single-step Undo/Redo coalescing.
- **Prohibitions**: Strictly ≤ 12 primitives; zero hardcoded shadcn/Material 3 styles.
- **Acceptance Gate**: Unit tests for CJK IME preedit/commit/cancel, emoji/grapheme cursor motion, 100k-row `VirtualList` constant pool count, `DragNumber` `Begin..Live..Commit` Undo coalescing, and `UiReflect` round-trip edits.

---

### `M5`: Multi-Window `winit` Host, Incremental `accesskit`, `dockspace` Tear-Out & Vertical Editor Slice
- **Owning ADRs**: [ADR-0001](./adr/0001-hostless-topology-and-budgets.md), [ADR-0005](./adr/0005-incremental-layout-text-ime-and-a11y.md), [ADR-0006](./adr/0006-headless-behaviors-widgets-and-reflection.md)
- **Target Files**: `crates/fret-core/src/semantics.rs`, `crates/fret-host/src/{session.rs,dock.rs,a11y.rs}`, `examples/editor.fret`
- **Deliverables**:
  1. **Host-Neutral Semantics & Incremental `accesskit`**: Sparse `SemanticsNode` column (`DirtyFlags::A11Y`) in `fret-core::semantics`; `fret-host::a11y` emits incremental `accesskit::TreeUpdate` patches for dirty nodes only and routes `accesskit::ActionRequest` into `UiAction` (`ChangeSource::Programmatic`).
  2. **Multi-Window `winit` Host (`fret-host::session`)**: Single shared `wgpu::Device` + `WgpuUiRenderer` across multiple OS windows/surfaces, full OS IME (`winit::event::Ime`) + clipboard + `accesskit` adapter integration.
  3. **`dockspace` Multi-Viewport Integration (`fret-host::dock`)**: Connect `DockHostPort` to `dockspace` supporting splits, tab drag-reordering, and native floating tear-out OS windows sharing the exact same `wgpu::Device` (zero texture copies).
  4. **Vertical Engine-Editor Slice Demo**: Live runnable editor combining 10k-row Scene Hierarchy + zero-copy 3D Scene Viewport + Reflection Inspector with Undo stack + 100k-row Log Console + tear-out floating window.
- **Acceptance Gate**: Incremental `TreeUpdate` unit tests + multi-window tear-out smoke verification + smooth 120fps interaction on the editor slice.

---

### `M6`: Optional `vello_gpu` Offscreen Vector Seam, Live Visual UI Inspector & Streaming Patch Protocol
- **Owning ADRs**: [ADR-0003](./adr/0003-fret-kdl-grammar-and-hot-reload.md), [ADR-0004](./adr/0004-drawlist-and-lean-wgpu-pipeline.md)
- **Target Files**: `crates/fret-wgpu/Cargo.toml`, `crates/fret-wgpu/src/vello_layer.rs`, `crates/fret-data/src/patch.rs`, `crates/fret-widgets/src/inspector.rs`
- **Deliverables**:
  1. **Optional `vello_gpu` Offscreen Vector Escape Hatch (`--features vello`)**: Pre-pass offscreen layer renderer using `vello_gpu::Renderer::render` into cached `wgpu::TextureView`s composited via standard `DrawCmd::ExternalTexture` (working identically in `ScreenOverlay`, `Offscreen`, and `WorldSpace3D`). Default build without `--features vello` has zero `vello_gpu` dependency.
  2. **Live Visual UI Inspector Overlay**: Click any live `NodeId` on screen to inspect computed `Rect`, `NodeStyle`, `DirtyFlags`, and subscribed `PathId`s via `UiSnapshot`, edit properties live through `fret-data::patch`, and export style/prop diffs back to `.fret` KDL.
  3. **Sandboxed Streaming `PatchOp` API**: Clean serializable incremental patch queue (add/update/remove node, set local state, bind action) validated against schema limits — ready for `extism` WASM plugins, game mod scripts, and LLM streaming UI (`siumai`/`mdstream`) with zero JS VM.
- **Acceptance Gate**: Headless `vello_gpu` vector composite test (2D + 3D), default-feature zero-`vello` dep verification, live inspector round-trip test, and streaming `PatchOp` fuzz/validation tests.

---

### `M7`: Flagship Showcase Demos (Native + WebGPU), Engine Adapter Guide & `0.2.0` Release Readiness
- **Owning ADR**: [ADR-0001](./adr/0001-hostless-topology-and-budgets.md)
- **Deliverables**:
  1. **Three Flagship Showcase Demos**:
     - **Game HUD + 3D WorldSpace Diegetic UI + Custom WGSL Shader** (runs on native desktop AND WebGPU in browser);
     - **0ms `.fret` Live Hot-Reload + Visual UI Inspector**;
     - **Zero-Copy 3D Engine Editor (`dockspace` + Reflection Inspector + 100k Virtual Console + optional `vello_gpu` curve overlay)**.
  2. **Engine Interop Guide (`docs/engine-integration.md`)**: Concise ~300-LOC reference adapter blueprint showing how to embed Fret into `nara`, `bevy_reflect` / custom `wgpu` engines, and custom draw hooks (e.g., `spine2d` animated UI).
  3. **`0.2.0` Release Gate**:
     - `cargo fmt --all -- --check`, `cargo test --workspace`, `cargo clippy --workspace --all-targets -- -D warnings`, `python3 tools/check_boundaries.py`;
     - `wasm32-unknown-unknown` build green for all 5 core/renderer crates;
     - `cargo doc --workspace --no-deps` zero broken links/warnings;
     - `cargo publish --dry-run` verified in dependency order (`fret-render` → `fret-core` → `fret-data` → `fret-wgpu` → `fret-widgets` → `fret-host`).
