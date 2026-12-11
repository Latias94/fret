# fret-cpu

`fret-cpu` draws Fret's `DrawList` into a caller-owned RGBA8 or BGRA8 image. It runs on native targets and WebAssembly and uses linear premultiplied color in scratch storage. The destination uses straight-alpha sRGB bytes suitable for PNG encoding or Canvas2D.

```rust
use fret_cpu::{CpuPixelFormat, CpuTarget, CpuUiRenderer};
use fret_render::{DamageRegion, DrawList, font_resolver};

let mut renderer = CpuUiRenderer::new();
let list = DrawList::new();
let mut pixels = vec![0; 800 * 600 * 4];
let fonts = font_resolver(|_| None);
let stats = renderer.render(
    &list,
    CpuTarget {
        pixels: &mut pixels,
        width: 800,
        height: 600,
        stride: 800 * 4,
        format: CpuPixelFormat::Rgba8Srgb,
        scale_factor: 1.0,
    },
    DamageRegion::FULL,
    &fonts,
)?;
assert_eq!(stats.pixels_touched, 800 * 600);
# Ok::<(), fret_cpu::CpuRenderError>(())
```

Use `fret_core::paint::extract_draw_list_with_damage` and pass the same `TextLayoutCache` as the font resolver when rendering a retained surface. Reuse the renderer and pixel allocation. Each call clears and replays only the supplied logical damage, rounded outward to physical pixels. Use `DamageHistory` with the presenter buffer's age and record the frame's own damage after successful presentation. A new buffer or changed clear color, scale, or resource registry needs invalidation by the caller.

The renderer handles decorated quads, transformed clips, outline and color glyphs and vector icons, registered textures, isolated blend groups and color matrices. Backdrop effects replay earlier paint into disposable scratch pixels and use a separable box filter. `BackdropPolicy::TintedFallback` substitutes a caller-selected color. The default execution path is single-threaded and reuses scratch allocations. `set_threads` enables scoped horizontal bands for large native updates.

`CpuFrameStats` reports skipped render slots, non-2D transforms, GPU materials and missing resources. Register CPU pixel data for textures that should be sampled in software. Applications can implement software materials with `CpuMaterialHook`.
