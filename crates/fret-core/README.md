# fret-core

`fret-core` is Fret's hostless retained UI runtime. `UiTree` owns node state, incremental layout, input routing, and semantics. The application owns the event loop, GPU, and model.

1. Build a `UiTree` in Rust or mount a `.fret` document with `fret-data`.
2. Lay out the tree with `UiTree::layout` and a `LayoutPass`. Supply a `TextLayoutCache` for text and a custom measurer if you have other intrinsically sized content.
3. Translate platform input into `InputEvent`s, dispatch them through `UiTree::dispatch`, and drain `UiAction`s to update the application model.
4. Extract a backend-neutral `DrawList` with `paint::extract_draw_list`. Use `fret-a11y` separately if you need native accessibility projection.

Optional `complex-scripts` and `system-fonts` features enable additional text shaping and system font discovery, respectively. See the [engine integration guide](https://github.com/Latias94/fret/blob/main/docs/engine-integration.md) for the full hostless frame flow.

Licensed under either MIT or Apache-2.0, at your option.
