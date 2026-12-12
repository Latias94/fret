# Embedding Fret in a wgpu engine

An engine can use `fret-render`, `fret-core`,
`fret-data`, `fret-base`, and `fret-wgpu` directly. For workbenches, compose the hostless
`fret-dockspace`, `fret-canvas`, `fret-inspector`, and `fret-devtools` on the same UI.
`fret-host` supplies an optional stock `winit` shell with primary-window docking and AccessKit.
[Examples](../examples/README.md) | [Contracts](contracts.md)

## Lifetime and frame ownership

| Owner | Resource | Lifetime |
| --- | --- | --- |
| Engine | `wgpu::Device`, `Queue`, attachments, error callbacks, scheduling | Shared GPU context |
| Fret renderer | `WgpuUiRenderer`, glyph and image atlases, material registry | One per device |
| UI surface | `UiTree`, `DataStore`, mounted blueprint, `BaseRuntime`, `TextLayoutCache`, `DrawList` | Logical surface |
| Render target | `UiPassState` | Per window, offscreen target, or independently prepared view |

The logical surface can outlive the window or camera that presents it. Keep a reusable `DrawList`
per surface and retain the `UiPassState` for each concurrently prepared target.
[Tree and surface ownership](contracts.md#tree-and-surface-ownership)

For embedded docking, drive `fret_dockspace::dockspace::host::LogicalHost` with the engine's input,
clock, and target geometry. Use the kit to measure tabs with Fret text and paint pane content in
dockspace order. Lay out each pane at its full bounds and clip its drawing to the visible region.
Keep each pane's draw resources with its commands, or remap resource IDs when combining lists.
Commit the routing map after presentation and use it for subsequent pointer routing; keep the last
committed map if the frame is dropped.

Target pipeline selection uses `PassTargetKey::new(color_format)`. Add `.with_depth_format(depth_format)` for a
depth attachment and call `.with_sample_count(sample_count, &renderer)?` after setting the
attachment formats. The renderer validates 1×, 2×, 4×, or 8× sampling against the enabled color
and depth format capabilities. The depth comparison defaults to `LessEqual`. For Reverse-Z world
panels, chain `.with_depth_compare(wgpu::CompareFunction::GreaterEqual)` after setting the depth format.
[Renderer ADR](adr/0022-caller-owned-gpu-pass.md)

Mount controls with `BaseRuntime::mount` or compile with `fret_base::CONTROL_TAGS`, opt in to
`MountOptions::track_changes`, and attach the mount with `BaseRuntime::attach`. Use the built-in
`scroll_view` for scroll regions and register the `scroll_area` control for authored scroll bars.

## The four-stage frame loop

### 1. Route input

Own one `LockOwner` per native pointer lock (mirrored after `fret_host::session::LockOwner`). `EngineFpsLook` and `EngineCameraOrbit` handle
relative motion in the engine. `FretWidget` sends it to the captured Fret control. `None` permits
ordinary hit-testing. Grant a Fret pointer lock only after the platform confirms it, and send a
`PointerCancel` when the grant fails, focus is lost, or a competing capture takes over.

Track a caller-owned `EngineCapture` state from the start of an engine gesture through its release, covering cases
such as a gizmo drag, armed weapon, and camera orbit. On transition into capture, send one
`InputEvent::PointerCancel` to Fret and route the rest of that gesture to the engine. For a 3D
viewport right-click, use a four-logical-pixel motion threshold to choose between camera orbit
and a context menu.

When `tree.wants_keyboard(root)` becomes true, release held gameplay bindings. Route keys and IME
to Fret while it wants the keyboard, and always forward raw key releases to the engine's held-key
tracker. Dispatch shortcuts and editing commands before offering native printable text. A
`TextCommit` from the window system carries committed IME text. On adapters with separate key
and text events, avoid generating a second commit for active preedit. The native host uses
`InputResponse::accepts_text` for this decision. Query `UiTree::ime_query(root, &mut text)` after layout to
publish OS IME enablement, `ImePurpose`, and the logical candidate rectangle,
and pass the same surface root to `copy_selection`, `cut_selection`, and `paste_text`. These
helpers enforce active modal and focus scopes, read-only edits, secret redaction, and preedit
guards. IME purpose covers normal, password, number, decimal, email, URL, phone, and search input.
The native `winit` adapter maps the extra input hints to its normal purpose. For CJK/SEA dictionary
segmentation, enable the opt-in `complex-scripts` feature on `fret-core` (or `fret-host`).
[Host adapter](../crates/fret-host/src/shell/mod.rs)

Send `InputEvent::PointerLeave { id }` when a cursor leaves a window or a 3D ray leaves a
`WorldSpace3D` panel so `:hover` clears. For multiple controllers, pass a `SeatId` on `Navigate`,
`Confirm`, and `Cancel`. Seed each player's panel with `UiTree::set_focus_for_seat` and route
rumble through `UiCue::seat`. Standalone desktop, WebGPU, and mobile hosts can check
`UiTree::has_dirty_visuals()` and `UiTree::has_active_animations()` to sleep at 0% GPU when idle.

Resolve a `UiScalePolicy` from the attachment size, native DPI, UI zoom and physical safe insets. Pass the resulting mapping to `SurfaceFrameInput::with_mapping` and use `mapping.render_surface()` for GPU preparation. Offer physical HUD events to `dispatch_mapped_surface_pointer`. Presses in the letterbox bars reach the scene. Honor `InputResponse::consumed` through button-up, including when capture has just ended. A viewport can report
`viewport_hit = Some((node, local_xy))` in fitted content-rect-local logical pixels (divide by
`tree.viewport_content_rect(node).{width, height}` for normalized `[0..1]` UV) so the engine can
pick the scene displayed inside it. Test engine gizmos after the HUD, then compare intersections
for world-space UI and scene meshes.

```rust,ignore
use fret_core::{WorldPointerRouter, WorldPointerTarget, WorldUiFace, WorldUiPanel, WorldUiQuad};

// Keep one router per physical pointer. Give simultaneous rays distinct IDs.
let mut pointer = WorldPointerRouter::new(platform_pointer, ray_id);

// On each pointer event, use the same UiSurface and culling as render_with_projection.
let panels = [WorldUiPanel {
    id: panel_id,
    quad: WorldUiQuad::from_surface(presented_surface)?,
    cull: Some(WorldUiFace::Back), // render target uses with_cull_mode(Some(wgpu::Face::Back))
}];
pointer.route(phase, physical_xy, ray, nearest_mesh_t, &panels, |target, event| {
    match target {
        WorldPointerTarget::Hud => hud.dispatch_mapped_surface_pointer(
            hud_root, hud_mapping, event, Default::default(),
        ).consumed,
        WorldPointerTarget::Panel(id) => {
            let (tree, root) = &mut panel_trees[id];
            tree.dispatch_surface_pointer(*root, event, Default::default()).consumed
        }
        WorldPointerTarget::Scene => { scene.handle_pointer(event); false }
    }
});
```

Compute `nearest_mesh_t` with the same ray origin and direction used for panel picking. The router tries the HUD first, then finite panel hits in increasing `t` until a surface consumes the press. Scene geometry wins equal-depth ties. A panel owner receives `PointerId::Ray(ray_id)` and logical positions on its current infinite plane, including positions outside the panel. A parallel ray cancels that gesture once. Forward platform capture loss and window blur to `pointer.cancel(dispatch)`. Call `pointer.remove_surface(target, dispatch)` before destroying a presented surface so its controllers receive the terminal event. On the web, call `setPointerCapture` for scene presses as well as UI presses and route `lostpointercapture` to the same cancel path.

Set `tree.set_overlay_host_scope(panel_root, OverlayHostScope::WorldSpace3D)` on each diegetic
surface before opening its overlays. The panel is the placement and input boundary for its menus.
Call `WorldUiPanel::project_occlusion` with the host's ray and scene distance to update
`[data-occluded="true"]`. Create a hit filter with
`AlphaMaskHitFilter::new(node, &mask).with_uv(local_to_uv)` and pass it through `DispatchOptions` for
mapped HUD samples or panel rays. Use the same fitted rectangle and texture UVs as painting.
Transparent pixels let the router continue to the scene.

Read `pointer.pointer_verdict()` after routing. `HoverPassive` means UI received unpressed hover.
`CapturedInteractive` means UI owns pressed motion, and `PassThrough` lets the scene handle it.
A scene-owned camera orbit keeps its ownership across HUD bars until the gesture ends. When a
detached inventory drag crosses into the scene, use `DragSession::into_external_drop`. Raycast
and validate the scene destination at release, then call `finish(Commit)` or `finish(Cancel)`.
Apply the world drop only when `finish` returns `Commit`. Dropping the handoff cancels its lease.

The sandbox uses a right-handed infinite Reverse-Z projection with near depth `1`, a `Depth32Float` attachment cleared to `0`, and `GreaterEqual` for both the opaque cube and the world panel. It prepares the preview's isolated HUD layer after the scene has rendered. The browser probe reads from the presented canvas and that frame's depth texture. [Sandbox](../crates/fret-wgpu/examples/embedded_3d_sandbox.rs) | [DPR 1 and 2 acceptance](../examples/verify_embedded_3d_sandbox.py)
[Input ADR](adr/0018-unified-input-routing.md) | [Host-Settled Edits ADR](adr/0011-host-settled-edits.md)

### 2. Drain actions and cues

Drain `UiTree::drain_actions()` once in a defined order. If using `DataStore::drain_actions`, it
consumes this queue, applies data binding actions, and returns actions for the application.
Resolve `UiAction::Trigger` through the action interner. Route a typed `DragDrop` through its
payload kind and handle. Route `UiAction::SetPath` to the data or ECS attribute that owns the value.

External widget controllers can advertise actions on `SemanticsNode`. The native bridge
validates each request against the active interaction scope and node capabilities. Implement
`HostApp::handle_semantic_action` to claim a `SemanticActionRequest { target, action, numeric }`
for activation, numeric editing, expansion, or collapse. Return `true` after handling it.
Returning `false` lets the built-in controller try the request. Native string edits go to the
core text editor. [External widget tests](../kits/fret-test/tests/external_widget.rs)

For engine Undo, group edits by their originating `(SeatId, SurfaceId, TransactionId)`. Start a transaction on `EditPhase::Begin`, apply cumulative `Live` updates without growing the undo stack, and commit one original/final value pair on `Commit`. On `Cancel`, restore the original value and discard that transaction. Multi-field host edits inside one bounded `.fret` handler share one `TransactionId` so the host records a single Undo entry. Store Undo history on the document and replay by captured target entity ID independently of the current selection. For `PasswordInput`, claim the authorized one-shot submit receipt and revalidate its draft, occupant, privacy generation and transaction before reading. Public actions and observations redact the draft. [Editor](../crates/fret-host/examples/editor/mod.rs)

Supply an explicit `ChangeReason` on every `UiAction::SetPath`, including in recorded or serialized
actions. When an authored handler forwards an `EditProposal`, its settlement preserves the phase,
reason, and relative or absolute mode. The authored event retains its declared payload shape.

`SetPath.mode` is `EditMode::Absolute(value)` for a replacement or `EditMode::RelativeDelta(delta)`
for a cumulative numeric change. Snapshot each selected object's value on `Begin` and apply
every `Live` or `Commit` delta to that snapshot. Apply domain bounds per object and restore each
snapshot on `Cancel`. `DataStore` forwards host edits and applies the same relative session to a
single UI-local numeric path. A newer store write supersedes an open UI-local relative session.

Project a reflected channel as `Consensus<Number>`. Display `Mixed` for differing values, `SameNull` for uniform null and `Unavailable(reason)` when the channel cannot be read. Typed numbers emit a
single absolute commit after validation. Publish external changes through `DataStore` and flush
`BaseRuntime` to update the accepted value while preserving an active draft. Escape discards the
draft and displays the latest accepted value. An authored text node with `@part(feedback)` displays
a rejected write's message.

Opt in with `UiTree::set_cue_capacity` and drain `UiTree::drain_cues()` independently. Resolve
`CueId` in the engine's sound bank and map `HapticKind` to the active input device. Keep game
mutations in actions. This lets replay and automation suppress feedback while still exercising
the same UI actions.

### 3. Step gameplay or the editor model

Apply actions at the start of your deterministic game or editor step. Write changed store paths
from the resulting model. Keep scoped handles, explicit public keys and business-key chains stable so a reload can preserve compatible focus, scroll, and drafts. `state`, `computed`,
and authored tokens are local to their mount. Use `extern` to declare shared host path kinds and
read-only UI bindings. Keep events and `EditPhase` attached to the originating surface when
multiple windows share a model.

### 4. Sync and render

1. Run `UiSurfaceRuntime::step` with the logical `ViewportMetrics`, physical scale, elapsed time,
   and mounted blueprints. It flushes the mounts and Rust bindings, advances motion, lays out
   with `LayoutPass::with_text`, and extracts a draw list when the frame changes. When driving
   `UiTree::layout` directly, select the presented root with `LayoutPass::for_root(root, sizing)`.
   Use `LayoutPass::with_mapping(mapping)` for a mapped screen or `LayoutPass::for_surface(surface)`
   for an offscreen or world surface. Add `LayoutPass::with_measure` for custom non-text leaves.
   `RootSizing::Surface` resolves against the full logical viewport. Use `Pane` for a pane extent,
   `IntrinsicCrossFill` for virtual rows, and `Intrinsic { max }` to measure a popup before presentation.
   Use `EnvironmentScope::Shared(root)` in `MountOptions` when attaching an independent mount to
   an existing presenting root. `DataStore::set_surface_environment` publishes that surface's
   metrics and preferences before the mount flush. When several roots share a tree, schedule
   its motion tick once and lay out and extract the additional roots directly.
   [Tree and surface ownership](contracts.md#tree-and-surface-ownership)
2. Call `WgpuUiRenderer::prepare_with_resolver` with the target key, logical `UiSurface`, and
   the `TextLayoutCache` as the `FontResolver`. The list carries a `FontScope` containing the cache
   namespace and revision. To share a manual font database across lists, allocate a
   namespace once with `fret_render::next_font_namespace()` and stamp each list with
   `set_font_scope`. Advance the revision after changing the faces or synthesis for those IDs.
3. In the UI encoder call `prepare_layers(&mut pass_state, &mut encoder, attachment_size, source)`
   before opening the main pass. It records isolated groups and any authored screen-space backdrop captures.
   For **screen-space HUD glass over 4×MSAA + depth 3D targets**, finish and resolve the scene pass, then pass the 1× color texture to `BackdropSource::Copy`. Create it with `COPY_SRC` and use the same stored color encoding as the HUD attachment. The capture replays earlier HUD draws into a 1× depthless target, then the main pass composites the glass. A custom material in the replay needs a 1× depthless pipeline whose clipping and batching declarations match the main pipeline. Earlier HUD draws in the replay must have depth-independent coverage. Register a custom material drawn inside an isolated group for `renderer.isolated_layer_target()`. With blur and isolation disabled, `prepare_layers` encodes no work.
4. Create one `UiRenderPass::new(&mut pass, attachment_size)` per caller pass and record one or
   more surfaces through it. Call `renderer.render_screen(&pass_state, &mut ui_pass)` for an
   overlay or offscreen surface. Use `render_with_projection` with the camera view-projection
   for `WorldSpace3D`. Use `UiSurface::world_raster_scale` to quantize projected physical pixels
   per logical pixel. Re-extract text when the raster scale changes. Rotated, nonuniformly scaled
   and large zoomed outlines reuse distance fields across transforms. World-space outlines share
   fields at the same raster scale. Upright small text and color glyphs sample the bitmap atlas.
   Pass the actual physical
   attachment size and apply `with_scissor`
   if the caller has set a smaller scissor. Drop the wrapper before resuming engine draws. Submit
   the layer and UI commands before preparing the same pass state again.

Use `TextLayoutCache::with_bundled_fonts()` with the `bundled-fonts` feature for a deterministic
Noto Sans base. Register the regional faces your game or WASM host ships with
`register_font_bytes`. `set_fallback_families` orders those families for each `CjkLocale`.
Use `set_default_fallback_families` to order general fallbacks before the platform sans-serif families.
Set the paragraph `locale` to `zh-Hans`, `zh-Hant`, `ja`, or `ko` to select the matching Han forms.
The native `fret-host` defaults to system font discovery and uses the bundled cache when its
`bundled-fonts` feature is enabled. Set `HostConfig::visual_inspector = true` to enable F12.

Use `WgpuUiRenderer::required_limits()` and `required_features()` as the device request baseline.
Create the renderer with `WgpuUiRenderer::new(&device, &adapter)` using the device's originating
adapter. `capabilities()` reports optional HDR, isolation, and blur support. Build a key with
`PassTargetKey::new(format)` and the depth and raster options of the caller pass.
`with_sample_count` accepts 1×, 2×, 4×, or 8× sampling and validates the count against
the enabled color and depth attachment formats.

Record the scene and every texture producer before the consumer UI pass. Load an existing scene
color attachment for an overlay. For world-space UI, use the scene depth attachment and a compatible
target key so opaque scene geometry can occlude the panel.

### Reverse-Z and post-upscaler world panels

For Reverse-Z, use the engine's reversed projection for the scene and `render_with_projection`.
Clear the scene `Depth32Float` attachment to `0.0` and use `GreaterEqual` in the scene and Fret
pipelines. In a later pass, load the scene depth and leave UI depth writes disabled for translucent
panels. Enable writes explicitly if subsequent draws should test against the panel's depth.

```rust,ignore
let panel_target = PassTargetKey::new(scene_color_format)
    .with_depth_format(wgpu::TextureFormat::Depth32Float)
    .with_depth_compare(wgpu::CompareFunction::GreaterEqual);
```

For sharp world UI after a temporal upscaler, draw the scene, finish upscaling its color, and
provide output-resolution depth in the same Reverse-Z convention. The host can render a separate
depth prepass or reproject scene depth using the upscaler's visibility policy. Color and depth
attachments must agree in extent and sample count. Use the unjittered output camera projection to
record `WorldSpace3D` over the resulting color and depth. Supply that camera's ray and nearest
scene distance to the pointer router for interactive occlusion. Draw screen HUD chrome afterward.

### HDR calibration and frame costs

For standard SDR HUDs and editor chrome over an HDR scene, composite the UI after scene
tonemapping onto the final LDR swapchain (`Bgra8UnormSrgb` or `Rgba8UnormSrgb`). This preserves
UI contrast after ACES or AgX and scene bloom. For linear HDR output such as Windows scRGB or
macOS EDR, use `Rgba16Float` and inject the output calibration with
`pass_state.set_surface_calibration(mapping.with_hdr_calibration(white_scale, headroom))`.
`white_scale` is the number of linear attachment units at SDR paper white. `headroom` is the
display peak divided by paper white. For example, a scRGB host with 80 nits per linear unit,
160 nits paper white and a 640 nits peak supplies `(2.0, 4.0)`. The host configures the color space
and HDR presentation. Author UI white as linear `1.0`, and have custom material shaders call
`fret_target_color` to apply the pass white scale to their premultiplied output. Materials own the
range of their emissive outputs. With calibration enabled, external texture and backdrop sampling
compress highlights toward the display peak and converge to SDR on an SDR attachment. The same
calibration applies when switching targets. Blending into `Rgba32Float` requires
`FLOAT32_BLENDABLE`. Sampling float32 viewport textures requires `FLOAT32_FILTERABLE`.
Call `UiPassState::set_glyph_display_transfer(ColorTransfer::Srgb)` when linear-light UI blending
is presented through an sRGB display curve. The main pass and isolated layers use the same edge
weights. When the main pass blends in software sRGB, both use the gamma- and contrast-adjusted
mask directly. Use `Color::from_srgb8` for author colors and `Color::from_linear` for linear values.

Use `tree.has_dirty_visuals()` to skip draw-list extraction when the tree is unchanged. Prepare
the retained list for each rendered frame to pick up changes to referenced resource registrations.
On a cache hit, prepare reports zero instance and atlas upload bytes. A static world panel can
render with a new camera projection directly. Pass a new `WorldSpace3D` model matrix or
pixels-per-unit to prepare to update only uniforms. Gamma, HDR white scale, and target encoding
are read at render time and also preserve prepared geometry. With `prepare_with_staging`, finish
the staging belt, submit the upload encoder, and call `StagingUploadToken::submitted` with its
submission index. Recall the belt after submission. Then record the UI pass in another encoder and
submit it on the same queue. On WebGPU (`wasm32`), use `TextLayoutCache::register_font_bytes` to
register a bundled font. Instrument incremental work with `CoreFrameStats`, `UiSnapshot`, and
renderer `FrameStats` before adding a cache.

`UiPassState::last_stats` after the prepass reports the encoded layer and filter passes, copied
backdrop bytes, and peak offscreen attachment bytes owned by the state. Use these counters to
evaluate cropped isolated targets on tile-based GPUs. The optional `prepare_layers_cached` skips
one offscreen pass for a single eligible quad layer on a whole-prepare hit and reuses its existing
attachment. Record the main pass with `LayerPrepass::state()`, submit its encoder, and pass the
submission index to `LayerPrepass::submitted`. A dropped recording is retried. Compare against
`prepare_layers` for both warmed redraws and changes in layout or target.

`set_max_new_glyphs_per_frame` limits new public rasters per preparation. The renderer retries
deferred tiles on the next preparation even when the draw list is unchanged. Use `prewarm_glyphs`
during load for common HUD text, using the draw list's font scope and glyph raster settings. Render a
restricted mount through its own draw list and `create_sandbox_pass_state(quota)`. Reuse one state
per mount so the pixel, offscreen and glyph budgets cover the entire mount. The host budgets work
across mounts and controls texture and material registration.
[Performance rules](adr/0023-measured-cache-admission.md)

## Zero-copy texture producers and consumers

Use **`ExternalTexture`** (`Viewport` or `push_external_texture`) for 3D viewports, minimaps,
and offscreen previews. Sampling the resolved view lets the main UI pass stay open while Fret
applies clipping, rounded corners, opacity, and overlays. On tile-based deferred renderers,
account for the separate producer pass, any MSAA resolve, and any backdrop capture, copy, and
filter passes when estimating bandwidth.

Use an inline **`RenderSlot`** callback for draws that must run at a specific paint order in
the active UI pass. The callback binds its own pipeline and draw resources. On return, Fret
restores the viewport, scissor, blend constant, and stencil reference declared on `UiRenderPass`.
Subsequent Fret batches bind their own pipelines and draw state. When engine draws resume after
Fret, rebind the engine pipeline, bindings, buffers, and any draw state they require.

An inline slot runs only in the root pass. A slot in an isolated layer fails with
`RenderError::RenderSlotInIsolatedLayer`. The slot uses the root pass's available color and depth
attachments and supplies its own compatible pipeline. Backdrop prefix replay uses a single-sample,
depthless intermediate and skips slot draws. To blur 3D content under a frosted panel, resolve
the 3D pass to a `COPY_SRC` texture and pass it as `BackdropSource::Copy`. For inline composition,
split the host pass at the 3D draw, resolve the resulting color, then use that resolve as the
backdrop source for the foreground UI pass. Load the same scene contents into the foreground target.
GPU blur uses Karis luminance weighting on highlights above SDR white during reduction and
Gaussian filtering, preserving ordinary SDR blur weights.

For a standalone host, `RenderSlots::bind_compositor_plane` routes a slot to
`HostApp::compositor_layers`. The callback receives window-local physical coverage and the
native window handle after presentation. An application can use that placement for an OS
compositor plane with its own clip and stacking policy. An empty placement list clears the
planes for that window. The same retained slot ID works with either host binding.

Reserve one `TextureId` for each producer. Register a single-sample, filterable 2D view with
`TEXTURE_BINDING` usage on the renderer's device. A view of a float32 texture requires
`FLOAT32_FILTERABLE` for this sampling path. Render into a texture with `RENDER_ATTACHMENT`
usage and register its resolved view if the producer uses MSAA. Bind the ID to a `Viewport`
or add it to the draw list with `push_external_texture`.

```rust,ignore
use fret_render::{AlphaMode, ColorTransfer, TextureId};
use fret_wgpu::{ExternalTextureDesc, TextureSamplerDesc};

renderer.register_external_texture(
    TextureId(42),
    ExternalTextureDesc::new(
        resolve_target.create_view(&Default::default()),
        ColorTransfer::Linear,
        AlphaMode::Straight,
        TextureSamplerDesc::LINEAR,
    )
    .with_owner(pool_lease.clone()),
);
```

The `transfer` describes the samples returned by the view. A hardware-decoding sRGB view returns
linear samples. An UNORM view of encoded pixels needs `ColorTransfer::Srgb`. Set `alpha` to the
producer's convention. For static sprites, pass tightly packed straight-alpha sRGB RGBA8 to
`fret_wgpu::upload_srgb_sprite` at load, reload, or `HostApp::on_gpu_recovered`. The helper returns
a descriptor with hardware sRGB decoding and premultiplied alpha for bilinear and trilinear
filtering. `owner` can hold an `Arc` to a native pool lease so prepared and submitted work keeps
the backing allocation alive. A view already keeps its wgpu texture alive. Custom pool leases
implement `Send + Sync` on every target.

In the standalone host, `HostApp::purge_gpu_resources` releases application-owned GPU
allocations on device loss or suspension. Retain the CPU sources and recreate the GPU
resources in `HostApp::on_gpu_recovered`.
When a producer resizes, call `update_external_texture`. A view or sampler replacement with the
same alpha and transfer modes takes effect on every prepared draw with zero instance uploads.
For tiled draws, set the texture sampler's U or V address mode to `Repeat` and extend the UVs
along that axis. Set `mipmap_filter` to `Linear` to blend the mip levels supplied by the view.
Changing those modes or unregistering the texture affects only states using its `TextureId` on
their next prepare. Returning a frame to a native pool also requires
completion of the producer's engine work. [Texture contract](contracts.md#contract-1-drawlist--hostless-wgpu-rendering-fret-render--fret-wgpu)

With `vello`, sample each layer using the `UvRect` returned by `VelloPrepass::uv_rect`. A layer can
share its padded backing texture across resizes. Stage changed or evicted views with
`VelloPrepass::stage_registry` and `WgpuUiRenderer::texture_transaction`. Prepare and record the UI
through that transaction after the Vello producer commands. Acknowledge both with the successful
submission index. On failure, drop the unsubmitted encoder and both guards to retain the last
submitted views. The native host handles publication through `VectorFrame` and exposes
`HostCommand::RemoveVelloLayer` for eviction.

Render in the opposite direction by preparing a tree for `UiSurface::Offscreen`. Let an engine
material sample its target, then raycast the mesh and map hit UVs to `[u * width, v * height]`
with the same origin, mirror, wrap, and UV subrect as the material. Send the coordinates through
the regular pointer route. Stereo and split-screen can reuse prepared `WorldSpace3D` geometry
across identical pass target keys. Stereo records each eye separately with its own projection
and scene depth. Use separate state when the eyes have different preparation inputs or targets.
Single-pass GPU multiview is outside the stereo contract. For large sets of `WorldSpace3D`
panels, the host performs coarse frustum culling before `prepare` and uses the visible panels
and nearest scene intersection for new pointer hits. [Rendering scope](adr/0022-caller-owned-gpu-pass.md)

## Fluent messages and right-to-left layout

Keep locale negotiation, resource loading, fallback bundles, and the catalog lifecycle in the
engine. Install a `Localizer` via `DataStore::set_localizer`. Read locale direction from metadata
for the selected BCP 47 tag. On locale switches or catalog replacement, advance the revision and
flush the mount so localizations and logical edges update together.

```rust,ignore
use fluent_bundle::{FluentArgs, FluentResource, concurrent::FluentBundle};
use fret_core::layout::Direction;
use fret_data::{UiValue, i18n::{L10nRequest, Localizer}};

struct FluentLocalizer {
    bundle: FluentBundle<FluentResource>,
    locale: String,
    direction: Direction,
    revision: u64,
}

impl Localizer for FluentLocalizer {
    fn revision(&self) -> u64 { self.revision }
    fn locale(&self) -> &str { &self.locale }
    fn direction(&self) -> Direction { self.direction }

    fn format(&self, req: &L10nRequest<'_>, out: &mut String) -> bool {
        let Some(message) = self.bundle.get_message(req.key) else { return false };
        let pattern = match req.attr {
            Some(attr) => message.get_attribute(attr).map(|attr| attr.value()),
            None => message.value(),
        };
        let Some(pattern) = pattern else { return false };
        let mut args = FluentArgs::new();
        for (name, value) in req.args() {
            match value {
                UiValue::Str(text) => args.set(name, text.as_ref()),
                UiValue::I64(number) => args.set(name, *number),
                UiValue::F64(number) => args.set(name, *number),
                _ => {}
            }
        }
        let mut errors = Vec::new();
        let message = self.bundle.format_pattern(pattern, Some(&args), &mut errors);
        if !errors.is_empty() { return false; }
        out.push_str(&message);
        true
    }
}
```

Keep host-supplied catalogs bounded when exposing localized bindings to untrusted blueprints.
The evaluator bounds appended string output. A `Localizer` should also limit the cost of
constructing its format result.

## Extension kits and `.fret` registries

| Extension | Fret integration |
| --- | --- |
| `fret-table` | Keep sorted and filtered rows in the kit. Mount visible stable row keys and map changes back through `UiAction`. |
| `fret-grid` | Plan lanes and visible bands with `VirtualAxis`, then reconcile reusable element nodes with `NodePool`. Use pinned indices for editing and sticky headings. |
| `fret-graph` | Publish the host's node and port snapshot to `GraphController`. Draw wires and retained card widgets with `record_graph_sandwich`. |
| `RadialMenu` | Compose focus, sectors, and a modal or dismissible overlay. Map a hit angle to an action, including gamepad navigation. |

Attach Rust-owned children to a trusted `host_slot` or a container registered through
`CustomTagSpec`. Give each `host_slot` a nonempty string literal such as `key: "scene-tools"` and
look it up with `MountedBlueprint::host_slot`. Use the numeric `id` on `render_slot` to identify
an in-pass rendering hook. To receive controller deltas, compile with `UiBlueprint::compile(&tags)` and set
`MountOptions::track_changes` when mounting the compiled module. Use `MountedBlueprint::check_ownership`
to find attachments to ordinary blueprint nodes. After each reconciliation, use `take_delta`, `tag`,
and `active_prop` to initialize and update controllers. Cancel transient edits, drags, scroll, and
capture for `sessions_reset` before rebinding those nodes, including any affected Rust-owned controls.
Release resources for `removed` nodes, which include host slots retagged as ordinary nodes. Keep
durable state in `DataStore` or a row or graph model keyed by stable identity. Keep controller sessions
keyed by live `NodeId`.

When driving `UiSurfaceRuntime` yourself, use `flush_with_mount_deltas` to pass each delta to
table and grid `apply_delta` calls alongside `BaseRuntime` from the same drain.

The official packages include `@fret_ui/app` for applications, `@fret_ui/studio`
for dense editor surfaces, and `@fret_ui/icons` for vector icons. Use
`BuiltinAssetProvider` to serve embedded files or `FsAssetProvider::mount_package`
to serve them from disk. Declare package dependencies in `fret.toml` and import
each package's public exports from an `@fret(1)` module. Use `<pkg>.<action>`
for actions and `@<pkg>/<name>` for material registrations.

Apply App and Studio palettes in their own lexical `@theme` scopes. Read color
and density from the corresponding typed token schema. The host can pass its
light or dark preference as typed input and let the scope layer on a contrast
theme when `$env.prefers_high_contrast` is true. [Registry guide](../registries/README.md) · [Dual-skin example](../registries/stories/src/coexistence.fret)

Implement `AssetProvider::supports_scheme` to opt in to a URI scheme. For a mounted sprite or
viewport, `MountedBlueprint::asset_uri` returns the winning declared texture reference. The host
can poll the provider, load the bytes, and register the resulting texture before publishing
`TextureResolution::Ready(id)` through `DataStore::set_texture_resolution`. Publish `Loading` or
`Error` to display the authored fallback. The regular mounted frame flush applies the result.

Enable the `fret-data` `atlas` feature for `ResourceMap` and the LiveOps provider. Use
`compressed_texture` for a BC7 or ASTC `asset://` sprite and `nine_patch_texture` for
`ninepatch://` caps. Load and register the descriptor's page once, choose a compression format
the device enables, and bind the region with `AtlasTextureDescriptor::bind_region`. The
descriptor validates the current occupant, URI, and resolution to guard against a stale async
completion. Use the same authored sprite size and region through `Loading` and `Ready`. For
`rt://` and `scene://`, publish the registered ID with `DataStore::set_render_target_resolution`.

Create a `LiveOpsManifest` from normalized URI and SHA-256 pairs for the `.fret` sources, Fluent
catalogs, and atlas payloads in a release. Diff it from `LiveOpsAssetProvider::manifest()` and give
the resulting plan and any `AssetProvider` for fetched bytes to `apply_patch`. Revisions for
unchanged assets stay stable. Hash mismatches, pending reads and stale plans leave the active
bundle intact. After a successful patch, drive blueprint reload, localization and sprite updates
through their usual host paths.

| Family | Slots |
| --- | --- |
| `surface` | `base`, `raised`, `elevated`, `overlay`, `input` |
| `text` | `primary`, `secondary`, `muted`, `disabled`, `on_accent` |
| `accent` | `primary`, `hover`, `active`, `subtle` |
| `border` | `subtle`, `default`, `strong`, `focus` |
| `status` | `info`, `success`, `warning`, `danger` |
| `space` | `xs`, `sm`, `md`, `lg`, `xl` |
| `radius` | `sm`, `md`, `lg`, `pill` |
| `font` | `ui`, `mono`, `size_sm`, `size_md`, `size_lg` |

Treat downloaded assets as sandboxed mounts. Expose only the model paths, material namespaces,
assets, and capabilities needed by the mount. Stream edits into a shadow `BlueprintDraft` and
publish only a successful validation and patch transaction. [Sandbox ADR](adr/0010-restricted-mounts.md)

## Custom GPU passes

Register `MaterialDesc { target, pipeline, shader_clipped, batchable, extra_layouts }` with the
renderer. Use `renderer.material_layout()` at group 0 for globals, instances, and clips. Prefix
your WGSL with `fret_render::QUAD_SHADER_PRELUDE` or the same constant re-exported by
`fret_wgpu::renderer`. It defines `FretVertex`, `fret_quad_vertex`, and the `fret_material_*`
payload helpers. Supply up to 64 bytes per custom draw with `DrawList::push_material`.
Use groups 1–3 for caller textures, storage buffers, or animation data. Update them with
`set_material_bind_group(id, target, group, binding)` to reuse prepared instances. Pipeline replacement or removal affects only states
using its registration. For many four-vertex quads, use a batchable pipeline and preserve the
shader clip. For particles, set the custom draw's `vertex_count` to six vertices per particle and
pull attributes with `vertex_index` in one additive draw. The renderer preserves paint order for
this draw. Use premultiplied blend inputs where the pipeline requires them.
[Extension ADR](adr/0002-capability-placement.md)

Spine2D and Live2D can render into external textures before the UI pass. This supports their
native multi-slot compositing and masks. A caller with one compatible interleaved material can
also vertex-pull its skinned meshes through a custom draw. Keep animation playback, vertex
updates, and any effects owned by the engine renderer.

Enable `fret-wgpu/vello` for vector layers. Give each layer its own texture ID and revision. Use
one `VelloLayerRenderer` and record dirty vector layers into the encoder that will draw the UI.
This example reserves matching UI texture IDs for the Vello layer IDs. The engine supplies the
scene, image bindings, logical draw bounds, and the screen pass from the frame setup above.

```rust,ignore
use fret_render::{Color, DrawList, TextureId};
use fret_wgpu::{TextureTransaction, UiRenderPass, VelloLayerOptions};

// `layers` is a VelloLayerRenderer on the UI renderer's device and queue.
let mut prepass = layers.begin_prepass();
prepass.render(
    &mut encoder, layer_id, revision, &scene, &bindings, VelloLayerOptions::default(),
)?;
let mut draw_list = DrawList::new();
draw_list.push_external_texture(
    bounds,
    TextureId(layer_id.0),
    // A resize within the same backing bucket can change the UVs.
    prepass.uv_rect(layer_id).expect("rendered layer"),
    Color::WHITE,
    Default::default(),
);
let mut textures: TextureTransaction<'_> = renderer.texture_transaction();
let staged = prepass.stage_registry(|id, candidate| textures.stage(TextureId(id.0), candidate))?;
textures.prepare(&mut pass_state, &queue, &draw_list, target, surface)?;
{
    let mut pass = encoder.begin_render_pass(&ui_pass_descriptor);
    let mut ui_pass = UiRenderPass::new(&mut pass, attachment_size);
    textures.render_screen(&pass_state, &mut ui_pass)?;
}
let submission = queue.submit([encoder.finish()]);
staged.submitted(&submission);
textures.submitted(&submission);
```

The pre-pass caches by scene size, revision, and options. Bump the revision after changing sampled
inputs. Clean layers keep their registered descriptors. Conversion scratch is reused by backing
extent and released by `reset_and_shrink`. Group opacity is applied within the layer before the
standard external texture composite. Dropping the unsubmitted encoder, pre-pass, and texture
transaction together restores the last submitted registrations. The feature is optional for
consumers using quads, images, glyphs, and custom materials.
