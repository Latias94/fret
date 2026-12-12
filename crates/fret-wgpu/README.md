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
the ring on the upload encoder, and verify submission with `submit_checked` before calling
`confirm_submitted` on upload and layer-prepass tokens. A `SubmissionIndex` alone does not
prove acceptance. On rejection, abort the tokens so the next preparation retries their uploads.
If preparation is abandoned, discard the encoder before calling `abort_unsubmitted` on the ring.
Use `stage_view_with_ring` when switching projections or viewports. Its extra view replaces the
previous one; recorded work retains its uniform range until completion. Use
`prepare_layers_with_ring` for encoder-ordered backdrop uniforms.

The warm staging and 10k-quad prepare tests run real copies and remaps on the wgpu
NOOP backend. They compare the same buffers and copy range against raw wgpu and
measure no extra allocations in `fret-wgpu`. An empty encoder measured 5,712 B
across 9 allocations, versus 7,968 B across 24 with one copy and remap in the
Windows wgpu 30.0.2 test build. The latter includes wgpu's boxed map callback;
these backend totals are measurements, not API guarantees.

For non-blocking readback, enqueue a copy with `AsyncReadbackQueue` and confirm or reject its
ticket after checking submission. `ready_count` and `try_take` do not drive GPU callbacks.
`StagingRing::recall` and `AsyncReadbackQueue::poll_ready` drive `Device::poll(Poll)` callbacks
on the calling thread. With host-managed polling, use `reclaim_completed` on the ring and
notify both objects with `mark_device_lost` when loss is observed. Device identity checks are
best-effort within one `wgpu::Instance`; callers must ensure that resources share provenance.

Glyph pages use coldest-first eviction with a four-page maximum per preparation.
Transient pressure defers misses instead of evicting tiles used by the current frame or
leased by an in-flight pass. A working set that cannot fit even after those older leases
expire returns `RenderError::GlyphAtlasFull`. Hosts can tighten the eviction cap through
`GpuAdmissionLimits` and explicitly release unused glyph pages under memory pressure.
Private text uses a separate quota; public glyph eviction and deferral counters exclude it.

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
