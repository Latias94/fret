# Plan 08: Stylized 3D Arena HUD Showcase (`examples/phantom_hud`)

- **Priority**: P2 (Parallelizable immediately after Plan 03 — independent of Plans 05–07)
- **Status**: Ready
- **Owning ADRs**: [ADR-0004](../adr/0004-drawlist-and-lean-wgpu-pipeline.md), [ADR-0007](../adr/0007-unified-input-focus-keymaps-and-dnd.md), [ADR-0009](../adr/0009-extension-boundaries-testing-macros-and-ecosystem.md)
- **Paths**: `examples/phantom_hud/` (or `crates/fret-host/examples/phantom_hud/`)

---

## Goal
Build an original-IP, high-craft stylized RPG/action 3D arena HUD showcase demonstrating that Fret's single hostless retained runtime handles AAA stylized game UI alongside desktop apps and 3D editors — strictly within `<= 5` built-in `.wgsl` files, `< 0.5 ms` CPU frame time, and `0` steady-frame heap allocations.

## Exercised Foundation Primitives (Every Layer-1 Seam Under Load)
1. **2.5D Perspective & Skewed Typography**: Dynamic tilted command menus and status banners using `perspective`, `rotate-x`/`rotate-y`, `skew-x`, and `translate-z` with accurate homography pointer picking and surface-projected accessibility.
2. **Single-Tree 3D Scene Interleaving (`RenderSlot`)**: Sandwich a live 3D arena character/weapon render pass directly between background stylized HUD panels (`RenderSlot`) and foreground speech/cut-in overlays in one `wgpu::RenderPass` with Reverse-Z depth occlusion.
3. **Expressive Typography & Dialogue Typewriter**: Heavy stylized `text-shadow`, `text-stroke` outlines, post-shaping `visible_chars` typewriter dialogue (zero mid-word wrap jumps), and data-driven `TextEffect` (`Wave`/`Shake`/`Jitter`) driven deterministically by caller `dt` (respecting `reduced-motion`).
4. **Non-Rectangular Cut-Ins & Masking**: Analytical `<= 8` half-plane `clip-path` diagonal portraits and `BlendMode::DstIn` subtree alpha-masked speed-line/portrait cut-ins over frosted backdrop glass.
5. **Radial Cooldowns, `NineSlice` Tiling & `ColorMatrix`**: Skill cooldown sweeps (`SpriteRadialFill`), tiled/omitted-center stylized frames (`AxisStretchMode::Tile`), and `ColorMatrix::grayscale` / `saturate` for KO / low-HP / pause-menu desaturation.
6. **Cutout Picking, `RadialMenu`, `HoldButton` & 8-Way Gamepad Navigation**:
   - Irregular non-rectangular HUD icons picked via `AlphaHitMask` + `sprite_point_to_uv` (passing clicks on transparent corners cleanly to the 3D camera!).
   - Right-stick radial skill wheel (`RadialMenu`), press-and-hold ultimate confirmation (`HoldButton`), 8-way analog gamepad `SpatialNav`, reactive `ui.input.device` button prompt swapping (`kbm` <-> `gamepad`), and isolated `UiCue` audio/haptic events.

## Acceptance Criteria
- Headless deterministic smoke + performance test verifying `< 0.5 ms` CPU extract/update time, `0` steady-frame heap allocations, and `<= 5` built-in `.wgsl` files intact.
- Deterministic Metal offscreen PNG captures across combat, dialogue typewriter, radial wheel, cut-in mask, and gamepad-focus states, visually inspected directly.
- All 4 mandatory checks + `check_boundaries.py` green.
