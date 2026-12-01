# fret-host

`fret-host` is Fret's optional desktop host for applications that want a native `winit` event loop. It handles windows, input and rendering integration, native accessibility, clipboard access, and file-watched `.fret` reloading.

1. Create a `HostedSurface` and `HostSession` with your `HostConfig`.
2. Implement `HostApp` to consume UI actions and update application state. Run the session with `HostSession::run`.
3. Let the session create its GPU context, or supply one with `HostSession::with_gpu` and implement the shared-GPU recovery hooks. The `dock` module provides multi-window docking and serializable workspace layouts.

If you already own the event loop and render passes, use `fret-core`, `fret-widgets`, and `fret-wgpu` directly. See the [engine integration guide](https://github.com/Latias94/fret/blob/main/docs/engine-integration.md) for that route.

Licensed under either MIT or Apache-2.0, at your option.
