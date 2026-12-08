use fret_render::{Color, linear_srgb_to_oklab, oklab_to_linear_srgb};

#[derive(Clone, Copy)]
pub(super) struct Oklch {
    pub(super) lightness: f64,
    pub(super) chroma: f64,
    pub(super) hue: f64,
    pub(super) alpha: f64,
}

impl Oklch {
    pub(super) fn from_color(color: Color) -> Self {
        let [red, green, blue, alpha] = color.to_array().map(f64::from);
        let [lightness, green_red, blue_yellow] = linear_srgb_to_oklab([red, green, blue]);
        let chroma = green_red.hypot(blue_yellow);
        let (chroma, hue) = if chroma < 1e-7 {
            (0.0, 0.0)
        } else {
            (
                chroma,
                blue_yellow.atan2(green_red).to_degrees().rem_euclid(360.0),
            )
        };
        Self {
            lightness,
            chroma,
            hue,
            alpha,
        }
    }

    pub(super) fn color(self) -> Color {
        let hue = self.hue.to_radians();
        let [red, green, blue] = oklab_to_linear_srgb([
            self.lightness,
            self.chroma * hue.cos(),
            self.chroma * hue.sin(),
        ])
        .map(|channel| channel as f32);
        Color::from_linear(red, green, blue, self.alpha as f32)
    }

    pub(super) fn tone(self, lightness: f64) -> Self {
        let mut tone = Self { lightness, ..self };
        let fits = |tone: Self| {
            let [red, green, blue, _] = tone.color().to_array();
            [red, green, blue]
                .into_iter()
                .all(|channel| (0.0..=1.0).contains(&channel))
        };
        if !fits(tone) {
            let (mut low, mut high) = (0.0, tone.chroma);
            for _ in 0..24 {
                tone.chroma = f64::midpoint(low, high);
                if fits(tone) {
                    low = tone.chroma;
                } else {
                    high = tone.chroma;
                }
            }
            tone.chroma = low;
        }
        tone
    }

    pub(super) fn srgb(self) -> [u8; 4] {
        srgb8(self.color())
    }

    pub(super) fn projected(self) -> Color {
        let [r, g, b, a] = self.srgb();
        Color::from_srgb8(r, g, b, a)
    }
}

fn srgb8(color: Color) -> [u8; 4] {
    let [r, g, b, a] = color.to_array();
    let byte = |value: f32| (value.clamp(0.0, 1.0) * 255.0).round() as u8;
    let [r, g, b] = [r, g, b].map(|linear| {
        byte(if linear <= 0.003_130_8 {
            12.92 * linear
        } else {
            1.055 * linear.powf(1.0 / 2.4) - 0.055
        })
    });
    [r, g, b, byte(a)]
}

pub(super) fn hex([r, g, b, a]: [u8; 4]) -> String {
    if a == 255 {
        format!("#{r:02x}{g:02x}{b:02x}")
    } else {
        format!("#{r:02x}{g:02x}{b:02x}{a:02x}")
    }
}

pub(super) enum CssColor<'a> {
    Hex(&'a str, Color),
    Oklch(Oklch),
    Hsl(Color),
}

impl<'a> CssColor<'a> {
    pub(super) fn parse(text: &'a str) -> Option<Self> {
        let text = text.trim();
        if text.starts_with('#') {
            return Color::from_hex(text).map(|color| Self::Hex(text, color));
        }
        let body = |function: &str| text.strip_prefix(function)?.strip_suffix(')');
        if let Some(body) = body("oklch(") {
            let ([lightness, chroma, hue], alpha) = channels(body)?;
            let color = Oklch {
                lightness: fraction(lightness, 1.0)?,
                chroma: fraction(chroma, 0.4)?,
                hue: angle(hue)?,
                alpha,
            };
            return ((0.0..=1.0).contains(&color.lightness)
                && color.chroma >= 0.0
                && color.color().to_array().into_iter().all(f32::is_finite))
            .then_some(Self::Oklch(color));
        }
        let ([hue, saturation, lightness], alpha) =
            channels(body("hsl(").or_else(|| body("hsla(")).unwrap_or(text))?;
        let saturation = fraction(saturation.strip_suffix('%')?, 1.0)? / 100.0;
        let lightness = fraction(lightness.strip_suffix('%')?, 1.0)? / 100.0;
        if !(0.0..=1.0).contains(&saturation) || !(0.0..=1.0).contains(&lightness) {
            return None;
        }
        let hue = angle(hue)? / 30.0;
        let chroma = saturation * lightness.min(1.0 - lightness);
        let [red, green, blue] = [0.0, 8.0, 4.0].map(|offset| {
            let sector = (offset + hue) % 12.0;
            (lightness - chroma * (sector - 3.0).min(9.0 - sector).clamp(-1.0, 1.0)) as f32
        });
        Some(Self::Hsl(Color::from_srgb(red, green, blue, alpha as f32)))
    }

    pub(super) fn oklch(self) -> Oklch {
        match self {
            Self::Oklch(color) => color,
            Self::Hex(_, color) | Self::Hsl(color) => Oklch::from_color(color),
        }
    }

    pub(super) fn source(self) -> String {
        match self {
            Self::Hex(hex, _) => hex.to_ascii_lowercase(),
            Self::Oklch(color) => hex(color.tone(color.lightness).srgb()),
            Self::Hsl(color) => hex(srgb8(color)),
        }
    }
}

fn channels(body: &str) -> Option<([&str; 3], f64)> {
    let (body, slash_alpha) = body
        .split_once('/')
        .map_or((body, None), |(body, alpha)| (body, Some(alpha)));
    let (channels, alpha) = if body.contains(',') {
        let mut parts = body.split(',').map(str::trim);
        let channels = [parts.next()?, parts.next()?, parts.next()?];
        let comma_alpha = parts.next();
        if parts.next().is_some() || comma_alpha.is_some() && slash_alpha.is_some() {
            return None;
        }
        (channels, comma_alpha.or(slash_alpha))
    } else {
        let mut parts = body.split_whitespace();
        let channels = [parts.next()?, parts.next()?, parts.next()?];
        if parts.next().is_some() {
            return None;
        }
        (channels, slash_alpha)
    };
    let alpha = match alpha {
        Some(value) => fraction(value.trim(), 1.0)?,
        None => 1.0,
    };
    (0.0..=1.0).contains(&alpha).then_some((channels, alpha))
}

fn finite(value: &str) -> Option<f64> {
    value.parse::<f64>().ok().filter(|value| value.is_finite())
}

fn fraction(value: &str, percentage_scale: f64) -> Option<f64> {
    match value.strip_suffix('%') {
        Some(percent) => Some(finite(percent)? / 100.0 * percentage_scale),
        None => finite(value),
    }
}

fn angle(value: &str) -> Option<f64> {
    for (unit, scale) in [
        ("grad", 0.9),
        ("rad", 180.0 / std::f64::consts::PI),
        ("deg", 1.0),
        ("turn", 360.0),
    ] {
        if let Some(number) = value.strip_suffix(unit) {
            let degrees = finite(number)? * scale;
            return degrees.is_finite().then(|| degrees.rem_euclid(360.0));
        }
    }
    Some(finite(value)?.rem_euclid(360.0))
}
