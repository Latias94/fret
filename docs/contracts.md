# Frozen Core Contracts

Fret keeps its foundational interface surface small, pre-release fearlessly clean (zero legacy compat shims), and directly mirrored in Rust types.

## Contract 1: `DrawList` & Hostless `wgpu` Rendering (`fret-render` + `fret-wgpu`)

See [ADR-0004](./adr/0004-drawlist-and-lean-wgpu-pipeline.md).

1. `DrawList` is a flat, ordered stream of `DrawCmd` values stored in reusable `Vec`s (`DrawList::clear` preserves heap capacity).
2. Coordinates are always surface-local logical pixels (`(0, 0)` top-left, `+x` right, `+y` down), scaled by `UiSurface::scale_factor`. `Color` stores linear RGBA with explicit `from_srgb8` / `from_srgb` / `from_linear` constructors.
3. **Shared vs Per-Surface (`Extract → Prepare → Render`)**:
   - `WgpuUiRenderer` owns device-shared resources (`FxHashMap<PassTargetKey, PipelineSet>` supporting mixed SDR/HDR formats & MSAA sample counts, shared `GlyphAtlas` with `Rgba8UnormSrgb` color emoji pages, shared textures & materials) and never hijacks `device` error callbacks.
   - `UiPassState` owns per-surface instance storage, balanced `BoundsTree` batching, and frame transforms.
   - `render` draws directly into a caller-owned `wgpu::RenderPass` (2D depthless or 3D depth-tested).
4. **Zero-copy viewports**: Callers register/update `ExternalTextureDesc { view, transfer, alpha, filter, owner }` under a `TextureId` (`owner` retained until `on_submitted_work_done`) and emit `DrawCmd::ExternalTexture` (also used by optional `vello_gpu` pre-pass vector layers).
5. **Batchable custom UI shaders**: Callers register custom `wgpu::RenderPipeline`s via `MaterialDesc { shader_clipped, batchable, extra_layout }` conforming to `@group(0)` globals + `@group(1)` instance storage (64-byte inline payload) + optional `@group(2)` bind group.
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
   - Typed Rust handles: `PathKey<T>`, `UiValueCodec`, `ActionInterner`, and `UiBlueprint::extract_manifest()` with `SourceSpan`.
4. **Hostless seams**:
   - **Localization**: Zero-dep `Localizer` trait + `$locale.rev` subscription + `taffy` RTL + `parley` `BaseDirection`/`Locale`.
   - **Assets**: Sans-IO `AssetProvider` (`AssetBytes::{Static, Shared}`, `AssetStatus::{Ready, Pending, NotFound, Error}`, `rev: u64`) + normalized `AssetUri`.
   - **Sandbox**: `MountId` namespaces, `SandboxLimits`/`SandboxPolicy`, and `PatchOp` shadow `BlueprintDraft` validation with atomic rollback.
5. **Engine interop (`UiSchema` + `UiReflect`)**: Engines never couple into `fret-core` or `fret-data`; implementing `UiReflect` enables automatic reflection inspector generation with `EditPhase::{Begin, Live, Commit, Cancel}` Undo coalescing.

---

## Contract 3: Unified Input, Cues, Semantics & Dock Host (`fret-core` + `fret-host`)

See [ADR-0005](./adr/0005-incremental-layout-text-ime-and-a11y.md), [ADR-0006](./adr/0006-headless-behaviors-widgets-and-reflection.md), and [ADR-0007](./adr/0007-unified-input-focus-keymaps-and-dnd.md).

1. **Unified input & 3D pass-through**: `PointerEvents::{Auto, BoxNone, None}` and `UiTree::dispatch_input -> InputResponse { consumed, target, viewport_hit, cursor, pointer_lock }` govern HUD click-through, `PointerCapture`, multi-touch `PointerId`, `ActiveInputDevice` modality tracking, `FocusScope` + scoped `SpatialNav`, pure-data context `Keymap`, and detachable `DragSession`.
2. **Separate sensory cues**: Declarative audio/haptic cues drain via `UiTree::drain_cues() -> Vec<UiCue>` without polluting `UiAction` or Undo stacks.
3. **Unified semantics & observability**: Sparse `SemanticsNode` (`a11y_dirty` tracked separately from frame paint, bit-63 reserved for synthetic `Role::TextRun`), `UiSnapshot`, and opt-in `UiObserver` serve `accesskit`, the self-hosted Visual Inspector, and headless semantic testing from one source of truth.
4. **Atomic multi-viewport docking (`fret-host::dock`)**: Separates logical `SurfaceId` from `HostWindowId` with two-step `PresentationReceipt`, `SetPointerPassthrough`, `ClosePlan`, `KeepLifecycle`, and quiescent GPU-drained window retirement.
