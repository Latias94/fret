# Frozen Core Contracts

Fret keeps its foundational interface surface small and directly mirrored in Rust types.

## Contract 1: `DrawList` & Hostless `wgpu` Rendering (`fret-render` + `fret-wgpu`)

See [ADR-0004](./adr/0004-drawlist-and-lean-wgpu-pipeline.md).

1. `DrawList` is a flat, ordered stream of `DrawCmd` values stored in reusable `Vec`s (`DrawList::clear` preserves heap capacity).
2. Coordinates are always surface-local logical pixels (`(0, 0)` top-left, `+x` right, `+y` down), scaled by `UiSurface::scale_factor`.
3. `WgpuUiRenderer` follows **Extract → Prepare → Render**:
   - `prepare(&mut self, device, queue, draw_list, surface)` batches non-overlapping primitives (`BoundsTree`), flushes dirty glyph atlas uploads, and writes one contiguous GPU instance storage buffer.
   - `render<'a>(&'a self, render_pass: &mut wgpu::RenderPass<'a>, view_proj: [[f32; 4]; 4])` draws directly into a caller-owned pass (2D depthless or 3D depth-tested).
4. **Zero-copy viewports**: Callers register external `wgpu::TextureView`s under a `TextureId` and emit `DrawCmd::ExternalTexture` (also used by optional `vello_gpu` pre-pass vector layers).
5. **Custom UI shaders**: Callers register custom `wgpu::RenderPipeline`s conforming to `@group(0)` globals + `@group(1)` instance storage under a `MaterialId` and emit `DrawCmd::CustomMaterial` with up to 64 bytes of inline uniform data.
6. **Shader-level clipping**: Ordinary `PushClip`/`PopClip` updates per-instance `clip_rect: vec4<f32>` without breaking hardware batches; hardware scissor changes occur only at explicit `CustomMaterial` barriers.

---

## Contract 2: `.fret` KDL Grammar, Reactive `DataStore` & `UiReflect` (`fret-data` + `fret-core`)

See [ADR-0002](./adr/0002-three-tier-state-and-reactive-bindings.md) and [ADR-0003](./adr/0003-fret-kdl-grammar-and-hot-reload.md).

1. **Top-level `.fret` KDL v2 declarations**: `style "<selector>"`, `state "<path>" <default>`, `computed "<path>" "<expr>"`, `template "<Name>"`.
2. **Flow & composition directives**: `if "{cond}"`, `for item="row" in="{list}" key="id"`, `use "<Template>"`, `slot "<name>"`.
3. **Bindings & actions**:
   - One-way: `prop="{expr}"` compiles once to `CompiledExpr` (`Direct`, `Format`, or RPN `StackOps`).
   - Two-way: `bind:prop="{path}"` with optional `commit="change|blur|enter"`, emitting `UiAction::SetPath { source, path, value, phase: EditPhase, source_kind: ChangeSource }`.
   - Event triggers: `on-click="<action>"` emits `UiAction::Trigger { source, action, source_kind }`.
4. **Engine interop (`UiSchema` + `UiReflect`)**:
   - Engines never couple into `fret-core` or `fret-data`.
   - Implementing `UiReflect` enables automatic reflection inspector generation with `EditPhase::{Begin, Live, Commit, Cancel}` Undo/Redo coalescing.
