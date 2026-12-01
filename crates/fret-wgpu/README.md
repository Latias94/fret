# fret-wgpu

`fret-wgpu` renders Fret draw lists inside an application's existing `wgpu` pipeline. It does not create windows, own an event loop, or acquire swapchain textures.

1. Create a `WgpuUiRenderer` with your device and its originating adapter. Use `required_features` and `required_limits` when requesting the device, and query `capabilities` for optional rendering support.
2. Prepare the list for the target format, depth, and sample count. If the list uses isolated groups or backdrop effects, encode `prepare_layers` before opening the caller's render pass.
3. Wrap the caller's pass in `UiRenderPass`. Use `render_screen` for overlays and offscreen UI, or `render_with_projection` for world-space UI. The application still owns the encoder, submission, and presentation.

Enable `vello` for the optional vector prepass. See the [engine integration guide](https://github.com/Latias94/fret/blob/main/docs/engine-integration.md) for texture registration, pass setup, and depth conventions.

Licensed under either MIT or Apache-2.0, at your option.
