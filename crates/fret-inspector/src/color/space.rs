//! Color coordinates over the picker's normalized linear sRGB base.

use std::f64::consts::TAU;

pub(super) fn encode_srgb(linear: f64) -> f64 {
    if linear <= 0.003_130_8 {
        linear * 12.92
    } else {
        1.055 * linear.powf(1.0 / 2.4) - 0.055
    }
}

pub(super) fn decode_srgb(encoded: f64) -> f64 {
    if encoded <= 0.04045 {
        encoded / 12.92
    } else {
        ((encoded + 0.055) / 1.055).powf(2.4)
    }
}

pub(super) fn to_hsv(rgb: [f64; 3], [hue, saturation]: [f64; 2]) -> [f64; 3] {
    let [r, g, b] = rgb.map(encode_srgb);
    let value = r.max(g).max(b);
    let chroma = value - r.min(g).min(b);
    if chroma == 0.0 {
        return [hue, if value == 0.0 { saturation } else { 0.0 }, value];
    }
    let sector = if value == r {
        (g - b) / chroma
    } else if value == g {
        (b - r) / chroma + 2.0
    } else {
        (r - g) / chroma + 4.0
    };
    [keep_hue_endpoint(sector * 60.0, hue), chroma / value, value]
}

pub(super) fn from_hsv([hue, saturation, value]: [f64; 3]) -> [f64; 3] {
    let sector = hue.rem_euclid(360.0) / 60.0;
    let chroma = saturation * value;
    let secondary = chroma * (1.0 - (sector % 2.0 - 1.0).abs());
    let rgb = match sector as u8 {
        0 => [chroma, secondary, 0.0],
        1 => [secondary, chroma, 0.0],
        2 => [0.0, chroma, secondary],
        3 => [0.0, secondary, chroma],
        4 => [secondary, 0.0, chroma],
        _ => [chroma, 0.0, secondary],
    };
    rgb.map(|channel| decode_srgb(channel + (value - chroma)).clamp(0.0, 1.0))
}

fn keep_hue_endpoint(hue: f64, previous: f64) -> f64 {
    let hue = hue.rem_euclid(360.0);
    if hue == 0.0 && previous == 360.0 {
        360.0
    } else {
        hue
    }
}

// OKHSL uses Ottosson's toe curve and two rational chroma segments meeting at saturation 0.8.
// https://bottosson.github.io/posts/colorpicker/
pub(super) fn to_okhsl(rgb: [f64; 3], [hue, saturation]: [f64; 2]) -> [f64; 3] {
    let [lightness, a, b] = to_oklab(rgb);
    if rgb == [0.0; 3] || rgb == [1.0; 3] {
        return [hue, saturation, rgb[0]];
    }
    let chroma = a.hypot(b);
    if chroma <= 5e-8 * lightness {
        return [hue, 0.0, toe(lightness)];
    }
    let [soft, mid, max] = chroma_limits(lightness, [a / chroma, b / chroma]);
    let [offset, slope, curve, start, extent] = saturation_segment(soft, mid, max, chroma >= mid);
    let position = (chroma - offset) / (slope + curve * (chroma - offset));
    [
        keep_hue_endpoint(b.atan2(a).to_degrees(), hue),
        (start + extent * position).clamp(0.0, 1.0),
        toe(lightness).clamp(0.0, 1.0),
    ]
}

pub(super) fn from_okhsl([hue, saturation, lightness]: [f64; 3]) -> [f64; 3] {
    if lightness == 0.0 || lightness == 1.0 {
        return [lightness; 3];
    }
    let lightness = (lightness * (lightness + TOE_K1)) / (TOE_K3 * (lightness + TOE_K2));
    if saturation == 0.0 || lightness >= 1.0 - f64::EPSILON {
        return [lightness.powi(3); 3];
    }
    let (b, a) = (hue.rem_euclid(360.0) / 360.0 * TAU).sin_cos();
    let [soft, mid, max] = chroma_limits(lightness, [a, b]);
    let [offset, slope, curve, start, extent] =
        saturation_segment(soft, mid, max, saturation >= 0.8);
    let position = (saturation - start) / extent;
    let chroma = offset + position * slope / (1.0 - curve * position);
    to_linear(lightness, chroma, lms_direction([a, b])).map(|channel| channel.clamp(0.0, 1.0))
}

fn saturation_segment(soft: f64, mid: f64, max: f64, upper: bool) -> [f64; 5] {
    if upper {
        let slope = 0.2 * mid.powi(2) * 1.25_f64.powi(2) / soft;
        [mid, slope, 1.0 - slope / (max - mid), 0.8, 0.2]
    } else {
        let slope = 0.8 * soft;
        [0.0, slope, 1.0 - slope / mid, 0.0, 0.8]
    }
}

const TOE_K1: f64 = 0.206;
const TOE_K2: f64 = 0.03;
const TOE_K3: f64 = (1.0 + TOE_K1) / (1.0 + TOE_K2);

fn toe(lightness: f64) -> f64 {
    let x = TOE_K3 * lightness - TOE_K1;
    let root = (x * x + 4.0 * TOE_K2 * TOE_K3 * lightness).sqrt();
    if x < 0.0 {
        // The rationalized form avoids cancellation near black.
        2.0 * TOE_K2 * TOE_K3 * lightness / (root - x)
    } else {
        (x + root) * 0.5
    }
}

fn to_oklab(rgb: [f64; 3]) -> [f64; 3] {
    let lms = [
        [0.412_221_470_8, 0.536_332_536_3, 0.051_445_992_9],
        [0.211_903_498_2, 0.680_699_545_1, 0.107_396_956_6],
        [0.088_302_461_9, 0.281_718_837_6, 0.629_978_700_5],
    ]
    .map(|row| dot(row, rgb).cbrt());
    [
        [0.210_454_255_3, 0.793_617_785, -0.004_072_046_8],
        [1.977_998_495_1, -2.428_592_205, 0.450_593_709_9],
        [0.025_904_037_1, 0.782_771_766_2, -0.808_675_766],
    ]
    .map(|row| dot(row, lms))
}

const LMS_TO_RGB: [[f64; 3]; 3] = [
    [4.076_741_662_1, -3.307_711_591_3, 0.230_969_929_2],
    [-1.268_438_004_6, 2.609_757_401_1, -0.341_319_396_5],
    [-0.004_196_086_3, -0.703_418_614_7, 1.707_614_701],
];

fn lms_direction([a, b]: [f64; 2]) -> [f64; 3] {
    [
        0.396_337_777_4 * a + 0.215_803_757_3 * b,
        -0.105_561_345_8 * a - 0.063_854_172_8 * b,
        -0.089_484_177_5 * a - 1.291_485_548 * b,
    ]
}

fn to_linear(lightness: f64, chroma: f64, direction: [f64; 3]) -> [f64; 3] {
    let lms = direction.map(|slope| (lightness + chroma * slope).powi(3));
    LMS_TO_RGB.map(|row| dot(row, lms))
}

fn dot([a, b, c]: [f64; 3], [x, y, z]: [f64; 3]) -> f64 {
    a * x + b * y + c * z
}

fn chroma_limits(lightness: f64, [a, b]: [f64; 2]) -> [f64; 3] {
    // Fit the first zero crossing at L = 1, then refine it with Halley's method.
    let (channel, mut saturation) = if -1.881_703_28 * a - 0.809_364_93 * b > 1.0 {
        (
            0,
            1.190_862_77
                + a * (1.765_767_28 + 0.755_151_97 * a + 0.567_712_45 * b)
                + 0.596_626_41 * b,
        )
    } else if 1.814_441_04 * a - 1.194_452_76 * b > 1.0 {
        (
            1,
            0.739_565_15
                + a * (-0.459_544_04 + 0.125_410_70 * a + 0.145_032_04 * b)
                + 0.082_854_27 * b,
        )
    } else {
        (
            2,
            1.357_336_52 + a * (-0.009_157_99 - 0.505_596_06 * a + 0.006_921_67 * b)
                - 1.151_302_10 * b,
        )
    };
    let direction = lms_direction([a, b]);
    for _ in 0..3 {
        let step = gamut_step(1.0, saturation, direction, LMS_TO_RGB[channel], 0.0);
        saturation += step.0;
    }
    let cusp_lightness = to_linear(1.0, saturation, direction)
        .into_iter()
        .fold(0.0, f64::max)
        .recip()
        .cbrt();
    let lower = lightness * saturation;
    let upper = (1.0 - lightness) * cusp_lightness * saturation / (1.0 - cusp_lightness);
    let triangle = lower.min(upper);
    let mut max = triangle;
    if lightness > cusp_lightness {
        for _ in 0..3 {
            let step = LMS_TO_RGB
                .map(|row| gamut_step(lightness, max, direction, row, 1.0))
                .into_iter()
                .filter(|&(_, derivative)| derivative > 0.0)
                .map(|(step, _)| step)
                .reduce(f64::min);
            max += step.unwrap_or(0.0);
        }
    }

    // Reference mid-chroma fit. The two soft minima give continuous saturation across hues.
    let mid_s = 0.115_169_93
        + 1.0
            / (7.447_789_70
                + 4.159_012_40 * b
                + a * (-2.195_573_47
                    + 1.751_984_01 * b
                    + a * (-2.137_049_48 - 10.023_010_43 * b
                        + a * (-4.248_945_61 + 5.387_708_19 * b + 4.698_910_13 * a))));
    let mid_t = 0.112_396_42
        + 1.0
            / (1.613_203_20 - 0.681_243_79 * b
                + a * (0.403_706_12
                    + 0.901_481_23 * b
                    + a * (-0.270_879_43
                        + 0.612_239_90 * b
                        + a * (0.002_992_15 - 0.453_995_68 * b - 0.146_618_72 * a))));
    let mid = 0.9 * (max / triangle) * soft_min(lightness * mid_s, (1.0 - lightness) * mid_t, 4);
    let soft = soft_min(lightness * 0.4, (1.0 - lightness) * 0.8, 2);
    [soft, mid, max]
}

fn gamut_step(
    lightness: f64,
    chroma: f64,
    direction: [f64; 3],
    weights: [f64; 3],
    boundary: f64,
) -> (f64, f64) {
    let lms = direction.map(|slope| lightness + chroma * slope);
    let derivative = std::array::from_fn(|i| 3.0 * direction[i] * lms[i].powi(2));
    let curvature = std::array::from_fn(|i| 6.0 * direction[i].powi(2) * lms[i]);
    let value = dot(weights, lms.map(|v| v.powi(3))) - boundary;
    let slope = dot(weights, derivative);
    let factor = slope / (slope.powi(2) - 0.5 * value * dot(weights, curvature));
    (-value * factor, factor)
}

fn soft_min(a: f64, b: f64, power: i32) -> f64 {
    let lower = a.min(b);
    let ratio = lower / a.max(b);
    lower / (1.0 + ratio.powi(power)).powf(1.0 / f64::from(power))
}
