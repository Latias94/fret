# fret-widgets

`fret-widgets` supplies headless controls for Fret, including number fields, sliders, menus, tabs, and tree views. Controls provide behavior and semantics; application styles and composite components live in `.fret` templates.

- Build controls in Rust or compile `.fret` blueprints with `WIDGET_TAGS`. For authored controls, use `Widgets::sync_mount` to keep controllers in sync with mount changes and `Widgets::sync_store` to reflect bound values.
- Use `VirtualAxis` and `NodePool` to realize only visible items while retaining overlapping rows.
- Use `build_inspector` and `InspectTargets` to edit one or more `UiReflect` objects; `EditHistory` supports undo and redo. `VisualInspector` observes the retained tree separately from property editing.

`UiSurfaceRuntime` provides a hostless per-surface update and draw-list extraction path. See the [design system](https://github.com/Latias94/fret/blob/main/docs/design-system.md) for theming and composition.

Licensed under either MIT or Apache-2.0, at your option.
