# fret-a11y

`fret-a11y` projects a retained Fret UI into AccessKit updates and routes incoming accessibility actions. It works with the application's window loop and platform adapter.

1. Keep one `Accessibility` instance per consumer and projected surface. Call `set_active(true)` when the consumer requests its initial tree and `set_active(false)` when it disconnects.
2. After layout, call `update` with a shared `&UiTree`, the surface root, `TextLayoutCache`, and a `GraftTarget`. Each active consumer pulls its own changes. Use `accesskit::TreeId::ROOT` for a window tree or assign the logical surface a stable tree ID to graft it beneath the window. Deliver the returned updates in order, or use `update_if_active` with the native adapter's lazy update factory.
3. Pass `ActionRequest`s to `action`. `ActionResult::Handled` indicates that Fret applied the action. Forward `ActionResult::Widget` requests to the control that owns the target node.

## Virtual collections and timed publication

After reconciling a collection, pass its visible range, total row count, and optional logical focus to `set_virtual_viewport`. The item callback supplies a stable key and the current semantic row node when mounted. Include retained headers, spacers, or other fixed branches in `fixed_nodes`. The bridge walks the retained paths to the supplied rows and preserves their transforms and clipping. It asks for at most 500 items, including up to 12 beyond each viewport edge and space for an offscreen focus pin. Keep retained focus on the container while its focused item is unrealized.

For `ActionResult::RevealVirtual`, resolve `virtual_reveal_key` against the current tree and forward the key and action to the collection owner. The owner resolves that key in its current order, scrolls and reconciles through its usual entry points, and settles focus for `Focus` requests. Commit the new window before publishing its accessibility update. Call `clear_virtual_viewport` when reverting to ordinary retained projection.

Use `update_with_dt` to advance one surface's accessibility scheduler. Supply elapsed `Duration` and the scroll motion state on each tick, including the final settle. Native scroll offsets are detected from the retained tree. Use `scroll_containers` for controllers that position rows through retained transforms. Discrete changes publish immediately and ongoing scroll geometry publishes at 10 Hz. `Meter` value changes default to `OnFocusOnly`. Controllers may opt other nodes into that policy or supply `Progress`, `Commit`, and `Cancel` intents through `A11yFrame::values`. Commit or restore the controller value in the retained tree before submitting its exact edge.

Queue public announcement summaries with `UiTree::announce`. Timed publication coalesces them into one transient live region without a layout box, with a 1000 ms polite or 400 ms assertive delay. Virtual row subtrees suppress per-row live events. These APIs work independently of a render submission. With `update_if_active_with_scroll`, pure scroll geometry stays in the bridge between 100 ms updates. Focus, topology, values, and announcements can still trigger immediate native delivery. Use `next_scroll_update_after` to schedule an accessibility tick for deferred geometry, and tick immediately on scroll settle.

Projection builds on `fret-core` and `fret-render` plus AccessKit's platform-neutral types. `fret-host` exposes the same bridge as `fret_host::a11y` and handles the native adapter in its `winit` session. The bridge also compiles for `wasm32-unknown-unknown`.

Licensed under either MIT or Apache-2.0, at your option.
