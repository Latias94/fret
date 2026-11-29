# Core Contracts (0.x — Pre-1.0)

Fret keeps its foundational interface surface small, pre-release fearlessly clean (zero legacy compat shims), and directly mirrored in Rust types.

## Contract 1: `DrawList` & Hostless `wgpu` Rendering (`fret-render` + `fret-wgpu`)

See [ADR-0004](./adr/0004-drawlist-and-lean-wgpu-pipeline.md).

1. `DrawList` is a flat, ordered stream of `DrawCmd` values stored in reusable `Vec`s (`DrawList::clear` preserves heap capacity).
2. Coordinates are always surface-local logical pixels (`(0, 0)` top-left, `+x` right, `+y` down), scaled by `UiSurface::scale_factor`. `Color` stores linear RGBA with explicit `from_srgb8` / `from_srgb` / `from_linear` constructors.
3. **Shared vs Per-Surface (`Extract → Prepare → Render`)**:
   - `WgpuUiRenderer` owns device-shared resources (`FxHashMap<PassTargetKey, PipelineSet>` supporting mixed SDR/HDR formats, MSAA sample counts, and standard-Z `LessEqual` / Reverse-Z `GreaterEqual` `depth_compare`, shared `GlyphAtlas` with `Rgba8UnormSrgb` color emoji pages, shared textures & materials) and never hijacks `device` error callbacks.
   - `UiPassState` owns per-surface instance storage, balanced `BoundsTree` batching, and frame transforms. Reuse checks the draw list identity, revision, and font scope, the logical size and scale, the 2D/3D mode, the pass target, and the revisions of resources in its batches. A hit uploads zero instance and atlas bytes.
   - `renderer.render(&pass_state, &mut pass, projection)` records draws directly into a caller-owned `wgpu::RenderPass`. World projection supplied to `render`, world model matrix and pixels-per-unit supplied to `prepare`, glyph gamma, HDR white scale, and target encoding affect uniforms only.
   - Extracted glyph IDs are local to a `TextLayoutCache`. The shared atlas and rasterizer use the list's `(font_namespace, font_db_rev)` scope. Manual lists receive unique namespaces and can share one allocated with `fret_render::next_font_namespace()`. Re-extract or advance the manual revision after a font database change. Prepared glyph instances pin their atlas tiles until retirement, so LRU eviction and whitespace cache resets preserve cached instances. `clear_glyph_atlas()` invalidates the next prepare of surfaces with glyph instances.
4. **Zero-copy viewports and bidirectional render textures.** Register `ExternalTextureDesc { view, transfer, alpha, filter, owner }` under a `TextureId`. `DrawCmd::ExternalTexture` samples the producer's view. The recorded pass retains the `owner` lease through GPU completion. Replacing a view, filter, or lease with the same alpha and transfer modes updates prepared draws with zero instance uploads. A mode change or removal invalidates only states using that texture. `UiSurface::Offscreen` draws onto a caller render texture.
5. **Batchable and vertex-pulled custom UI shaders.** Call `register_material("@pkg/name", MaterialDesc { target, pipeline, shader_clipped, batchable, extra_layout })`. The pipeline receives globals at group 0, instance storage with a 64-byte payload at group 1, and an optional caller binding at group 2. `set_material_bind_group` updates prepared draws with zero instance uploads. Pipeline replacement and removal invalidate only states using the affected registration. `DrawCmd::CustomMaterial` uses `vertex_count == 4` for instanced quads. Other counts draw in paint order for vertex-pulled geometry.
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
6. **Compiler-free in-place hot-reload** validates the candidate and journals touched store paths before committing. Reused `NodeId`s migrate sessions on compatible explicit IDs or row keys with matching tags, write paths, and commit policies. A positional ancestor reset also resets keyed descendants. Runtime refreshes can preserve unkeyed nodes with unchanged source identities and bindings. Cancel controller state on `MountDelta::sessions_reset` before rebinding, and release removed nodes on `MountDelta::removed`.
7. **A blueprint owns its declared children, cascade, and bound properties.** Rust writes bound values through `DataStore` and attaches dynamic children at trusted `host_slot id="..."` or registered `CustomTagSpec` containers. A surviving host container preserves its Rust children and their sibling order. Retagging a `host_slot` removes the old container and its attached subtree. `MountedBlueprint::check_ownership` reports stray attachments. Subtrees outside a mount belong to Rust.
8. **Mount ownership and shared state.** A mount verifies its owning tree and store. Local `state`, `computed`, and authored tokens belong to a unique mount namespace. Unmounting releases its declarations and values. Host paths and system tokens remain shared. `extern` kind and read-only contracts remain active until their last mount releases them. Host writes must match the declared kind, and read-only paths reject UI writes.
9. **Local reactive work.** `DataStore::flush` settles shared computed paths and drains bindings only for its target tree. `MountedBlueprint::flush` drains only that mount's bindings. Value changes notify structural readers by path. Computed graph replacement sorts only computed paths and their dependency edges. Selector lookup is `O(1)` per subscribed tree, followed by `O(k)` work for matching readers.

---

## Contract 3: Unified Input, Cues, Semantics & Dock Host (`fret-core`, `fret-a11y`, `fret-host`)

See [ADR-0005](./adr/0005-incremental-layout-text-ime-and-a11y.md), [ADR-0006](./adr/0006-headless-behaviors-widgets-and-reflection.md), and [ADR-0007](./adr/0007-unified-input-focus-keymaps-and-dnd.md).

1. **Unified input, IME, clipboard and 3D pass-through.** `UiTree::dispatch_input` routes pointer, keyboard, gamepad, and IME events and returns `InputResponse`. `can_interact_in(root, id, intent)` enforces reachability, ancestor availability, modal and focus scopes, and read-only editing for input and semantic requests. `ime_query(root)` and the clipboard helpers take the surface root. Respect `InputResponse::consumed`, `viewport_hit`, and `pointer_lock` when arbitrating 2D overlays, 3D ray hits, or engine capture.
2. **Separate sensory cues**: Declarative audio/haptic cues drain via `UiTree::drain_cues() -> Vec<UiCue>` (carrying caller-tagged controller `seat: u32`) without polluting `UiAction` or Undo stacks.
3. **Unified semantics and lightweight observability.** `SemanticsNode` drives AccessKit, the Visual Inspector, and `fret-test`. The sparse `a11y_dirty` map distinguishes transform-only changes from full node updates. Parent-local bounds let AccessKit scroll a published container without republishing its descendants or text runs. `UiObserver`, `UiSnapshot`, and `FrameStats` expose opt-in frame observations and upload counters.
4. **Atomic multi-viewport docking (`fret-host::dock`)**: Separates logical `SurfaceId` from `HostWindowId` with two-step `PresentationReceipt`, `SetPointerPassthrough`, `ClosePlan`, `KeepLifecycle`, and quiescent GPU-drained window retirement.
5. **External widget controllers** receive routed input, may capture the pointer, and publish actions, cues, and semantics through `UiTree`. `HostApp::handle_semantic_action` gets first claim on validated activation, numeric edits, expansion, and collapse. Returning `false` allows the built-in controller to try the request. String edits go directly to the core text editor. An open menu's trigger may receive activation to close it. [ADR-0009](./adr/0009-extension-boundaries-testing-macros-and-ecosystem.md)
6. **Overlay lifetime and input.** Menus and modals shield background input. Non-modal popovers expose it. A linked menu group closes together on outside light dismissal and can forward the dismissing press when configured. Placed layers use their measured bounds and track the anchor. Tooltip timing uses the caller's clock and its layers pass input through. For desktop overflow, `HostCommand::OpenPopup` presents a distinct `SurfaceId` supplied via `add_tab` or `restore_tab`. It follows the owning surface until it or its anchor goes away. `HostCommand::ClosePopup` explicitly retires that popup surface. [ADR-0007](./adr/0007-unified-input-focus-keymaps-and-dnd.md)
