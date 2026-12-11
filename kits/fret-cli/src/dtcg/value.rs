use std::collections::BTreeMap;

use fret_render::oklab_to_linear_srgb;

use crate::color::hex;

use super::json::{self, Number, Value};
use super::{Error, Object, invalid, join, object};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Kind {
    Color,
    Dimension,
    FontFamily,
    FontWeight,
    Number,
    Duration,
    CubicBezier,
    Shadow,
    Border,
    Typography,
    String,
    StrokeStyle,
    Gradient,
    Transition,
}

impl Kind {
    pub(super) fn from_name(name: &str) -> Option<Self> {
        Some(match name {
            "color" => Self::Color,
            "dimension" => Self::Dimension,
            "fontFamily" => Self::FontFamily,
            "fontWeight" => Self::FontWeight,
            "number" => Self::Number,
            "duration" => Self::Duration,
            "cubicBezier" => Self::CubicBezier,
            "shadow" => Self::Shadow,
            "border" => Self::Border,
            "typography" => Self::Typography,
            "string" => Self::String,
            "strokeStyle" => Self::StrokeStyle,
            "gradient" => Self::Gradient,
            "transition" => Self::Transition,
            _ => return None,
        })
    }

    pub(super) fn as_str(self) -> &'static str {
        match self {
            Self::Color => "color",
            Self::Dimension => "dimension",
            Self::FontFamily => "fontFamily",
            Self::FontWeight => "fontWeight",
            Self::Number => "number",
            Self::Duration => "duration",
            Self::CubicBezier => "cubicBezier",
            Self::Shadow => "shadow",
            Self::Border => "border",
            Self::Typography => "typography",
            Self::String => "string",
            Self::StrokeStyle => "strokeStyle",
            Self::Gradient => "gradient",
            Self::Transition => "transition",
        }
    }

    pub(super) fn fret_type(self) -> &'static str {
        match self {
            Self::Color => "Color",
            Self::Dimension => "Length",
            Self::Duration => "Duration",
            Self::Number | Self::FontWeight => "Number",
            _ => "String",
        }
    }

    pub(super) fn declared(properties: &Object, path: &str) -> Result<Option<Self>, Error> {
        properties
            .get("$type")
            .map(|kind| {
                kind.as_str()
                    .and_then(Self::from_name)
                    .ok_or_else(|| invalid(path, format!("unsupported $type {kind}")))
            })
            .transpose()
    }
}

pub(super) type ReferenceKinds = BTreeMap<String, Kind>;

pub(super) fn check_kind(expected: Option<Kind>, actual: Kind, path: &str) -> Result<(), Error> {
    if let Some(expected) = expected
        && expected != actual
    {
        return Err(invalid(
            path,
            format!("reference type mismatch: expected {expected:?}, got {actual:?}"),
        ));
    }
    Ok(())
}

pub(super) fn validate(
    kind: Kind,
    value: &Value,
    path: &str,
    types: &ReferenceKinds,
) -> Result<(), Error> {
    use Kind::*;
    if let Some(&actual) = types.get(path) {
        check_kind(Some(kind), actual, path)?;
    }
    match kind {
        Color => {
            if let Some(fields) = value.as_object() {
                check_number_reference(types, &join(path, "alpha"))?;
                if let Some(components) = fields.get("components").and_then(Value::as_array) {
                    for (index, component) in components.iter().enumerate() {
                        if component.as_str() != Some("none") {
                            check_number_reference(types, &format!("{path}.components[{index}]"))?;
                        }
                    }
                }
            }
            rgba(value, path)?;
        }
        Dimension | Duration => {
            check_number_reference(types, &join(path, "value"))?;
            unit_value(kind, value, path)?;
        }
        FontFamily => {
            families(value, path)?;
        }
        FontWeight => {
            weight(value, path)?;
        }
        Number => {
            let number = number(value, path)?;
            if !number.to_string().contains(['.', 'e', 'E']) && !number.is_i64() {
                return Err(invalid(path, "integer is outside the .fret i64 range"));
            }
        }
        String if value.is_string() => {}
        String => return Err(invalid(path, "expected a string")),
        CubicBezier => {
            let [x1, y1, x2, y2]: &[Value; 4] = value
                .as_array()
                .and_then(|values| values.as_slice().try_into().ok())
                .ok_or_else(|| invalid(path, "expected four cubic Bézier coordinates"))?;
            for index in 0..4 {
                check_number_reference(types, &format!("{path}[{index}]"))?;
            }
            interval(x1, path, "first x coordinate")?;
            interval(x2, path, "second x coordinate")?;
            number(y1, path)?;
            number(y2, path)?;
        }
        Shadow => match value.as_array() {
            Some(layers) => {
                for (index, layer) in layers.iter().enumerate() {
                    let location = format!("{path}[{index}]");
                    if layer.is_array() {
                        return Err(invalid(
                            &location,
                            "a shadow layer must reference one shadow",
                        ));
                    }
                    validate(Shadow, layer, &location, types)?;
                }
            }
            None => composite(value, path, SHADOW, &["inset"], types)?,
        },
        Border => composite(value, path, BORDER, &[], types)?,
        Typography => composite(value, path, TYPOGRAPHY, &[], types)?,
        Transition => composite(value, path, TRANSITION, &[], types)?,
        Gradient => gradient(value, path, types)?,
        StrokeStyle => stroke_style(value, path, types)?,
    }
    Ok(())
}

fn check_number_reference(types: &ReferenceKinds, path: &str) -> Result<(), Error> {
    if let Some(&actual) = types.get(path) {
        check_kind(Some(Kind::Number), actual, path)?;
    }
    Ok(())
}

const SHADOW: &[(&str, Kind)] = &[
    ("color", Kind::Color),
    ("offsetX", Kind::Dimension),
    ("offsetY", Kind::Dimension),
    ("blur", Kind::Dimension),
    ("spread", Kind::Dimension),
];
const BORDER: &[(&str, Kind)] = &[
    ("color", Kind::Color),
    ("width", Kind::Dimension),
    ("style", Kind::StrokeStyle),
];
const TYPOGRAPHY: &[(&str, Kind)] = &[
    ("fontFamily", Kind::FontFamily),
    ("fontSize", Kind::Dimension),
    ("fontWeight", Kind::FontWeight),
    ("letterSpacing", Kind::Dimension),
    ("lineHeight", Kind::Number),
];

const TRANSITION: &[(&str, Kind)] = &[
    ("duration", Kind::Duration),
    ("delay", Kind::Duration),
    ("timingFunction", Kind::CubicBezier),
];
const GRADIENT_STOP: &[(&str, Kind)] = &[("color", Kind::Color), ("position", Kind::Number)];

fn gradient(value: &Value, path: &str, types: &ReferenceKinds) -> Result<(), Error> {
    let stops = value
        .as_array()
        .ok_or_else(|| invalid(path, "expected an array of gradient stops"))?;
    for (index, stop) in stops.iter().enumerate() {
        let location = format!("{path}[{index}]");
        if let Some(&kind) = types.get(&location) {
            check_kind(Some(Kind::Gradient), kind, &location)?;
            if stop.as_array().is_some_and(|stops| stops.len() == 1) {
                // A gradient reference in a stop slot contributes exactly one stop.
                continue;
            }
            return Err(invalid(
                &location,
                "a gradient stop must reference one stop",
            ));
        }
        composite(stop, &location, GRADIENT_STOP, &[], types)?;
    }
    Ok(())
}

fn composite(
    value: &Value,
    path: &str,
    required: &[(&str, Kind)],
    optional: &[&str],
    types: &ReferenceKinds,
) -> Result<(), Error> {
    let fields = object(value, path, "expected a composite object")?;
    for (key, kind) in required {
        let location = join(path, key);
        let value = fields
            .get(*key)
            .ok_or_else(|| invalid(&location, "missing required field"))?;
        validate(*kind, value, &location, types)?;
    }
    for key in fields.keys() {
        if !optional.contains(&key.as_str()) && !required.iter().any(|(name, _)| name == key) {
            return Err(invalid(&join(path, key), "unexpected composite field"));
        }
    }
    if fields.get("inset").is_some_and(|value| !value.is_boolean()) {
        return Err(invalid(&join(path, "inset"), "expected a boolean"));
    }
    Ok(())
}

fn stroke_style(value: &Value, path: &str, types: &ReferenceKinds) -> Result<(), Error> {
    if let Some(style) = value.as_str() {
        return if matches!(
            style,
            "solid" | "dashed" | "dotted" | "double" | "groove" | "ridge" | "outset" | "inset"
        ) {
            Ok(())
        } else {
            Err(invalid(path, "unknown stroke style"))
        };
    }
    let fields = object(value, path, "expected a stroke style keyword or object")?;
    let dash = fields
        .get("dashArray")
        .and_then(Value::as_array)
        .ok_or_else(|| invalid(&join(path, "dashArray"), "expected an array"))?;
    if !matches!(
        fields.get("lineCap").and_then(Value::as_str),
        Some("butt" | "round" | "square")
    ) {
        return Err(invalid(
            &join(path, "lineCap"),
            "expected butt, round or square",
        ));
    }
    if fields.len() != 2 {
        return Err(invalid(path, "unexpected stroke style field"));
    }
    for (index, dimension) in dash.iter().enumerate() {
        validate(
            Kind::Dimension,
            dimension,
            &format!("{path}.dashArray[{index}]"),
            types,
        )?;
    }
    Ok(())
}

#[derive(PartialEq)]
pub(super) enum Projection {
    Number(Number),
    Text(String),
    Json,
}

impl Projection {
    pub(super) fn literal(self) -> Option<String> {
        match self {
            Self::Number(number) => Some(number.fret_literal()),
            Self::Text(text) => Some(text),
            Self::Json => None,
        }
    }
}

pub(super) fn uses_exponent(kind: Kind, value: &Value) -> bool {
    let number = match kind {
        Kind::Number | Kind::FontWeight => value.as_number(),
        Kind::Dimension | Kind::Duration => value.get("value").and_then(Value::as_number),
        _ => None,
    };
    number.is_some_and(|number| number.to_string().contains(['e', 'E']))
}

pub(super) fn project(kind: Kind, value: &Value, path: &str) -> Result<Projection, Error> {
    Ok(match kind {
        Kind::Color => Projection::Text(hex(rgba(value, path)?)),
        Kind::Dimension | Kind::Duration => {
            let (number, unit) = unit_value(kind, value, path)?;
            Projection::Text(format!("{}{unit}", number.fret_literal()))
        }
        Kind::FontFamily if value.is_string() => {
            Projection::Text(value.as_str().unwrap_or_default().to_owned())
        }
        Kind::FontFamily => {
            let names = families(value, path)?;
            let css = names
                .into_iter()
                .map(css_family)
                .collect::<Option<Vec<_>>>();
            css.filter(|names| !names.is_empty())
                .map_or(Projection::Json, |names| Projection::Text(names.join(", ")))
        }
        Kind::FontWeight => Projection::Number(weight(value, path)?),
        Kind::Number => Projection::Number(number(value, path)?.clone()),
        Kind::StrokeStyle | Kind::String if value.is_string() => {
            Projection::Text(value.as_str().unwrap_or_default().to_owned())
        }
        _ => Projection::Json,
    })
}

pub(super) fn number<'a>(value: &'a Value, path: &str) -> Result<&'a Number, Error> {
    value
        .as_number()
        .filter(|number| number.as_f64().is_some_and(f64::is_finite))
        .ok_or_else(|| invalid(path, "expected a finite number"))
}

fn interval(value: &Value, path: &str, label: &str) -> Result<f64, Error> {
    value
        .as_f64()
        .filter(|number| (0.0..=1.0).contains(number))
        .ok_or_else(|| invalid(path, format!("{label} must be between 0 and 1")))
}

fn unit_value<'a>(
    kind: Kind,
    value: &'a Value,
    path: &str,
) -> Result<(&'a Number, &'a str), Error> {
    let fields = object(value, path, "expected an object with value and unit")?;
    let unit = fields.get("unit").and_then(Value::as_str);
    let unit = match (kind, unit) {
        (Kind::Dimension, Some(unit @ ("px" | "rem")))
        | (Kind::Duration, Some(unit @ ("ms" | "s"))) => unit,
        (Kind::Dimension, _) => return Err(invalid(path, "dimension unit must be px or rem")),
        _ => return Err(invalid(path, "duration unit must be ms or s")),
    };
    let number = fields
        .get("value")
        .and_then(Value::as_number)
        .filter(|_| fields.len() == 2)
        .ok_or_else(|| invalid(path, "expected only a numeric value and a unit"))?;
    let magnitude = number
        .as_f64()
        .ok_or_else(|| invalid(path, "expected a finite value"))?;
    if kind == Kind::Dimension && !(magnitude as f32).is_finite()
        || unit == "s" && !(magnitude * 1000.0).is_finite()
    {
        return Err(invalid(
            path,
            "unit value is outside the .fret numeric range",
        ));
    }
    Ok((number, unit))
}

pub(super) fn weight(value: &Value, path: &str) -> Result<Number, Error> {
    if let Some(number) = value.as_number().filter(|number| {
        number
            .as_f64()
            .is_some_and(|weight| (1.0..=1000.0).contains(&weight))
    }) {
        return Ok(number.clone());
    }
    let weight = match value.as_str() {
        Some("thin" | "hairline") => 100,
        Some("extra-light" | "ultra-light") => 200,
        Some("light") => 300,
        Some("normal" | "regular" | "book") => 400,
        Some("medium") => 500,
        Some("semi-bold" | "demi-bold") => 600,
        Some("bold") => 700,
        Some("extra-bold" | "ultra-bold") => 800,
        Some("black" | "heavy") => 900,
        Some("extra-black" | "ultra-black") => 950,
        _ => {
            return Err(invalid(
                path,
                "expected a font weight from 1 to 1000 or a weight keyword",
            ));
        }
    };
    Ok(Number::from(weight))
}

fn families<'a>(value: &'a Value, path: &str) -> Result<Vec<&'a str>, Error> {
    let single = std::slice::from_ref(value);
    let names = value.as_array().map_or(single, Vec::as_slice);
    names
        .iter()
        .map(|name| {
            name.as_str()
                .filter(|name| !name.trim().is_empty())
                .ok_or_else(|| invalid(path, "expected a font name or an array of font names"))
        })
        .collect()
}

fn css_family(name: &str) -> Option<String> {
    if name.trim() == name && !name.contains(',') && !name.starts_with(['\'', '"']) {
        Some(name.to_owned())
    } else {
        ['"', '\'']
            .into_iter()
            .find(|&quote| !name.contains(quote))
            .map(|quote| format!("{quote}{name}{quote}"))
    }
}

pub(super) fn read_family(mut text: &str, array: bool, path: &str) -> Result<Value, Error> {
    let mut families = Vec::new();
    loop {
        text = text.trim_start();
        let (name, rest) = if let Some(quote @ ('"' | '\'')) = text.chars().next() {
            let (name, rest) = text[1..]
                .split_once(quote)
                .ok_or_else(|| invalid(path, "unterminated font family quote"))?;
            (name, rest.trim_start())
        } else {
            let end = text.find(',').unwrap_or(text.len());
            (text[..end].trim_end(), &text[end..])
        };
        if name.trim().is_empty() {
            return Err(invalid(path, "expected a font family name"));
        }
        families.push(Value::String(name.to_owned()));
        if rest.is_empty() {
            break;
        }
        text = rest
            .strip_prefix(',')
            .ok_or_else(|| invalid(path, "expected a comma after the font family"))?;
    }
    if array || families.len() > 1 {
        Ok(Value::Array(families))
    } else {
        families
            .pop()
            .ok_or_else(|| invalid(path, "expected a font family name"))
    }
}

pub(super) fn rgba(value: &Value, path: &str) -> Result<[u8; 4], Error> {
    let fields = object(value, path, "expected a structured color")?;
    let space = match fields.get("colorSpace").and_then(Value::as_str) {
        Some(space @ ("srgb" | "srgb-linear" | "display-p3" | "oklch")) => space,
        _ => {
            return Err(invalid(
                path,
                "expected the srgb, srgb-linear, display-p3, or oklch color space",
            ));
        }
    };
    if fields
        .keys()
        .any(|key| !matches!(key.as_str(), "colorSpace" | "components" | "alpha" | "hex"))
    {
        return Err(invalid(path, "unexpected color field"));
    }
    let components: &[Value; 3] = fields
        .get("components")
        .and_then(Value::as_array)
        .and_then(|components| components.as_slice().try_into().ok())
        .ok_or_else(|| invalid(path, "expected three color components"))?;
    let mut rgb = [0.0; 3];
    for (index, (channel, component)) in rgb.iter_mut().zip(components).enumerate() {
        if component.as_str() == Some("none") {
            continue;
        }
        *channel = match (space, index) {
            ("oklch", 1) => component
                .as_f64()
                .filter(|chroma| *chroma >= 0.0)
                .ok_or_else(|| invalid(path, "OKLCH chroma must be finite and nonnegative"))?,
            ("oklch", 2) => component
                .as_f64()
                .filter(|hue| (0.0..360.0).contains(hue))
                .ok_or_else(|| invalid(path, "OKLCH hue must be in [0, 360)"))?,
            _ => interval(component, path, "color component")?,
        };
    }
    let alpha = fields
        .get("alpha")
        .map(|alpha| interval(alpha, path, "alpha"))
        .transpose()?
        .unwrap_or(1.0);
    let fallback = fields
        .get("hex")
        .map(|value| {
            value
                .as_str()
                .filter(|hex| hex.len() == 7)
                .and_then(parse_hex)
                .ok_or_else(|| invalid(path, "hex fallback must be #rrggbb"))
        })
        .transpose()?;
    let oklch = if space == "oklch" {
        let [lightness, chroma, hue] = rgb;
        let hue = hue.to_radians();
        let linear = oklab_to_linear_srgb([lightness, chroma * hue.cos(), chroma * hue.sin()]);
        if linear
            .into_iter()
            .any(|channel| !(channel as f32).is_finite())
        {
            return Err(invalid(
                path,
                "OKLCH color is outside the .fret numeric range",
            ));
        }
        Some(linear)
    } else {
        None
    };
    let encode = |channel: f64| byte_channel(linear_to_srgb(channel.clamp(0.0, 1.0)));
    let [r, g, b] = match (space, fallback, oklch) {
        ("srgb", _, _) => rgb.map(byte_channel),
        (_, Some([r, g, b, _]), _) => [r, g, b],
        (_, None, Some(linear)) => linear.map(encode),
        ("srgb-linear", None, _) => rgb.map(encode),
        _ => {
            // Display P3 and sRGB share a D65 white point.
            let [r, g, b] = rgb.map(srgb_to_linear);
            [
                1.2249401763 * r - 0.2249401763 * g,
                -0.0420569547 * r + 1.0420569547 * g,
                -0.0196375546 * r - 0.0786360456 * g + 1.0982736001 * b,
            ]
            .map(encode)
        }
    };
    Ok([r, g, b, byte_channel(alpha)])
}

pub(super) fn read_color_expression(raw: &str, path: &str) -> Result<Option<Value>, Error> {
    let Some((name, args)) = raw
        .trim()
        .strip_suffix(')')
        .and_then(|raw| raw.split_once('('))
    else {
        return Ok(None);
    };
    let space = match name.trim_end() {
        "oklch" => "oklch",
        "display_p3" => "display-p3",
        "linear_rgba" => "srgb-linear",
        _ => return Ok(None),
    };
    let args = args.trim_end().trim_end_matches(',');
    let channels = args
        .split(',')
        .enumerate()
        .map(|(index, component)| {
            color_number(component.trim(), space == "oklch" && index == 2)
                .map(Value::Number)
                .ok_or_else(|| invalid(path, "color expressions require literal components"))
        })
        .collect::<Result<Vec<_>, _>>()?;
    let [first, second, third, alpha @ ..] = channels.as_slice() else {
        return Err(invalid(path, "expected three color components"));
    };
    if alpha.len() > 1 || name.trim_end() == "linear_rgba" && alpha.is_empty() {
        return Err(invalid(path, "invalid color alpha argument"));
    }
    let components = [first, second, third];
    let alpha = alpha.first();
    let mut result = json::obj([
        ("colorSpace", Value::from(space)),
        (
            "components",
            Value::Array(components.iter().map(|&value| value.clone()).collect()),
        ),
    ]);
    if let Some(alpha) = alpha {
        result
            .as_object_mut()
            .expect("color object")
            .insert("alpha".into(), alpha.clone());
    }
    rgba(&result, path)?;
    Ok(Some(result))
}

fn color_number(raw: &str, hue: bool) -> Option<Number> {
    let raw = raw.replace('_', "");
    if let Ok(number) = raw.parse::<Number>()
        && (!hue
            || number
                .as_f64()
                .is_some_and(|hue| (0.0..360.0).contains(&hue)))
    {
        return Some(number);
    }
    if hue {
        for (unit, scale) in [
            ("deg", 1.0),
            ("rad", 180.0 / std::f64::consts::PI),
            ("turn", 360.0),
        ] {
            if let Some(number) = raw.strip_suffix(unit) {
                return Number::from_f64((number.parse::<f64>().ok()? * scale).rem_euclid(360.0));
            }
        }
    }
    let number = raw.parse::<f64>().ok()?;
    Number::from_f64(if hue {
        number.rem_euclid(360.0)
    } else {
        number
    })
}

pub(super) fn linear_to_srgb(linear: f64) -> f64 {
    if linear <= 0.0031308 {
        linear * 12.92
    } else {
        1.055 * linear.powf(1.0 / 2.4) - 0.055
    }
}

fn srgb_to_linear(channel: f64) -> f64 {
    if channel <= 0.04045 {
        channel / 12.92
    } else {
        ((channel + 0.055) / 1.055).powf(2.4)
    }
}

pub(super) fn edited_color(rgba: [u8; 4], previous: [u8; 4], original: &Value) -> Value {
    if rgba == previous {
        return original.clone();
    }
    let Some(mut fields) = original
        .as_object()
        .filter(|fields| fields.contains_key("colorSpace"))
        .cloned()
    else {
        return color_json(rgba);
    };
    let space = fields["colorSpace"].as_str().unwrap_or_default();
    let [r, g, b, a] = rgba;
    if rgba[..3] != previous[..3] {
        if space == "oklch" {
            return color_json(rgba);
        }
        // For Display P3, the original components jointly determine the sRGB
        // channels. An edit to the projected color updates its sRGB fallback.
        if space != "display-p3"
            && let Some(components) = fields.get_mut("components").and_then(Value::as_array_mut)
        {
            let linear = original["colorSpace"] == "srgb-linear";
            for (index, component) in components.iter_mut().take(3).enumerate() {
                if rgba[index] != previous[index] {
                    let channel = f64::from(rgba[index]) / 255.0;
                    *component = Value::from(if linear {
                        srgb_to_linear(channel)
                    } else {
                        channel
                    });
                }
            }
        }
        fields.insert("hex".into(), Value::from(hex([r, g, b, 255])));
    }
    if a != previous[3] {
        fields.insert("alpha".into(), Value::from(f64::from(a) / 255.0));
    }
    Value::Object(fields)
}

pub(super) fn parse_hex(hex: &str) -> Option<[u8; 4]> {
    let digits = hex.strip_prefix('#')?;
    if !digits.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return None;
    }
    let value = u32::from_str_radix(digits, 16).ok()?;
    Some(match digits.len() {
        6 => (value << 8 | 0xff).to_be_bytes(),
        8 => value.to_be_bytes(),
        _ => return None,
    })
}

pub(super) fn byte_channel(component: f64) -> u8 {
    (component * 255.0).round() as u8
}

pub(super) fn color_json([r, g, b, a]: [u8; 4]) -> Value {
    let components = [r, g, b]
        .into_iter()
        .map(|channel| Value::from(f64::from(channel) / 255.0))
        .collect::<Vec<_>>();
    let fallback = hex([r, g, b, 255]);
    let mut fields = Object::new();
    fields.insert("colorSpace".into(), Value::from("srgb"));
    fields.insert("components".into(), Value::Array(components));
    fields.insert("hex".into(), Value::from(fallback));
    if a != 255 {
        fields.insert("alpha".into(), Value::from(f64::from(a) / 255.0));
    }
    Value::Object(fields)
}
