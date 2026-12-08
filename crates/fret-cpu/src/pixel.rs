use fret_render::{BlendMode, Color, ColorMatrix};

/// Premultiplied linear RGBA.
pub(crate) type Pixel = [f32; 4];

#[inline]
pub(crate) fn unit(value: f32) -> f32 {
    if value.is_nan() {
        0.0
    } else {
        value.clamp(0.0, 1.0)
    }
}

#[inline]
pub(crate) fn premultiply(color: Color) -> Pixel {
    let [r, g, b, a] = color.to_array();
    let a = unit(a);
    let channel = |v: f32| if v.is_finite() { v * a } else { 0.0 };
    [channel(r), channel(g), channel(b), a]
}

#[inline]
pub(crate) fn scale(pixel: Pixel, weight: f32) -> Pixel {
    pixel.map(|v| v * weight)
}

#[inline]
pub(crate) fn src_over(src: Pixel, dst: Pixel) -> Pixel {
    let keep = 1.0 - src[3];
    std::array::from_fn(|i| src[i] + dst[i] * keep)
}

#[inline]
pub(crate) fn lerp(from: Pixel, to: Pixel, weight: f32) -> Pixel {
    std::array::from_fn(|i| from[i] + (to[i] - from[i]) * weight)
}

pub(crate) fn blend(src: Pixel, dst: Pixel, mode: BlendMode) -> Pixel {
    let mut combined = src_over(src, dst);
    match mode {
        BlendMode::SrcOver => return combined,
        BlendMode::DstIn => return scale(dst, src[3]),
        BlendMode::Darken if src[3] == 0.0 => return dst,
        BlendMode::Subtract => combined[3] = dst[3],
        _ => {}
    }
    for i in 0..3 {
        let (s, d) = (src[i], dst[i]);
        let mask = s.max(0.0).min(src[3]);
        combined[i] = match mode {
            BlendMode::Multiply => d * (1.0 - src[3] + mask) + s * (1.0 - dst[3]),
            BlendMode::Screen => d * (1.0 - mask) + s,
            BlendMode::Additive => s + d,
            BlendMode::Darken => s.min(d),
            BlendMode::Lighten => s.max(d),
            BlendMode::Subtract => d - s,
            BlendMode::SrcOver | BlendMode::DstIn => unreachable!(),
        };
    }
    combined
}

pub(crate) fn filter(pixel: Pixel, matrix: &ColorMatrix, clip: f32) -> Pixel {
    let [r, g, b, a] = pixel;
    let straight = if a > 0.0 {
        [r / a, g / a, b / a, a]
    } else {
        [0.0; 4]
    };
    let [r, g, b, alpha] = matrix.rows.map(|row| {
        let [r, g, b, a] = straight;
        row[0] * r + row[1] * g + row[2] * b + row[3] * a + row[4]
    });
    let alpha = unit(alpha);
    let old = a.max(0.0).min(alpha);
    premultiply(Color::from_linear(
        r,
        g,
        b,
        (old + (alpha - old) * clip).min(clip),
    ))
}

pub(crate) fn saturate([r, g, b, a]: Pixel, saturation: f32) -> Pixel {
    if saturation == 1.0 {
        return [r, g, b, a];
    }
    let luma = 0.2126 * r + 0.7152 * g + 0.0722 * b;
    lerp([luma, luma, luma, a], [r, g, b, a], saturation)
}

pub(crate) fn srgb_to_linear(value: f32) -> f32 {
    if value <= 0.04045 {
        value / 12.92
    } else {
        ((value + 0.055) / 1.055).powf(2.4)
    }
}

pub(crate) fn linear_to_srgb(value: f32) -> f32 {
    if value <= 0.003_130_8 {
        12.92 * value
    } else {
        1.055 * value.powf(1.0 / 2.4) - 0.055
    }
}

/// The same framebuffer-space IGN and sRGB step as `fret_dither_sdr` in WGSL.
#[inline]
pub(crate) fn dither_srgb([r, g, b, a]: Pixel, x: usize, y: usize) -> Pixel {
    if a <= 0.0 {
        return [r, g, b, a];
    }
    let noise = (52.982_918_f32
        * (x as f32)
            .mul_add(0.067_110_56, y as f32 * 0.005_837_15)
            .fract())
    .fract();
    let scale = a * (0.5 / 255.0);
    let dither = |channel: f32| {
        let step = (1.4 * unit(channel / a).sqrt()).max(1.0 / 12.92);
        let room = channel.min(a - channel).max(0.0);
        channel + (2.0 * noise - 1.0) * room.min(step * scale)
    };
    [dither(r), dither(g), dither(b), a]
}

pub(crate) fn quantize(value: f32) -> u8 {
    (255.0 * unit(value)).round() as u8
}

pub(crate) fn rgba8([r, g, b, a]: Pixel) -> [u8; 4] {
    let alpha = quantize(a);
    if alpha == 0 {
        return [0; 4];
    }
    let encode = |v: f32| quantize(linear_to_srgb(unit(v / a)));
    [encode(r), encode(g), encode(b), alpha]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ign_spans_adjacent_srgb_levels_and_preserves_alpha_and_endpoints() {
        let mid = srgb_to_linear(40.5 / 255.0);
        let source = premultiply(Color::from_linear(mid, 1.0, 0.0, 0.5));
        let mut seen = [false; 2];
        for x in 0..32 {
            let actual = dither_srgb(source, x, 5);
            let [red, green, blue, alpha] = rgba8(actual);
            assert_eq!([green, blue, alpha], [255, 0, 128]);
            assert_eq!(actual[3], source[3]);
            assert!((40..=41).contains(&red));
            seen[usize::from(red - 40)] = true;
            assert_eq!(dither_srgb([0.0; 4], x, 5), [0.0; 4]);
        }
        assert_eq!(seen, [true; 2]);
    }
}
