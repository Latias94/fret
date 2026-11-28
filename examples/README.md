# Fret Examples & Validation Sandboxes

## Live HUD

```bash
cargo run --release -p fret-host --example live_hud
```

Use the D-pad and the south face button (A on an Xbox controller) on macOS or Windows. Arrow keys and Enter also work. Move focus among Shield, Pulse, Scan, and Repair, then activate a skill to start the radial cooldown. Escape closes the window.

While the window is open, save a title or style edit in the blueprint or one of its imports, or change `HOT_GLOW` in the WGSL file. The HUD retains focus and cooldown state across successful edits and surface recreation. Rejected edits print a diagnostic and leave the live HUD visible. Pending edits apply together once their errors are fixed. [HUD blueprint](./hud.fret) · [Cooldown shader](./hud_glow.wgsl)

The demo also watches its atlas JSON and PNG, plus optional `hud.ttf` and `hud.otf` font overrides beside the atlas. It uses an embedded Noto Sans fallback. The `ResourceMap` loader reads `tex-packer` JSON array and hash exports with rotation and trimming disabled. An optional `nineSlice` object on a frame takes `left`, `top`, `right`, and `bottom` in source pixels. [Demo assets](../crates/fret-host/examples/assets) · [tex-packer exporters](https://github.com/Latias94/tex-packer/blob/main/crates/tex-packer-core/src/export.rs)

### Headless acceptance

```bash
cargo run --release -p fret-host --example live_hud -- --headless
cargo run -p fret-host --example live_hud -- --headless-input
```

`--headless` uses an offscreen GPU target and a temporary copy of the demo assets. It sends directional and confirm events through Fret's Gamepad route, checks focus and action provenance, and compares GPU pixels before and after accepted and rejected edits. It times four blueprint and four shader saves, reports both save-to-commit and save-to-first-submit latency, and fails if any sample takes 16 ms or longer to submit. This timing gate runs only in the explicit demo command. Pipeline compilation on the first run can exceed the budget. Display presentation timing depends on the window's refresh and compositor.

`--headless-input` runs the same four-action navigation sequence without opening a window or requesting a GPU adapter. Both modes use the checked-in HUD button IDs and actions.

## Other examples

- The embedded 3D sandbox renders a screen HUD, a viewport texture, and a world-space UI panel. [Sandbox source](../crates/fret-wgpu/examples/embedded_3d_sandbox.rs)
- The editor blueprint combines an interactive `viewport` and reflection inspector. [Editor blueprint](./editor.fret)

The multi-viewport editor demo is planned alongside the dock host. [Development plan](../docs/development-plan.md)
