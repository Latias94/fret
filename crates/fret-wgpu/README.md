# fret-wgpu

`fret-wgpu` renders Fret draw lists inside an application's existing `wgpu` pipeline. It does not create windows, own an event loop, or acquire swapchain textures.

1. Create a `WgpuUiRenderer` with your device and its originating adapter. Use `required_features` and `required_limits` when requesting the device, and query `capabilities` for optional rendering support.
2. Prepare the list for the target format, depth, and sample count. If the list uses isolated groups or backdrop effects, encode `prepare_layers` before opening the caller's render pass.
3. Wrap the caller's pass in `UiRenderPass`. Use `render_screen` for overlays and offscreen UI, or `render_with_projection` for world-space UI. The application still owns the encoder, submission, and presentation.

For backdrop blur, use a full physical attachment and prepare the surface at that extent. To
blur a pane inside a larger attachment, copy or render the pane's scene into a separate target
of the pane's size. Record the backdrop and UI with that target's zero-origin viewport, then
composite the result into the larger attachment at the pane's offset. With a full viewport and
a narrower scissor, pass the same physical scissor to `prepare_layers_with_viewport` and
`UiRenderPass::with_scissor`.

To capture live root slots, pass a replay-safe callback to `prepare_layers_with_slots`
and `render_screen_with_slots`. Only slots preceding a reader of the root scene are
replayed. Use `RenderSlotCall::target` to select the pipeline and `backdrop_prefix`
to suppress presentation side effects. Prefix passes are depthless and single-sampled;
slots retain the same effective rectangular scissor as in the main pass.

For caller-owned staging, open a `StagingRing` frame, call `prepare_with_ring`, finish
the ring on the upload encoder, and submit it before acknowledging the upload token.
`recall` polls without waiting. Use `stage_view_with_ring` for additional projections
or viewports and `prepare_layers_with_ring` for encoder-ordered backdrop uniforms.
If preparation fails or is abandoned, discard the encoder before reusing the ring.
For non-blocking readback, enqueue a copy with `AsyncReadbackQueue`, submit the encoder,
and poll and take completed tickets from the host event loop.

Glyph pages use coldest-first eviction with a four-page maximum per preparation.
Under pressure, a miss is deferred instead of evicting any tile already used by the
frame or leased by an in-flight pass. Hosts can tighten the eviction cap through
`GpuAdmissionLimits` and explicitly release unused glyph pages under memory pressure.

External texture registration and replacement return a `Result`. Supply a live single-sample,
filterable 2D view with `TEXTURE_BINDING` usage from the renderer's wgpu device and instance.
`wgpu` 30.0.2 exposes backing texture metadata through `TextureView::texture()`. The caller
must establish instance provenance, since native resource IDs are local to each instance.
`ExternalTextureDesc::from_texture` and `from_texture_view` create views inside registration's
error scopes. Use `from_texture_view` to specify a custom view that yields encoded sRGB samples.
For hardware-decoding sRGB views, use `ColorTransfer::Linear`. Browser WebGPU callers await
`register_external_texture_async` or `update_external_texture_async`. For a texture transaction,
stage each change, submit only after successful staging and recording, and acknowledge the
submission with `submitted`. Discard the encoder on a staging error. The registry restores the
last published bindings and their leases.

Enable `vello` for the optional vector prepass. See the [engine integration guide](https://github.com/fret-ui/fret/blob/main/docs/engine-integration.md) for texture registration, pass setup, and depth conventions.

Licensed under either MIT or Apache-2.0, at your option.
