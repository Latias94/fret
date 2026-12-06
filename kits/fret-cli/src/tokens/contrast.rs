use fret_render::Color;

pub(super) fn measure(
    foreground: Color,
    background: Color,
    surface: Option<Color>,
    apca: bool,
) -> Option<(f64, Option<f64>)> {
    let background_rgb = if background.a == 1.0 {
        rgb(background)
    } else {
        over(background, rgb(surface?))
    };
    let foreground_rgb = over(foreground, background_rgb);
    let foreground = luminance(foreground_rgb, [0.2126, 0.7152, 0.0722]);
    let background = luminance(background_rgb, [0.2126, 0.7152, 0.0722]);
    let cr = (foreground.max(background) + 0.05) / (foreground.min(background) + 0.05);
    Some((cr, apca.then(|| apca_lc(foreground_rgb, background_rgb))))
}

fn rgb(color: Color) -> [f64; 3] {
    [color.r, color.g, color.b].map(|channel| f64::from(channel).clamp(0.0, 1.0))
}

fn over(foreground: Color, background: [f64; 3]) -> [f64; 3] {
    let alpha = f64::from(foreground.a);
    let channels = rgb(foreground);
    std::array::from_fn(|index| channels[index] * alpha + background[index] * (1.0 - alpha))
}

fn luminance(rgb: [f64; 3], weights: [f64; 3]) -> f64 {
    rgb.into_iter()
        .zip(weights)
        .map(|(value, weight)| value * weight)
        .sum()
}

fn apca_lc(foreground: [f64; 3], background: [f64; 3]) -> f64 {
    let lightness = |linear: [f64; 3]| {
        let apca_rgb = linear.map(|value| {
            let srgb = if value <= 0.003_130_8 {
                12.92 * value
            } else {
                1.055 * value.powf(1.0 / 2.4) - 0.055
            };
            srgb.powf(2.4)
        });
        let luminance = luminance(apca_rgb, [0.212_672_9, 0.715_152_2, 0.072_175]);
        luminance + (0.022 - luminance).max(0.0).powf(1.414)
    };
    let foreground = lightness(foreground);
    let background = lightness(background);
    if (background - foreground).abs() < 0.0005 {
        return 0.0;
    }
    let difference = if background > foreground {
        background.powf(0.56) - foreground.powf(0.57)
    } else {
        background.powf(0.65) - foreground.powf(0.62)
    };
    let scaled = 1.14 * difference;
    if scaled.abs() < 0.1 {
        0.0
    } else {
        100.0 * (scaled - 0.027_f64.copysign(scaled))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn measures_signed_apca_and_wcag_for_black_and_white() {
        let check = |foreground, background, expected: f64| {
            let (cr, lc) = measure(foreground, background, None, true).unwrap();
            assert!((cr - 21.0).abs() < 1e-10);
            assert!((lc.unwrap() - expected).abs() < 0.01);
        };
        check(Color::BLACK, Color::WHITE, 106.04);
        check(Color::WHITE, Color::BLACK, -107.88);
    }
}
