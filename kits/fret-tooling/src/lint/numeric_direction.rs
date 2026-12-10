use fret_data::{
    BlueprintEntry, ValueKind,
    schema::{Type, TypeGraph},
};
use fret_syntax::{
    SyntaxElement, SyntaxKind as K, decode_cooked_string_body, decode_string_literal,
};

use super::expressions::{operands, parse_entry_expr, ungroup};

pub(super) fn machine_readout(entry: &BlueprintEntry, types: &TypeGraph) -> bool {
    if let Some(text) = entry.as_str() {
        return fixed_order(text);
    }
    formatted_readout(entry, types).is_some_and(|text| fixed_order(&text))
}

fn formatted_readout(entry: &BlueprintEntry, types: &TypeGraph) -> Option<String> {
    let (expr, _) = parse_entry_expr(entry)?;
    let expr = ungroup(&expr)?;
    if expr.kind() == K::LiteralExpr {
        return decode_string_literal(expr.text().trim());
    }
    if expr.kind() != K::FmtString {
        return None;
    }
    let mut shape = String::new();
    for segment in expr.children_with_tokens() {
        match segment {
            SyntaxElement::Node(interpolation) if interpolation.kind() == K::Interpolation => {
                let value = operands(&interpolation).next()?;
                let ty = types.expr_type_at(entry.span, value.range())?;
                if !matches!(
                    types.get_type(ty),
                    Some(Type::Scalar(
                        _,
                        ValueKind::I64 | ValueKind::U64 | ValueKind::F64
                    ))
                ) {
                    return None;
                }
                shape.push('0');
            }
            SyntaxElement::Token(token) if token.kind() == K::FmtText => {
                shape.push_str(token.text());
            }
            SyntaxElement::Token(token) if token.kind() == K::FmtEscape => match token.text() {
                "{{" => shape.push('{'),
                "}}" => shape.push('}'),
                escape => shape.push_str(&decode_cooked_string_body(escape)?),
            },
            _ => {}
        }
    }
    Some(shape)
}

fn fixed_order(text: &str) -> bool {
    let text = text.trim();
    if let Some((left, right)) = text.split_once('/')
        && decimal(left.trim_end())
        && (decimal(right.trim_start()) || number_with_unit(right.trim_start()))
    {
        return true;
    }
    if let Some(angle) = text.strip_suffix('°') {
        let angle = angle.trim_end();
        if decimal(angle)
            || angle
                .split_once(char::is_whitespace)
                .is_some_and(|(bearing, number)| {
                    matches!(bearing, "N" | "NE" | "E" | "SE" | "S" | "SW" | "W" | "NW")
                        && decimal(number.trim_start())
                })
        {
            return true;
        }
    }
    if text.starts_with(['+', '-', '−']) && number_with_unit(text) {
        return true;
    }
    coordinates(text)
}

fn decimal(text: &str) -> bool {
    let text = text.strip_prefix(['+', '-', '−']).unwrap_or(text);
    let digits = |part: &str| !part.is_empty() && part.bytes().all(|byte| byte.is_ascii_digit());
    text.split_once('.').map_or_else(
        || digits(text),
        |(whole, fraction)| digits(whole) && digits(fraction),
    )
}

fn number_with_unit(text: &str) -> bool {
    text.split_once(char::is_whitespace)
        .is_some_and(|(number, unit)| {
            matches!(
                unit.trim_start(),
                "EV" | "dB"
                    | "dBm"
                    | "ms"
                    | "s"
                    | "Hz"
                    | "kHz"
                    | "MHz"
                    | "px"
                    | "m"
                    | "km"
                    | "V"
                    | "A"
                    | "W"
                    | "K"
                    | "°C"
                    | "°F"
                    | "%"
            ) && decimal(number)
        })
}

fn coordinates(text: &str) -> bool {
    let wrapped = text
        .strip_prefix('(')
        .and_then(|text| text.strip_suffix(')'));
    if let Some((first, second)) = wrapped.unwrap_or(text).split_once(',')
        && (wrapped.is_some() || second.starts_with(char::is_whitespace))
        && decimal(first.trim())
        && decimal(second.trim())
    {
        return true;
    }
    let mut fields = text.split('·').map(str::trim);
    let (Some(first), Some(second)) = (fields.next().and_then(axis), fields.next().and_then(axis))
    else {
        return false;
    };
    first != second
        && fields.next().is_none_or(|zoom| {
            zoom.strip_suffix('×').is_some_and(decimal) && fields.next().is_none()
        })
}

fn axis(field: &str) -> Option<bool> {
    let (label, number) = field.split_once(char::is_whitespace)?;
    if !decimal(number.trim_start()) {
        return None;
    }
    match label {
        "E" | "W" => Some(true),
        "N" | "S" => Some(false),
        _ => None,
    }
}
