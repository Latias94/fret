# Fret Examples & Validation Sandboxes

Checked-in declarative `.fret` KDL blueprints:
- [`hud.fret`](./hud.fret): in-game HUD with 9-slice atlas, custom WGSL material, `PathId` bindings, and gamepad focus navigation.
- [`editor.fret`](./editor.fret): zero-copy 3D engine editor workspace combining an interactive `viewport` and reflection inspector.

Planned executable demos (see [`../docs/development-plan.md`](../docs/development-plan.md)):
- **Phase 1 (`P1-U5`)**: Embedded 3D rotating-cube `wgpu` sandbox (Screen HUD + zero-copy 3D viewport + 3D `WorldSpace3D` raycast panel).
- **Phase 2 (`P2-U4`)**: Live 0ms `.fret` + `.wgsl` hot-reload & gamepad menu navigation demo.
- **Phase 3 (`P3-U4`)**: Multi-viewport `dockspace` engine editor slice (10k Hierarchy + 3D Viewport + Reflection Inspector + 100k Virtual Console).
