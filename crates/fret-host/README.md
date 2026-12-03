# fret-host

`fret-host` is Fret's optional desktop host for applications that want a native `winit` event loop. It handles windows, input and rendering integration, native accessibility, clipboard access, and file-watched `.fret` reloading.

1. Create a `HostedSurface` and `HostSession` with your `HostConfig`.
2. Implement `HostApp` to consume UI actions and update application state. Run the session with `HostSession::run`.
3. Let the session create its GPU context, or supply one with `HostSession::with_gpu` and implement the shared-GPU recovery hooks. The `dock` module provides multi-window docking and serializable workspace layouts.

If you already own the event loop and render passes, use `fret-core`, `fret-widgets`, and `fret-wgpu` directly. See the [engine integration guide](https://github.com/Latias94/fret/blob/main/docs/engine-integration.md) for that route.

## Text layout

`HostSession` owns one `TextLayoutCache` and font namespace for all its surfaces. Use
`text_cache_mut()` to register fonts before `run`. If you lay out surfaces during startup, move
the configured cache into the session to keep the same font IDs and cached layouts.

```rust,ignore
use fret_core::text::TextLayoutCache;
use fret_host::session::HostSession;

let mut text = TextLayoutCache::new();
text.register_font_blob(font);
primary.layout(surface, &mut text);
let mut session = HostSession::new(config, primary);
*session.text_cache_mut() = text;
session.run(app)?;
```

`HostApp::before_frame` and `HostApp::on_actions` borrow the session cache. Use the
`SurfaceFrameInput` passed to `before_frame` for layout that respects the window's scale and root
font size. For headless operation, keep one caller-owned cache and pass it to
`HostedSurface::step_with_app` and to the renderer when resolving font IDs from the draw list.

Licensed under either MIT or Apache-2.0, at your option.
