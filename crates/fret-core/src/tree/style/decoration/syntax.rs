use fret_render::{
    BoxShadow, Color, Gradient, GradientColorSpace, GradientStop, MAX_BOX_SHADOWS,
    MAX_GRADIENT_STOPS,
};
use smallvec::SmallVec;

pub(super) fn box_shadows(text: &str) -> Option<SmallVec<[BoxShadow; 2]>> {
    if text.trim() == "none" {
        return Some(SmallVec::new());
    }
    let items = split_top_level(text, true)?;
    if items.len() > MAX_BOX_SHADOWS {
        return None;
    }
    items.into_iter().map(box_shadow).collect()
}

fn box_shadow(text: &str) -> Option<BoxShadow> {
    let fields = split_top_level(text, false)?;
    let (inset, fields) = match fields.split_first()? {
        (&"inset", rest) => (true, rest),
        _ => (false, fields.as_slice()),
    };
    let (&color, lengths) = fields.split_last()?;
    let [x, y, optional @ ..] = lengths else {
        return None;
    };
    let (blur, spread) = match optional {
        [] => (0.0, 0.0),
        [blur] => (pixels(blur)?, 0.0),
        [blur, spread] => (pixels(blur)?, pixels(spread)?),
        _ => return None,
    };
    (blur >= 0.0).then_some(BoxShadow {
        inset,
        offset: [pixels(x)?, pixels(y)?],
        blur,
        spread,
        color: parse_color(color)?,
    })
}

pub(super) fn gradient(text: &str) -> Option<Option<Gradient>> {
    if text.trim() == "none" {
        return Some(None);
    }
    let (kind, body) = text.trim().split_once('(')?;
    let fields = split_top_level(body.strip_suffix(')')?, true)?;
    let (color_space, fields) = match fields.split_first()? {
        (field, rest) if field.split_whitespace().next()? == "in" => {
            let (_, name) = field.split_once(char::is_whitespace)?;
            let space = match name.trim() {
                "linear" => GradientColorSpace::Linear,
                "srgb" => GradientColorSpace::Srgb,
                "oklab" => GradientColorSpace::Oklab,
                _ => return None,
            };
            (space, rest)
        }
        _ => (GradientColorSpace::default(), fields.as_slice()),
    };
    let (first, rest) = fields.split_first()?;
    let gradient = match kind {
        "linear-gradient" => {
            let (angle, fields) = angle(first).map_or((0.0, fields), |angle| (angle, rest));
            Gradient::Linear {
                angle,
                stops: stops(fields)?,
                color_space,
            }
        }
        "radial-gradient" => {
            let mut header = first.split_whitespace();
            let (center, fields) = if header.next() == Some("at") {
                let center = center(&mut header)?;
                if header.next().is_some() {
                    return None;
                }
                (center, rest)
            } else {
                ([0.5; 2], fields)
            };
            Gradient::Radial {
                center,
                radius: [0.5; 2],
                stops: stops(fields)?,
                color_space,
            }
        }
        "conic-gradient" => {
            let mut header = first.split_whitespace().peekable();
            let from = header.next_if_eq(&"from").is_some();
            let start_angle = if from { angle(header.next()?)? } else { 0.0 };
            let at = header.next_if_eq(&"at").is_some();
            let center = if at { center(&mut header)? } else { [0.5; 2] };
            let fields = if from || at {
                if header.next().is_some() {
                    return None;
                }
                rest
            } else {
                fields
            };
            Gradient::Conic {
                center,
                start_angle,
                stops: stops(fields)?,
                color_space,
            }
        }
        _ => return None,
    };
    Some(Some(gradient))
}

fn stops(fields: &[&str]) -> Option<SmallVec<[GradientStop; 4]>> {
    if !(2..=MAX_GRADIENT_STOPS).contains(&fields.len()) {
        return None;
    }
    let mut stops = SmallVec::<[GradientStop; 4]>::new();
    for field in fields {
        let parts = split_top_level(field, false)?;
        let (color, offset) = match parts.as_slice() {
            [color] => (color, f32::NAN),
            [color, offset] => (color, unit_fraction(offset)?),
            _ => return None,
        };
        stops.push(GradientStop {
            color: parse_color(color)?,
            offset,
        });
    }
    let last = stops.len() - 1;
    if stops[0].offset.is_nan() {
        stops[0].offset = 0.0;
    }
    if stops[last].offset.is_nan() {
        stops[last].offset = 1.0;
    }
    let mut start = 0;
    while start < last {
        let end = (start + 1..=last).find(|&index| !stops[index].offset.is_nan())?;
        let low = stops[start].offset;
        let high = stops[end].offset;
        let step = (high - low) / (end - start) as f32;
        for (index, stop) in stops[start + 1..end].iter_mut().enumerate() {
            stop.offset = low + step * (index + 1) as f32;
        }
        start = end;
    }
    Some(stops)
}

fn center<'a>(tokens: &mut impl Iterator<Item = &'a str>) -> Option<[f32; 2]> {
    Some([fraction(tokens.next()?)?, fraction(tokens.next()?)?])
}

fn number(text: &str) -> Option<f32> {
    text.parse::<f32>().ok().filter(|value| value.is_finite())
}

fn pixels(text: &str) -> Option<f32> {
    number(text.strip_suffix("px").unwrap_or(text))
}

fn angle(text: &str) -> Option<f32> {
    if let Some(degrees) = text.strip_suffix("deg") {
        return Some(number(degrees)?.to_radians());
    }
    if let Some(turns) = text.strip_suffix("turn") {
        let radians = number(turns)? * std::f32::consts::TAU;
        return radians.is_finite().then_some(radians);
    }
    number(text.strip_suffix("rad").unwrap_or(text))
}

fn fraction(text: &str) -> Option<f32> {
    if let Some(percent) = text.strip_suffix('%') {
        Some(number(percent)? / 100.0)
    } else {
        number(text)
    }
}

fn unit_fraction(text: &str) -> Option<f32> {
    fraction(text).filter(|value| (0.0..=1.0).contains(value))
}

fn parse_color(text: &str) -> Option<Color> {
    if text == "transparent" {
        return Some(Color::TRANSPARENT);
    }
    if text.starts_with('#') {
        return Color::from_hex(text);
    }
    let rgb = text.strip_prefix("rgb(")?.strip_suffix(')')?;
    let (channels, alpha) = rgb
        .split_once('/')
        .map_or((rgb, None), |(channels, alpha)| {
            (channels, Some(alpha.trim()))
        });
    let commas = channels.contains(',');
    let fields = split_top_level(channels, commas)?;
    let (rgb, alpha) = match fields.as_slice() {
        [r, g, b] => ([r, g, b], alpha),
        [r, g, b, alpha] if commas && !text.contains('/') => ([r, g, b], Some(*alpha)),
        _ => return None,
    };
    let channel = |token: &str| {
        if token.ends_with('%') {
            unit_fraction(token)
        } else {
            number(token)
                .filter(|value| (0.0..=255.0).contains(value))
                .map(|value| value / 255.0)
        }
    };
    Some(Color::from_srgb(
        channel(rgb[0])?,
        channel(rgb[1])?,
        channel(rgb[2])?,
        unit_fraction(alpha.unwrap_or("1"))?,
    ))
}

fn split_top_level(text: &str, commas: bool) -> Option<SmallVec<[&str; 10]>> {
    let mut fields = SmallVec::new();
    let mut depth = 0_usize;
    let mut start = 0;
    for (index, ch) in text.char_indices() {
        match ch {
            '(' => depth += 1,
            ')' => depth = depth.checked_sub(1)?,
            _ if depth == 0
                && if commas {
                    ch == ','
                } else {
                    ch.is_whitespace()
                } =>
            {
                let field = text[start..index].trim();
                if !field.is_empty() {
                    fields.push(field);
                } else if commas {
                    return None;
                }
                if fields.len() == MAX_GRADIENT_STOPS + 2 {
                    return None;
                }
                start = index + ch.len_utf8();
            }
            _ => {}
        }
    }
    let last = text[start..].trim();
    if depth != 0 || commas && last.is_empty() {
        return None;
    }
    if !last.is_empty() {
        fields.push(last);
    }
    Some(fields)
}
