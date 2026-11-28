# Fret Development Plan (Codex-Executable Roadmap)

This document is the single authoritative execution plan for building **Fret** from Phase 1 through
Phase 4. Work is partitioned into **16 sequential, self-contained Work Units**.

---

## Codex Execution Protocol

- **Trunk-based workflow**: Commit/implement directly on `main` (no feature branches or worktrees unless requested).

When handing any Work Unit (e.g., `P1-U2`) to Codex or an engineering agent, use this prompt:

> Implement **`<UNIT-ID>`** directly on `main` strictly according to `docs/development-plan.md`, the cited ADRs in
> `docs/adr/`, and all rules in `AGENTS.md`. Stay within the unit's target files and LOC delta.
> Do not add crates, do not weaken lints or boundary gates, and verify all 4 required checks pass
> before finishing.

Every unit MUST finish with all 4 gates green:

```bash
cargo fmt --all -- --check
cargo test --workspace
cargo clippy --workspace --all-targets -- -D warnings
python3 tools/check_boundaries.py
```

---

## Phase 1: Hostless `wgpu` Core + 3D Embedding & Perf Gate (Weeks 2–4)

**Phase 1 Exit Gate (Hard Stop-Line)**:
Before starting Phase 2, an actual `wgpu` executable demo and benchmark must pass:
1. Embedded 3D rotating-cube `wgpu` scene running simultaneously:
   - Screen-space HUD overlay,
   - Zero-copy embedded 3D scene `ExternalTexture` viewport panel,
   - 3D `WorldSpace3D` interactive UI panel clickable via 3D raycast (`ray_plane_to_ui_point`).
2. Benchmark on **10,000 visible nodes + 2,000 text nodes** with 1 local value update:
   - CPU update + layout + extract + `prepare` **< 0.5 ms**,
   - GPU draw calls **< 10**,
   - Steady-frame heap allocations **= 0**.
3. `cargo check --target wasm32-unknown-unknown -p fret-render -p fret-core -p fret-data -p fret-wgpu -p fret-widgets` compiles cleanly.

### `P1-U1`: Incremental `taffy` Layout Bridge `[DONE]`
- **Owning ADR**: [ADR-0005](./adr/0005-incremental-layout-text-ime-and-a11y.md)
- **Target Files**: `Cargo.toml` (add `taffy`), `crates/fret-core/Cargo.toml`, `crates/fret-core/src/layout.rs`, `crates/fret-core/src/tree.rs`
- **Scope**:
  - Mirror `UiTree`'s `SlotMap<NodeId, _>` 1:1 into a persistent `taffy::TaffyTree<NodeId>` via `SecondaryMap<NodeId, taffy::NodeId>`.
  - Expand `NodeStyle` with essential flex/grid/size/padding/margin/gap/align/justify/position fields mapped cleanly to `taffy::Style`.
  - Track subtree dirty counters so `layout_tree(&mut UiTree, viewport_size, measure_fn)` syncs only `DirtyFlags::LAYOUT` nodes, writes absolute `Rect`s back into `UiTree::bounds`, and supports leaf measure caching keyed by `(NodeId, known_size_bits, avail_space_key, content_rev)`.
- **Explicit Prohibitions**: No fallback layout engine outside `taffy`; no full-tree rebuilds on partial edits.
- **Acceptance**: Unit tests covering flex row/col, nested padding/gap, dynamic child insert/remove, containment re-layout, and verifying untouched sibling subtrees skip re-sync.
- **LOC Budget**: ≤ 650 LOC.

### `P1-U2`: Native `parley` Text Shaping & Two-Tier Cache
- **Owning ADR**: [ADR-0005](./adr/0005-incremental-layout-text-ime-and-a11y.md)
- **Target Files**: `Cargo.toml` (add `parley`, `swash` or `skrifa` as needed), `crates/fret-core/Cargo.toml`, `crates/fret-core/src/text.rs`
- **Scope**:
  - Own a persistent `parley::FontContext` and reusable `parley::LayoutContext` scratch buffer.
  - Delegate wrapping (UAX#14), bidi, font fallback, and alignment directly to `parley::Layout::break_all_lines(max_width)`.
  - Implement `TextLayoutCache` keyed by `(text_hash, style_hash, font_db_rev, max_width_bits, scale_bits)` (ignoring `max_width` when unwrapped & start-aligned).
  - Expose separate `measure_intrinsic(...) -> (f32, f32)` (for `taffy` probes without building glyph runs) and `shape_glyph_runs(...)` (emitting `PositionedGlyph`s).
- **References**: `repo-ref/parley/`
- **Explicit Prohibitions**: Never implement a custom line-wrapper over `parley`.
- **Acceptance**: Unit tests verifying wrapping, cache hit on unchanged text/width, invalidation on text/scale change, and zero glyph-vector allocation during `measure_intrinsic`.
- **LOC Budget**: ≤ 700 LOC.

### `P1-U3`: Dirty-Aware `UiTree → DrawList` Extraction
- **Owning ADR**: [ADR-0004](./adr/0004-drawlist-and-lean-wgpu-pipeline.md)
- **Target Files**: `crates/fret-core/src/paint.rs`, `crates/fret-render/src/draw_list.rs`
- **Scope**:
  - Implement `extract_draw_list(tree: &UiTree, root: NodeId, text_cache: &TextLayoutCache, out: &mut DrawList)`.
  - Traverse visible tree in deterministic paint/z-order, emitting `SdfQuad`, `Sprite` (with `NineSliceInsets`), `GlyphRun`, `ExternalTexture`, `CustomMaterial`, and `PushClip`/`PopClip` only for `clip_children == true`.
  - Reuse `DrawList` internal `Vec` capacities via `out.clear()` so steady-frame extraction performs **0 heap allocations**.
- **Explicit Prohibitions**: Never emit per-label clip rectangles or clone `UiTree` subtrees during paint.
- **Acceptance**: Unit tests verifying clip balance, z-index ordering, 9-slice & external viewport command emission, and zero capacity growth across repeated frames.
- **LOC Budget**: ≤ 450 LOC.

### `P1-U4`: Concrete `fret-wgpu` Pipelines, `BoundsTree` Batching & Glyph Atlas
- **Owning ADR**: [ADR-0004](./adr/0004-drawlist-and-lean-wgpu-pipeline.md)
- **Target Files**: `Cargo.toml` (add `etagere`, `swash`), `crates/fret-wgpu/Cargo.toml`, `crates/fret-wgpu/src/{renderer.rs,batch.rs,atlas.rs}`, `crates/fret-wgpu/src/shaders/{sdf_quad.wgsl,sprite.wgsl,glyph.wgsl,external_texture.wgsl}`
- **Scope**:
  - Single grow-only `STORAGE | COPY_DST` instance buffer + procedural `TriangleStrip 0..4` (zero vertex buffers).
  - `@group(0)` uniform (`view_proj: mat4x4<f32>`, `viewport_size`, `premultiplied_alpha`, `GammaParams`); cache 2 pipeline variants per primitive (2D depthless vs 3D depth-tested `LessEqual`, `depth_write_enabled: false`).
  - Implement the 4 lean WGSL shaders (≤ 5 WGSL files total):
    1. `sdf_quad.wgsl`: analytical rounded rect + border + `SIMPLE_PRIMITIVE_FLAG` fast path + Raph Levien `erf7` single-draw drop/inset shadow + per-instance `clip_rect`.
    2. `sprite.wgsl`: fragment-shader 9-slice UV remapping (1 instance instead of 9 quads) + tint + `clip_rect`.
    3. `glyph.wgsl`: `R8Unorm` monochrome gamma/contrast mask + `Rgba8Unorm` color emoji + `clip_rect`.
    4. `external_texture.wgsl`: zero-copy external `wgpu::TextureView` quad + `clip_rect`.
  - `batch.rs`: GPUI-style compact `BoundsTree` (R-tree, `MAX_CHILDREN = 12`, capacity-preserving `clear()`) + overlap-aware permutation batching coalescing by `(order, pipeline, texture_id)`, preserving barriers at `CustomMaterial` and `ExternalTexture`.
  - `atlas.rs`: `etagere::BucketedAtlasAllocator` managing `R8Unorm` and `Rgba8Unorm` pages, 1px padding, q4 subpixel binning, batched `queue.write_texture`, and frame-serial LRU eviction.
- **References**: `repo-ref/zed/crates/gpui_wgpu/src/{wgpu_renderer.rs,wgpu_atlas.rs,shaders.wgsl}`, `repo-ref/zed/crates/gpui/src/{bounds_tree.rs,scene.rs}`, `repo-ref/vello/glifo/src/atlas/cache.rs`
- **Explicit Prohibitions**: ≤ 5 WGSL files; no hardware `set_scissor_rect` per text label; no speculative GPU chunk-reassembly cache.
- **Acceptance**: Headless `wgpu` offscreen pixel tests (SDF rect/shadow, 9-slice sprite, text glyph, external texture, 3D perspective quad) + batch count assertion (< 10 batches for mixed 1k quads + 1k glyphs).
- **LOC Budget**: ≤ 2,800 LOC (Rust) + ≤ 4 WGSL files.

### `P1-U5`: Phase 1 Embedded 3D Sandbox, 10k-Node Benchmark & WASM Gate
- **Owning ADRs**: [ADR-0001](./0001-hostless-topology-and-budgets.md), [ADR-0004](./0004-drawlist-and-lean-wgpu-pipeline.md)
- **Target Files**: `examples/embedded_3d_sandbox/`, `benches/local_update_10k.rs` (configured as dev/bench targets without adding core workspace crates)
- **Scope**:
  - Build a minimal hostless 3D rotating-cube `wgpu` app that embeds Fret directly into its own `RenderPass` showing:
    1. Screen-space HUD overlay,
    2. Zero-copy embedded 3D scene `ExternalTexture` mini-viewport,
    3. Interactive `WorldSpace3D` floating UI panel clickable via 3D raycast.
  - Build the 10k-node + 2k-text benchmark measuring CPU local-update time, draw-call count (`FrameStats`), and steady-frame allocation count.
  - Verify `wasm32-unknown-unknown` compilation for all 5 hostless/renderer crates.
- **Acceptance**: All Phase 1 Exit Gate metrics pass on real hardware (`< 0.5ms CPU`, `< 10 draw calls`, `0 steady-frame allocs`, WASM check green).

---

## Phase 2: Data-Driven Reactivity, 0ms Hot-Reload & Game UI (Weeks 5–7)

**Phase 2 Exit Gate**:
1. Editing a `.fret` KDL file or `.wgsl` material updates the running app in **< 16ms** while preserving focus, scroll offset, and input draft state.
2. Diamond computed dependencies produce zero glitches; changing `selected_id` in a 10k-row list dirties strictly 2 nodes.
3. Full game menu navigable purely via Gamepad/Keyboard `SpatialNav`.

### `P2-U1`: Static-DAG `CompiledExpr`, Topological Flush & O(1) Selector Fanout
- **Owning ADR**: [ADR-0002](./adr/0002-three-tier-state-and-reactive-bindings.md)
- **Target Files**: `crates/fret-data/src/{value.rs,expr.rs,store.rs}`
- **Scope**:
  - Implement `CompiledExpr` (`Direct(PathId)`, `Format`, RPN `StackOps` with `+ - * / % == != < <= > >= && || ! ?: clamp min max round`).
  - Add `SlotKind::Source | Derived { expr, rank }` with cycle detection and ascending-`rank` topological `DataStore::flush(&mut UiTree)` with equality cutoff.
  - Implement `vercel-ui`-style O(1) value-indexed selector fanout (`selects`) for `selected`/`highlighted` bindings.
  - Implement `nsh`-style `node_bindings` swap-remove reverse index for O(k) unsubscription.
  - Add `PathOrigin::{Host, Local}` auto-apply semantics for local `UiAction::SetPath`.
- **References**: `repo-ref/vercel-ui/packages/core/src/foundation/kernel/selects.ts`, `repo-ref/nsh/crates/nsh-core/src/reactive.rs`
- **Acceptance**: Unit tests for diamond DAG glitch-freedom, cycle rejection, O(1) selector fanout (2 nodes dirtied out of 10k), O(k) unsubscribe, and local vs host `SetPath` routing.
- **LOC Budget**: ≤ 900 LOC.

### `P2-U2`: Full `.fret` KDL Directives, Style Cascade & 0ms In-Place Hot-Reload
- **Owning ADR**: [ADR-0003](./adr/0003-fret-kdl-grammar-and-hot-reload.md)
- **Target Files**: `crates/fret-data/src/{blueprint.rs,patch.rs}`
- **Scope**:
  - Extend `.fret` KDL parser for `state`, `computed`, `if`, `for` (keyed), `use` + `slot`, `bind:*`, `commit="change|blur|enter"`, pseudo-state styles (`:hover`, `:active`, `:focus`, `:disabled`), and `transition`.
  - Implement `mount_blueprint` and `patch_blueprint` (in-place reconciliation matching `(parent, id/key)` then `(parent, tag, ordinal)` so surviving nodes keep `NodeId` and all SoA transient state).
  - Implement keyed `for` list reconciliation (prefix fast-path + `FxHashMap<RowKey, NodeId>`).
  - Enforce 4-tier style cascade (`BaseStyle < PseudoState < Inline/BoundProp < ActiveTransition`).
- **References**: `repo-ref/nsh/crates/nsh-core/src/element/flow.rs`, `repo-ref/json-render/packages/core/src/`
- **Acceptance**: Unit tests proving focus/scroll/draft survive `.fret` reload, syntax errors keep live tree intact with span diagnostics, and keyed list reorder preserves node identity.
- **LOC Budget**: ≤ 1,100 LOC.

### `P2-U3`: Composable Headless Behavior Engines (`fret-core::behaviors`)
- **Owning ADR**: [ADR-0006](./adr/0006-headless-behaviors-widgets-and-reflection.md)
- **Target Files**: `crates/fret-core/src/behaviors.rs`, `crates/fret-core/src/input.rs`
- **Scope**:
  - Implement pure-Rust data structs:
    - `RovingFocus` + 2D geometric `SpatialNav` (Gamepad/Keyboard) + `FocusRecovery`,
    - `SelectionModel` (single, multi, Shift-range over external `RowKey`s),
    - `LayerStack` (nested popovers/menus/modals/toasts with light-dismissal & modal barrier) + `compute_placement` (flip/shift anchor math),
    - Analytic `SpringSolver` (`solve_spring`) + `TransitionTrack` (frame-ticked style interpolation),
    - `KeepLifecycle` (`Keep | Release | Destroy`),
    - Lightweight `UiSnapshot` + optional change observer hook (~200 LOC).
- **References**: `repo-ref/vercel-ui/packages/core/src/foundation/{focus,selection,motion,platform}/`
- **Explicit Prohibitions**: Zero closures, zero `WeakMap`-style dynamic graphs, zero DOM assumptions.
- **Acceptance**: Deterministic unit tests for gamepad 2D navigation, modal focus trapping/restoration, Shift-range selection, popup flip/shift clamping, spring convergence, and `Keep -> Release -> Keep`.
- **LOC Budget**: ≤ 1,100 LOC.

### `P2-U4`: Custom WGSL Materials, `tex-packer` Atlas Loader & Live Hot-Reload Demo
- **Owning ADRs**: [ADR-0003](./adr/0003-fret-kdl-grammar-and-hot-reload.md), [ADR-0004](./adr/0004-drawlist-and-lean-wgpu-pipeline.md)
- **Target Files**: `crates/fret-wgpu/src/renderer.rs`, `crates/fret-host/src/hot_reload.rs`, `examples/hud.fret`
- **Scope**:
  - Wire end-to-end `CustomMaterial` binding (`@group(0)` globals + `@group(1)` 64B inline uniforms) in `fret-wgpu` with an example custom WGSL shader (e.g., radial cooldown / glowing health bar).
  - Add minimal `tex-packer` JSON atlas descriptor loader into `Sprite` `UvRect` + `NineSliceInsets` lookup.
  - Implement `notify`-backed `.fret` and `.wgsl` file watcher in `fret-host::hot_reload`.
- **Acceptance**: Live demo modifies `examples/hud.fret` on disk and reflects changes in < 16ms with preserved focus/state; gamepad navigation operates full menu without mouse.
- **LOC Budget**: ≤ 650 LOC.

---

## Phase 3: Standalone Multi-Viewport Editor Slice (`dockspace`, IME, A11y, Inspector) (Weeks 8–10)

**Phase 3 Exit Gate**:
Run a real vertical engine-editor slice (Scene Hierarchy + zero-copy 3D Scene Viewport + Reflection Inspector with Undo coalescing + 100k-row Console + floating tear-out window via `dockspace`) with full CJK IME input and AccessKit screen-reader updates.

### `P3-U1`: Text Editing, Grapheme Navigation & UTF-16 Platform IME
- **Owning ADR**: [ADR-0005](./adr/0005-incremental-layout-text-ime-and-a11y.md)
- **Target Files**: `crates/fret-core/src/text.rs`
- **Scope**:
  - Implement UTF-8 grapheme/word/line navigation (`unicode-segmentation`).
  - Add sparse `SecondaryMap<NodeId, TextEditState>` column (draft buffer, selection/caret, `marked_range` IME preedit, `is_editing`).
  - Expose UTF-16 platform IME query/mutation API (`selected_range_utf16`, `marked_range_utf16`, `text_for_range`, `bounds_for_range`, `char_index_for_point`, `replace_text_in_range_utf16`).
  - Gate incoming `DataStore` updates while `is_editing` is true; reject conflicting a11y edits during active IME preedit.
- **Acceptance**: Comprehensive unit tests covering CJK IME preedit/commit/cancel, multi-byte grapheme/emoji cursor motion, word selection, and `is_editing` read-gating.
- **LOC Budget**: ≤ 750 LOC.

### `P3-U2`: Complete 12 Orthogonal Primitives, Pooled `VirtualList` & Full `UiReflect` Inspector
- **Owning ADR**: [ADR-0006](./adr/0006-headless-behaviors-widgets-and-reflection.md)
- **Target Files**: `crates/fret-widgets/src/{primitives.rs,inspector.rs,virtual_list.rs}`
- **Scope**:
  - Complete interaction wiring for all 12 primitives (`Box`, `Text`, `Sprite`, `Button`, `TextInput`, `ScrollView`, `DragNumber`, `Toggle`, `Dropdown`, `TreeView`, `Tabs`, `Viewport`).
  - Implement `VirtualList` backed by `virtualizer` (or Fenwick prefix sums) maintaining a fixed pool of `visible + 2*overscan` retained `NodeId`s for 100k+ rows.
  - Complete `build_inspector` generating `Toggle` / `DragNumber` / `Dropdown` / `TextInput` / collapsible categories from `UiSchema`, emitting `UiAction::SetPath` with `EditPhase::{Begin, Live, Commit, Cancel}` for single-command Undo coalescing.
- **Explicit Prohibitions**: Strictly ≤ 12 primitives; zero hardcoded shadcn/Material 3 styles.
- **Acceptance**: Unit tests for 100k-row `VirtualList` constant pool size, `DragNumber` `Begin..Live..Commit` Undo coalescing, and `UiReflect` round-trip edits.
- **LOC Budget**: ≤ 1,600 LOC.

### `P3-U3`: Host-Neutral Incremental Semantics & `accesskit` Bridge
- **Owning ADR**: [ADR-0005](./adr/0005-incremental-layout-text-ime-and-a11y.md)
- **Target Files**: `crates/fret-core/src/semantics.rs`, `crates/fret-host/src/a11y.rs`
- **Scope**:
  - Add sparse `SemanticsNode` column on `UiTree` with `DirtyFlags::A11Y`.
  - Implement `fret-host::a11y` converting only `DirtyFlags::A11Y` dirty nodes into incremental `accesskit::TreeUpdate` patches and routing `accesskit::ActionRequest` into `UiAction` (`ChangeSource::Programmatic`).
- **Acceptance**: Unit tests verifying incremental `TreeUpdate` contains only changed nodes and rejects text edits during active IME composition.
- **LOC Budget**: ≤ 650 LOC.

### `P3-U4`: Multi-Window `winit` Host, `dockspace` Integration & Editor Slice Demo
- **Owning ADRs**: [ADR-0001](./adr/0001-hostless-topology-and-budgets.md), [ADR-0006](./adr/0006-headless-behaviors-widgets-and-reflection.md)
- **Target Files**: `crates/fret-host/src/{session.rs,dock.rs}`, `examples/editor.fret`
- **Scope**:
  - Implement full multi-window `winit` event loop + per-window `wgpu::Surface` sharing one `wgpu::Device` & `WgpuUiRenderer`.
  - Connect `DockHostPort` to `dockspace` for docking splits, tab reordering, and native floating tear-out windows.
  - Wire OS IME events (`winit::event::Ime`) and `accesskit` window adapter into `HostSession`.
  - Build the vertical editor slice demo (10k-row Hierarchy + zero-copy 3D Scene Viewport + Reflection Inspector + 100k-row Console + floating tear-out window).
- **Acceptance**: Manual + automated multi-window smoke passes; tearing out a panel shares the same `wgpu::Device` with zero texture copies.
- **LOC Budget**: ≤ 1,200 LOC.

---

## Phase 4: Optional Vector Escape Hatch & Showcase Release (Weeks 11–12+)

### `P4-U1`: Optional `vello_gpu` Offscreen Vector Layer Seam
- **Owning ADR**: [ADR-0004](./adr/0004-drawlist-and-lean-wgpu-pipeline.md)
- **Target Files**: `crates/fret-wgpu/Cargo.toml` (optional `vello` feature), `crates/fret-wgpu/src/vello_layer.rs`
- **Scope**:
  - Behind `--features vello`, expose a pre-pass offscreen layer renderer using `vello_gpu::Renderer::render` into cached `wgpu::TextureView`s registered as `TextureId`s.
  - Composite vector layers (SVG, curves, diagrams) via `DrawCmd::ExternalTexture` so they work uniformly in ScreenOverlay, Offscreen, and WorldSpace3D.
- **Acceptance**: Headless offscreen test renders a Bezier vector layer into `ExternalTexture` and composites on both 2D overlay and 3D world-space quad; default build without `--features vello` has zero `vello_gpu` dependency.
- **LOC Budget**: ≤ 500 LOC.

### `P4-U2`: Live Visual UI Inspector Overlay
- **Owning ADR**: [ADR-0003](./adr/0003-fret-kdl-grammar-and-hot-reload.md)
- **Target Files**: `crates/fret-widgets/src/inspector.rs`, `crates/fret-data/src/patch.rs`
- **Scope**:
  - Pick any live `NodeId` on screen, inspect its computed `Rect`, `NodeStyle`, `DirtyFlags`, and bound `PathId`s via `UiSnapshot`, and apply live style/property patches back into `UiTree` (and optionally serialize diff back to `.fret` KDL).
- **LOC Budget**: ≤ 500 LOC.

### `P4-U3`: Three Public Showcase Demos & Release Verification
- **Scope**:
  1. **WebGPU 3D WorldSpace Game HUD + Custom WGSL Shader Demo** (browser + native);
  2. **0ms `.fret` Hot-Reload + Visual UI Inspector Demo**;
  3. **Embedded Zero-Copy 3D Engine Editor (`dockspace` + Reflection Inspector + 100k Virtual Console) Demo**.
- **Acceptance**: Full `cargo test --workspace`, `cargo clippy --workspace --all-targets -- -D warnings`, `python3 tools/check_boundaries.py`, and WASM build all green.
