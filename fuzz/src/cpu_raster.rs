//! Generative software rasterizer fuzzer exercising [`DrawList`] validation,
//! extreme transforms/clips/layers/blurs, and post-error [`CpuUiRenderer`] recovery.

use fret_cpu::{
    BackdropPolicy, CpuPixelFormat, CpuRenderError, CpuTarget, CpuTexture, CpuUiRenderer,
};
use fret_render::{
    BlendMode, BorderWidths, ClipPolygon, ClipShape, Color, ColorMatrix, Corners, DamageRegion,
    DrawCmd, DrawList, GlyphRunSource, MaterialId, Rect, TextureId, UvRect, font_resolver,
};

use crate::MAX_INPUT_BYTES;

/// Summary of one [`cpu_raster`] fuzz execution.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct CpuRasterReport {
    /// Commands emitted into the adversarial draw list.
    pub commands: usize,
    /// Whether the adversarial render returned `Ok`.
    pub accepted: bool,
    /// Whether the adversarial render returned `Err(CpuRenderError::InvalidDrawList)`.
    pub invalid_draw_list: bool,
    /// Whether the adversarial render returned `Err(CpuRenderError::InvalidTarget)`.
    pub invalid_target: bool,
    /// Pixels touched by the follow-up recovery render on the same renderer instance.
    pub recovery_pixels: usize,
}

fn extreme_f32(tag: u8, payload: u8) -> f32 {
    match tag % 10 {
        0 => 0.0,
        1 => f32::from(payload) * 0.5,
        2 => -f32::from(payload) * 0.25,
        3 => 1.0,
        4 => 64.0,
        5 => 1e5,
        6 => -1e5,
        7 => f32::NAN,
        8 => f32::INFINITY,
        _ => f32::NEG_INFINITY,
    }
}

fn sample_color(a: u8, b: u8) -> Color {
    let r = f32::from(a & 0x0f) / 15.0;
    let g = f32::from((a >> 4) & 0x0f) / 15.0;
    let bl = f32::from(b & 0x0f) / 15.0;
    let alpha = match b >> 4 {
        0 => 0.0,
        15 => 1.0,
        14 => f32::NAN,
        n => f32::from(n) / 13.0,
    };
    Color::from_linear(r, g, bl, alpha)
}

fn sample_rect(a: u8, b: u8, c: u8, d: u8) -> Rect {
    Rect::new(
        extreme_f32(a, b),
        extreme_f32(b, c),
        extreme_f32(c, d),
        extreme_f32(d, a),
    )
}

fn sample_blend(tag: u8) -> BlendMode {
    match tag % 8 {
        0 => BlendMode::SrcOver,
        1 => BlendMode::Multiply,
        2 => BlendMode::Screen,
        3 => BlendMode::Additive,
        4 => BlendMode::Darken,
        5 => BlendMode::Lighten,
        6 => BlendMode::Subtract,
        _ => BlendMode::DstIn,
    }
}

/// Builds a bounded adversarial [`DrawList`] and [`CpuTarget`], renders via [`CpuUiRenderer`],
/// and asserts that reusing the exact same renderer on a valid reference frame always succeeds
/// cleanly even after malformed draw-list or invalid-target failures.
pub fn cpu_raster(input: &[u8]) -> Option<CpuRasterReport> {
    if input.len() > MAX_INPUT_BYTES || input.is_empty() {
        return None;
    }

    let mut renderer = CpuUiRenderer::new();
    let header = input[0];
    renderer.set_threads(1 + usize::from(header & 0x03));
    renderer.set_backdrop_policy(if header & 0x04 == 0 {
        BackdropPolicy::Blur
    } else {
        BackdropPolicy::TintedFallback {
            tint: Color::from_linear(0.1, 0.2, 0.3, 0.5),
        }
    });
    renderer.set_clear_color(sample_color(header, input.get(1).copied().unwrap_or(0)));

    // Register one tiny valid 2x2 RGBA8 texture; keep other TextureIds unregistered to test misses.
    let valid_tex = CpuTexture::from_rgba8(
        2,
        2,
        &[
            255, 0, 0, 255, 0, 255, 0, 255, 0, 0, 255, 255, 255, 255, 255, 128,
        ],
    )
    .expect("2x2 RGBA8 texture is valid");
    renderer.register_texture(TextureId(1), valid_tex);

    let mut list = DrawList::new();
    let mut cursor = 1usize;
    let cmd_budget = (usize::from(header >> 3) % 28).saturating_add(1);
    let mut commands = 0usize;

    while commands < cmd_budget && cursor + 4 <= input.len() {
        let op = input[cursor];
        let a = input[cursor + 1];
        let b = input[cursor + 2];
        let c = input[cursor + 3];
        cursor += 4;
        commands += 1;

        match op % 14 {
            0 => {
                list.push(DrawCmd::SdfQuad {
                    bounds: sample_rect(a, b, c, op),
                    fill: sample_color(a, b),
                    border_width: BorderWidths::all(extreme_f32(c, a)),
                    paint: None,
                    opacity: extreme_f32(b, c),
                });
            }
            1 => {
                list.push(DrawCmd::Sprite {
                    bounds: sample_rect(a, b, c, op),
                    texture: TextureId(u32::from(a % 3)),
                    uv: UvRect {
                        u0: extreme_f32(b, 1),
                        v0: extreme_f32(c, 1),
                        u1: extreme_f32(a, 1),
                        v1: extreme_f32(op, 1),
                    },
                    tint: sample_color(b, c),
                    paint: None,
                });
            }
            2 => {
                list.push(DrawCmd::ExternalTexture {
                    bounds: sample_rect(a, b, c, op),
                    texture: TextureId(u32::from(a % 3)),
                    uv: UvRect::FULL,
                    tint: sample_color(a, c),
                    paint: None,
                });
            }
            3 => {
                // Intentionally exercise empty & out-of-range glyph slice indices.
                let start = u32::from(a % 4);
                let count = u32::from(b % 4);
                let source = if c & 1 != 0 {
                    GlyphRunSource::PrivateText { start, count }
                } else {
                    GlyphRunSource::Text { start, count }
                };
                list.push(DrawCmd::GlyphRun {
                    source,
                    color: sample_color(a, c),
                    offset: [extreme_f32(b, a), extreme_f32(c, b)],
                    stroke_width: extreme_f32(a, c),
                    tint_color_glyphs: c & 2 != 0,
                });
            }
            4 => {
                let bounds = sample_rect(a, b, c, op);
                let corners = Corners::all(extreme_f32(a, b));
                list.push(DrawCmd::PushClip(ClipShape::new(bounds, corners)));
            }
            5 => {
                if let Some(poly) = ClipPolygon::new(&[
                    [0.0, 0.0],
                    [f32::from(a).max(4.0), 0.0],
                    [f32::from(b).max(4.0), f32::from(c).max(4.0)],
                ]) {
                    list.push_clip_polygon(poly);
                } else {
                    list.push(DrawCmd::PopClip);
                }
            }
            6 => {
                list.push(DrawCmd::PopClip);
            }
            7 => {
                list.push(DrawCmd::BackdropBlur {
                    bounds: sample_rect(a, b, c, op),
                    corners: Corners::all(extreme_f32(a, 4)),
                    radius: extreme_f32(b, c).min(24.0),
                    opacity: extreme_f32(c, b),
                    saturation: extreme_f32(a, op),
                });
            }
            8 => {
                let sx = extreme_f32(a, 1);
                let sy = extreme_f32(b, 1);
                let tx = extreme_f32(c, 2);
                let ty = extreme_f32(op, 2);
                list.push_transform([
                    [sx, 0.0, 0.0, 0.0],
                    [0.0, sy, 0.0, 0.0],
                    [0.0, 0.0, 1.0, 0.0],
                    [tx, ty, 0.0, 1.0],
                ]);
            }
            9 => {
                list.push(DrawCmd::PopTransform);
            }
            10 => {
                let color_matrix = (c & 1 != 0)
                    .then(|| list.push_color_matrix(ColorMatrix::saturate(extreme_f32(a, 1))));
                list.push(DrawCmd::PushLayer {
                    opacity: extreme_f32(a, b),
                    blend_mode: sample_blend(b),
                    bounds: sample_rect(a, b, c, op),
                    color_matrix,
                });
            }
            11 => {
                list.push(DrawCmd::PopLayer);
            }
            12 => {
                list.push(DrawCmd::RenderSlot {
                    id: u32::from(a),
                    bounds: sample_rect(a, b, c, op),
                });
            }
            _ => {
                list.push_material(
                    sample_rect(a, b, c, op),
                    MaterialId(u32::from(a % 4)),
                    &[a, b, c, op],
                    extreme_f32(b, c),
                    u32::from(c % 8),
                );
            }
        }
    }

    let target_tag = input.get(cursor).copied().unwrap_or(0);
    let (width, height, stride, scale_factor, buf_len) = match target_tag % 6 {
        0 => (32u32, 32u32, 32 * 4, 1.0f32, 32 * 32 * 4),
        1 => (24u32, 16u32, 24 * 4 + 16, 2.0f32, 16 * (24 * 4 + 16)),
        2 => (0u32, 0u32, 0, 1.0f32, 0),
        3 => (16u32, 16u32, 16 * 4, f32::NAN, 16 * 16 * 4),
        4 => (16u32, 16u32, 8, 1.0f32, 16 * 16 * 4),
        _ => (16u32, 16u32, 16 * 4, 1.0f32, 12),
    };
    let mut pixels = vec![0u8; buf_len];
    let format = if target_tag & 8 == 0 {
        CpuPixelFormat::Rgba8Srgb
    } else {
        CpuPixelFormat::Bgra8Srgb
    };
    let mut damage = if target_tag & 16 == 0 {
        DamageRegion::FULL
    } else {
        let mut region = DamageRegion::EMPTY;
        region.add(Rect::new(0.0, 0.0, 16.0, 16.0));
        region.add(Rect::new(12.0, 8.0, 20.0, 24.0));
        region
    };
    if target_tag & 32 != 0 {
        damage.add(Rect::new(f32::NAN, 0.0, 8.0, 8.0));
    }

    let fonts = font_resolver(|_| None);
    let outcome = renderer.render(
        &list,
        CpuTarget {
            pixels: &mut pixels,
            width,
            height,
            stride,
            format,
            scale_factor,
        },
        damage,
        &fonts,
    );

    if !list.is_balanced() && outcome.is_ok() {
        // Balanced scopes must never silently pass invalid target-ok non-empty renders.
        assert!(
            width == 0 || height == 0 || damage == DamageRegion::EMPTY,
            "unbalanced draw list succeeded on non-empty render",
        );
    }

    // Recovery invariant: reusing the exact same CpuUiRenderer on a clean frame MUST succeed
    // and paint the expected opaque red square with zero leaked stack/mask state.
    renderer.set_clear_color(Color::TRANSPARENT);
    let mut clean = DrawList::new();
    clean.push(DrawCmd::SdfQuad {
        bounds: Rect::new(2.0, 2.0, 12.0, 12.0),
        fill: Color::from_linear(1.0, 0.0, 0.0, 1.0),
        border_width: BorderWidths::default(),
        paint: None,
        opacity: 1.0,
    });
    let mut recovery_buf = vec![0u8; 16 * 16 * 4];
    let recovery = renderer
        .render(
            &clean,
            CpuTarget {
                pixels: &mut recovery_buf,
                width: 16,
                height: 16,
                stride: 16 * 4,
                format: CpuPixelFormat::Rgba8Srgb,
                scale_factor: 1.0,
            },
            DamageRegion::FULL,
            &fonts,
        )
        .expect("CpuUiRenderer must recover cleanly after adversarial draw lists");
    assert_eq!(recovery.commands_drawn, 1);
    assert!(recovery.pixels_touched >= 12 * 12);
    let center = (8 * 16 + 8) * 4;
    assert_eq!(
        &recovery_buf[center..center + 4],
        &[255, 0, 0, 255],
        "recovery render must paint exact red center pixel",
    );

    Some(CpuRasterReport {
        commands,
        accepted: outcome.is_ok(),
        invalid_draw_list: matches!(outcome, Err(CpuRenderError::InvalidDrawList)),
        invalid_target: matches!(outcome, Err(CpuRenderError::InvalidTarget)),
        recovery_pixels: recovery.pixels_touched,
    })
}
