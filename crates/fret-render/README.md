# fret-render

`fret-render` defines Fret's backend-neutral draw list, surface, and rendering resource contracts. It has no GPU API, windowing, or platform dependencies.

- `DrawList` carries ordered drawing commands and the paint, transform, and clip data needed to render them. Coordinates are surface-local logical units, with positive X pointing right and positive Y down.
- `UiSurface` describes a screen overlay, an offscreen target, or a world-space panel. The caller supplies the actual attachments and owns their lifetime.
- `TextureId`, `MaterialId`, and `FontResolver` let a consumer resolve drawing resources without putting backend handles in the draw list.

`fret-core` extracts draw lists from retained trees. Use `fret-wgpu` to render them on `wgpu`, or consume the same contracts in a different backend. See the [rendering contracts](https://github.com/Latias94/fret/blob/main/docs/contracts.md) for command and resource conventions.

Licensed under either MIT or Apache-2.0, at your option.
