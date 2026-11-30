# fret-a11y

`fret-a11y` projects a retained Fret UI into AccessKit updates and routes incoming accessibility actions. It works with the application's window loop and platform adapter.

1. Keep one `Accessibility` instance per consumer and projected surface. Call `set_active(true)` when the consumer requests its initial tree and `set_active(false)` when it disconnects.
2. After layout, call `update` with a shared `&UiTree`, the surface root, `TextLayoutCache`, and a `GraftTarget`. Each active consumer pulls its own changes. Use `accesskit::TreeId::ROOT` for a window tree or assign the logical surface a stable tree ID to graft it beneath the window. Deliver the returned updates in order, or use `update_if_active` with the native adapter's lazy update factory.
3. Pass `ActionRequest`s to `action`. `ActionResult::Handled` indicates that Fret applied the action. Forward `ActionResult::Widget` requests to the control that owns the target node.

Projection builds on `fret-core` and `fret-render` plus AccessKit's platform-neutral types. `fret-host` exposes the same bridge as `fret_host::a11y` and handles the native adapter in its `winit` session. The bridge also compiles for `wasm32-unknown-unknown`.

Licensed under either MIT or Apache-2.0, at your option.
