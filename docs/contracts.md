# Core Contracts (0.x — Pre-1.0)

Fret keeps its foundational interface surface small, pre-release fearlessly clean (zero legacy compat shims), and directly mirrored in Rust types.

## Contract 1: `DrawList` & Hostless `wgpu` Rendering (`fret-render` + `fret-wgpu`)

See [ADR-0004](./adr/0004-drawlist-and-lean-wgpu-pipeline.md).

1. `DrawList` is a flat, ordered stream of `DrawCmd` values stored in reusable `Vec`s (`DrawList::clear` preserves heap capacity).
2. Coordinates are always surface-local logical pixels (`(0, 0)` top-left, `+x` right, `+y` down), scaled by `UiSurface::scale_factor`. `Color` stores linear RGBA with explicit `from_srgb8` / `from_srgb` / `from_linear` constructors.
3. **Shared vs Per-Surface (`Extract → Prepare → Render`)**:
   - `WgpuUiRenderer` owns device-shared resources (`FxHashMap<PassTargetKey, PipelineSet>` supporting mixed SDR/HDR formats, MSAA sample counts, and standard-Z `LessEqual` / Reverse-Z `GreaterEqual` `depth_compare`, shared `GlyphAtlas` with `Rgba8UnormSrgb` color emoji pages, shared textures & materials) and never hijacks `device` error callbacks.
   - `UiPassState` owns per-surface instance storage, balanced `BoundsTree` batching, frame transforms, and an unchanged-`DrawList` revision fast-path (0 uploaded bytes on steady frames).
   - `render` draws directly into a caller-owned `wgpu::RenderPass` (2D depthless or 3D depth-tested).
   - Extracted glyph IDs are local to a `TextLayoutCache`. `DrawList` carries its `(font_namespace, font_db_rev)` in the prepare cache key. The shared `GlyphAtlas` uses this pair with each glyph key and raster variant. Re-extract after a font database update and let atlas LRU reclaim old entries.
4. **Zero-copy viewports & bidirectional RenderTextures**: Callers register/update `ExternalTextureDesc { view, transfer, alpha, filter, owner }` under a `TextureId` (`owner` retained until `on_submitted_work_done`) and emit `DrawCmd::ExternalTexture` (also used by `vello_gpu`, Spine2D/Live2D, and 3D preview passes); conversely `UiSurface::Offscreen` renders any `UiTree` onto a caller RenderTexture (including curved 3D meshes mapped via mesh-UV raycast).
5. **Batchable & vertex-pulled custom UI shaders**: Callers register custom `wgpu::RenderPipeline`s (with any `wgpu::BlendState`, e.g., Additive/Multiply) via string-interned `register_material("@pkg/name", MaterialDesc { shader_clipped, batchable, extra_layout })` conforming to `@group(0)` globals + `@group(1)` instance storage (64-byte inline payload) + optional `@group(2)` bind group. `DrawCmd::CustomMaterial` carries `vertex_count: u32` (default `4` for instanced batching; `!= 4` for single-draw vertex-pulled UI particles or Spine2D meshes). No `DrawCmd::CustomMesh` or closures in `DrawList`.
6. **Shader-level clipping & fast-path opacity**: Ordinary `PushClip`/`PopClip` updates per-instance `clip_rect: vec4<f32>` (transformed under affine `PushTransform`) without breaking batches; hardware scissors change only when `MaterialDesc::shader_clipped == false`. Per-node `opacity` folds at extraction with zero pass splits.

---

## Contract 2: `.fret` KDL v2 Grammar, Reactive `DataStore`, Theming, i18n & Assets (`fret-data` + `fret-core`)

See [ADR-0002](./adr/0002-three-tier-state-and-reactive-bindings.md), [ADR-0003](./adr/0003-fret-kdl-grammar-and-hot-reload.md), and [ADR-0008](./adr/0008-theming-i18n-assets-and-sandbox.md).

1. **KDL v2 lexical rules**: Bare `$token` / `$ns::token` for tokens; quoted hex colors (`"#18181b"`); bare numbers = logical `px`/scalars; units/durations use quoted strings (`"50%"`, `"100vw"`, `"180ms"`, `"safe-top+12"`) or KDL v2 type annotations (`(pct)50`, `(ms)180`, `(t)"key"`).
2. **Reserved top-level declarations**: `import`, `tokens`, `theme`, `style`, `state`, `computed`, `keyframes`, `template` (plus optional `extern`/`action` contracts).
3. **Flow, composition & bindings**:
   - `if "{cond}"`, keyed `for item="row" in="{list}" key="id"`, `use "<Template>"`, `slot "<name>"`.
   - One-way `prop="{expr}"` compiles once to `CompiledExpr` (`Direct`, `Format`, RPN `StackOps`, or `Localize`).
   - Two-way `bind:prop="{path}"` with optional `commit="change|blur|enter"`, emitting `UiAction::SetPath { source, path, value, phase, source_kind }`.
   - Typed Rust handles & zero-dep macros: `PathKey<T>`, `UiValueCodec`, `ActionInterner`, `fret_paths!`/`fret_actions!`/`fret_schema!` (`macro_rules!`, zero `syn`/`quote` in core), and `UiBlueprint::extract_manifest()` with `SourceSpan`.
   - External widget & ecosystem conventions ([ADR-0009](./adr/0009-extension-boundaries-testing-macros-and-ecosystem.md)): `MountedBlueprint::take_delta() -> MountDelta` + `CustomTagSpec`, 36-token Canonical Semantic Token Contract (`surface.*`, `text.*`, `accent.*`, `border.*`, `status.*`, `space.*`, `radius.*`, `font.*`), `@<pkg>/<rel-path>` `AssetUri`s, and `<pkg>.<action>` naming.
4. **Hostless seams**:
   - **Localization**: Zero-dep `Localizer` trait + `$locale.rev` subscription + `taffy` RTL + `parley` `BaseDirection`/`Locale`.
   - **Assets**: Sans-IO `AssetProvider` (`AssetBytes::{Static, Shared}`, `AssetStatus::{Ready, Pending, NotFound, Error}`, `rev: u64`) + normalized `AssetUri`.
   - **Sandbox**: `MountId` namespaces, `SandboxLimits`/`SandboxPolicy`, and `PatchOp` shadow `BlueprintDraft` validation with atomic rollback.
5. **Engine interop (`UiSchema` + `UiReflect`)**: Engines never couple into `fret-core` or `fret-data`; implementing `UiReflect` enables automatic reflection inspector generation with `EditPhase::{Begin, Live, Commit, Cancel}` Undo coalescing.
6. **Compiler-free in-place hot-reload** rolls back invalid patches atomically. A reused `NodeId` carries interactive sessions forward only with an explicit ID or row key, the same tag, and the same write bindings and commit policies. Other matches cancel sessions before applying new bindings. `MountDelta::sessions_reset` lets controllers cancel their own transient state for those same nodes.
7. **A blueprint owns its declared children, cascade, and bound properties.** Rust writes bound values through `DataStore` and attaches dynamic children at `host_slot id="..."` or registered `CustomTagSpec` containers. A surviving host container preserves its Rust children and their sibling order. `MountedBlueprint::check_ownership` reports stray attachments. Subtrees outside a mount belong to Rust.
8. **One `DataStore` can serve multiple trees** with shared values, interners, computed paths, and localizer. Subscriptions and pending work are partitioned by `UiTree::id()` (`TreeId`). Each flush settles shared derived work and drains only its target tree. Selector lookup is `O(1)` per subscribed tree, followed by `O(k)` work for matching readers. Layout, clip-culled extraction, and GPU preparation have separate costs.

---

## Contract 3: Unified Input, Cues, Semantics & Dock Host (`fret-core` + `fret-host`)

See [ADR-0005](./adr/0005-incremental-layout-text-ime-and-a11y.md), [ADR-0006](./adr/0006-headless-behaviors-widgets-and-reflection.md), and [ADR-0007](./adr/0007-unified-input-focus-keymaps-and-dnd.md).

1. **Unified input, IME, clipboard & 3D pass-through**: `PointerEvents::{Auto, BoxNone, None}`, `WorldUiHit { x, y, distance, front_facing }`, `InputEvent::PointerLeave { id }`, and `UiTree::dispatch_input -> InputResponse { consumed, accepts_text, target, viewport_hit, cursor, pointer_lock }` govern HUD click-through, depth-sorted 3D WorldSpace UI vs 3D scene arbitration, `PointerCapture`, multi-touch `PointerId`, `ActiveInputDevice` modality tracking, `FocusScope` + scoped `SpatialNav`, pure-data context `Keymap`, and detachable `DragSession`. `UiTree::ime_query()` exposes host IME intent/purpose/logical candidate rect, `UiTree::{copy_selection, cut_selection, paste_text}` expose `SECRET`-aware hostless clipboard helpers, and `UiTree::{has_dirty_visuals, has_active_animations}` support idle redraw scheduling.
2. **Separate sensory cues**: Declarative audio/haptic cues drain via `UiTree::drain_cues() -> Vec<UiCue>` (carrying caller-tagged controller `seat: u32`) without polluting `UiAction` or Undo stacks.
3. **Unified semantics & lightweight observability spine**: Sparse `SemanticsNode` (`a11y_dirty` tracked separately from frame paint, bit-63 reserved for synthetic `Role::TextRun`), `fret-core::observe` (`InvalidationCause`, `CoreFrameStats` with `semantics_fingerprint`/`draw_list_fingerprint`, opt-in `UiObserver`, `UiSnapshot`), and `FrameStats::batch_breaks` serve `accesskit`, the self-hosted Visual Inspector, and external Flutter-grade `fret-test` from one source of truth with zero release overhead.
4. **Atomic multi-viewport docking (`fret-host::dock`)**: Separates logical `SurfaceId` from `HostWindowId` with two-step `PresentationReceipt`, `SetPointerPassthrough`, `ClosePlan`, `KeepLifecycle`, and quiescent GPU-drained window retirement.
5. **External widget controllers** receive the routed input event and response, can capture the pointer on `PointerDown`, and publish actions, cues, and semantics through `UiTree`. `HostApp::handle_semantic_action` receives validated `SemanticActionRequest`s before the built-in widget controller. The standalone DragNumber and CurveEditor tests run without `fret-widgets` and share the same extension seams as the composition test. [ADR-0009](./adr/0009-extension-boundaries-testing-macros-and-ecosystem.md)
