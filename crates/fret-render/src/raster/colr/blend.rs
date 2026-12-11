use skrifa::color::CompositeMode;

/// Alpha-premultiplied sRGB, as used by the OpenType color line.
pub(super) type Pixel = [f32; 4];

pub(super) fn over(src: Pixel, dst: Pixel) -> Pixel {
    factors(src, dst, 1.0, 1.0 - src[3])
}

fn factors(src: Pixel, dst: Pixel, s: f32, d: f32) -> Pixel {
    std::array::from_fn(|i| src[i] * s + dst[i] * d)
}

pub(super) fn composite(mode: CompositeMode, src: Pixel, dst: Pixel) -> Pixel {
    use CompositeMode::*;
    let (sa, da) = (src[3], dst[3]);
    match mode {
        Clear => [0.0; 4],
        Src => src,
        Dest => dst,
        SrcOver | Unknown => over(src, dst),
        DestOver => over(dst, src),
        SrcIn => factors(src, dst, da, 0.0),
        DestIn => factors(src, dst, 0.0, sa),
        SrcOut => factors(src, dst, 1.0 - da, 0.0),
        DestOut => factors(src, dst, 0.0, 1.0 - sa),
        SrcAtop => factors(src, dst, da, 1.0 - sa),
        DestAtop => factors(src, dst, 1.0 - da, sa),
        Xor => factors(src, dst, 1.0 - da, 1.0 - sa),
        Plus => factors(src, dst, 1.0, 1.0).map(|v| v.min(1.0)),
        _ if sa == 0.0 || da == 0.0 => over(src, dst),
        _ => {
            let [r, g, b, _] = src.map(|v| v / sa);
            let source = [r, g, b];
            let [r, g, b, _] = dst.map(|v| v / da);
            let backdrop = [r, g, b];
            let ink = match mode {
                HslHue => set_lum(set_sat(source, sat(backdrop)), lum(backdrop)),
                HslSaturation => set_lum(set_sat(backdrop, sat(source)), lum(backdrop)),
                HslColor => set_lum(source, lum(backdrop)),
                HslLuminosity => set_lum(backdrop, lum(source)),
                _ => std::array::from_fn(|i| channel(mode, source[i], backdrop[i])),
            };
            let mut out = factors(src, dst, 1.0 - da, 1.0 - sa);
            for i in 0..3 {
                out[i] += sa * da * ink[i];
            }
            out[3] = sa + da - sa * da;
            out
        }
    }
}

fn channel(mode: CompositeMode, s: f32, d: f32) -> f32 {
    use CompositeMode::*;
    match mode {
        Screen => s + d - s * d,
        Overlay => hard_light(d, s),
        Darken => s.min(d),
        Lighten => s.max(d),
        ColorDodge if d == 0.0 => 0.0,
        ColorDodge if s >= 1.0 => 1.0,
        ColorDodge => (d / (1.0 - s)).min(1.0),
        ColorBurn if d >= 1.0 => 1.0,
        ColorBurn if s == 0.0 => 0.0,
        ColorBurn => 1.0 - ((1.0 - d) / s).min(1.0),
        HardLight => hard_light(s, d),
        SoftLight if s <= 0.5 => d - (1.0 - 2.0 * s) * d * (1.0 - d),
        SoftLight => {
            let light = if d <= 0.25 {
                ((16.0 * d - 12.0) * d + 4.0) * d
            } else {
                d.sqrt()
            };
            d + (2.0 * s - 1.0) * (light - d)
        }
        Difference => (d - s).abs(),
        Exclusion => d + s - 2.0 * d * s,
        Multiply => d * s,
        _ => s,
    }
}

fn hard_light(s: f32, d: f32) -> f32 {
    if s <= 0.5 {
        2.0 * s * d
    } else {
        1.0 - 2.0 * (1.0 - s) * (1.0 - d)
    }
}

fn lum([r, g, b]: [f32; 3]) -> f32 {
    0.30 * r + 0.59 * g + 0.11 * b
}

fn sat(rgb: [f32; 3]) -> f32 {
    rgb.into_iter().fold(0.0, f32::max) - rgb.into_iter().fold(1.0, f32::min)
}

fn set_sat(rgb: [f32; 3], saturation: f32) -> [f32; 3] {
    let low = rgb.into_iter().fold(1.0, f32::min);
    let span = sat(rgb);
    if span > 0.0 {
        rgb.map(|v| (v - low) * saturation / span)
    } else {
        [0.0; 3]
    }
}

fn set_lum(rgb: [f32; 3], luminance: f32) -> [f32; 3] {
    let delta = luminance - lum(rgb);
    let mut color = rgb.map(|v| v + delta);
    let low = color.into_iter().fold(0.0, f32::min);
    let high = color.into_iter().fold(1.0, f32::max);
    if low < 0.0 {
        color = color.map(|v| luminance + (v - luminance) * luminance / (luminance - low));
    }
    if high > 1.0 {
        color = color.map(|v| luminance + (v - luminance) * (1.0 - luminance) / (high - luminance));
    }
    color
}
