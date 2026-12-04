use std::fmt::Write;
use std::sync::Arc;

use fret_core::layout::{Length, SafeEdge};
use fret_data::{BlueprintEntry, BlueprintNode, PropExpr, SourceSpan, UiValue, ValueKind};

use super::{PatchError, valid_name};

pub(super) fn node(
    node: &mut BlueprintNode,
    output: &mut String,
    file_id: u32,
    indent: &str,
    newline: &str,
    depth: usize,
) -> Result<(), PatchError> {
    if depth > 128 {
        return Err(PatchError::Unsupported(
            "patch node is nested too deeply".to_owned(),
        ));
    }
    node.span = SourceSpan {
        file_id,
        ..SourceSpan::default()
    };
    if node.exported {
        output.push_str("export ");
    }
    output.push_str(&identifier(&node.tag));

    let mut position = 0;
    let tag = node.tag.as_str();
    for entry in Arc::make_mut(&mut node.entries) {
        entry.span = node.span;
        self::entry(output, tag, position, entry)?;
        position += usize::from(entry.name.is_none());
    }

    if node.has_block || !node.children.is_empty() {
        node.has_block = true;
        output.push_str(" {");
        let child_indent = format!("{indent}    ");
        for child in &mut node.children {
            output.push_str(newline);
            output.push_str(&child_indent);
            self::node(child, output, file_id, &child_indent, newline, depth + 1)?;
        }
        if !node.children.is_empty() {
            output.push_str(newline);
            output.push_str(indent);
        }
        output.push('}');
    }
    Ok(())
}

pub(super) fn entry(
    output: &mut String,
    tag: &str,
    position: usize,
    entry: &mut BlueprintEntry,
) -> Result<(), PatchError> {
    output.push(' ');
    if let Some(name) = &entry.name {
        output.push_str(&identifier(name));
        output.push('=');
    }
    let atom = value(tag, position, entry)?;
    output.push_str(&annotation(entry.annotation.as_deref()));
    output.push_str(&atom);
    Ok(())
}

pub(super) fn identifier(text: &str) -> String {
    let starts_with_name = |ch: char| ch.is_ascii_alphabetic() || matches!(ch, '_' | '.' | '@');
    if !matches!(text, "true" | "false" | "null" | "inf" | "-inf" | "nan")
        && text.starts_with(starts_with_name)
        && !text
            .strip_prefix('.')
            .is_some_and(|tail| tail.starts_with(|ch: char| ch.is_ascii_digit()))
        && text
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"_-.@:$".contains(&byte))
    {
        text.to_owned()
    } else {
        quoted(text)
    }
}

pub(super) fn annotation(name: Option<&str>) -> String {
    name.map_or_else(String::new, |name| format!("({})", identifier(name)))
}

pub(super) fn value(
    tag: &str,
    position: usize,
    entry: &mut BlueprintEntry,
) -> Result<String, PatchError> {
    let requested = entry.annotation.as_deref();
    let (atom, implicit) = match &entry.value {
        PropExpr::Literal(value) => literal(value, requested, is_name(tag, position, entry))?,
        PropExpr::Expression(text)
            if matches!(
                text.as_str(),
                "$self.width"
                    | "$self.height"
                    | "$self.content-width"
                    | "$self.content-height"
                    | "--available-width"
                    | "--available-height"
            ) =>
        {
            (text.to_string(), None)
        }
        PropExpr::Expression(text) | PropExpr::NativeExpression(text) | PropExpr::Binding(text) => {
            (quoted(text), None)
        }
        PropExpr::Asset(asset) => (quoted(asset.as_str()), None),
        PropExpr::Localize(key) => (quoted(key), Some("t")),
        PropExpr::Token(token) if token.strip_prefix('$').is_some_and(valid_name) => {
            (token.to_string(), None)
        }
        PropExpr::Token(token) => {
            return Err(PatchError::Unsupported(format!(
                "invalid token reference `{token}`"
            )));
        }
    };
    if let Some(implicit) = implicit {
        if requested.is_some_and(|requested| requested != implicit) {
            return Err(PatchError::Unsupported(format!(
                "incompatible annotation for `{atom}`"
            )));
        }
        entry.annotation = Some(implicit.into());
    }
    Ok(atom)
}

fn is_name(tag: &str, position: usize, entry: &BlueprintEntry) -> bool {
    match entry.name.as_deref() {
        Some("item" | "key") if tag == "for" => true,
        Some(_) => false,
        None => {
            tag == "extern"
                || position == 0
                    && matches!(
                        tag,
                        "action"
                            | "computed"
                            | "consume"
                            | "keyframes"
                            | "layer"
                            | "on"
                            | "param"
                            | "provide"
                            | "set"
                            | "slot"
                            | "state"
                            | "style"
                            | "template"
                            | "use"
                    )
        }
    }
}

fn literal(
    value: &UiValue,
    annotation: Option<&str>,
    is_name: bool,
) -> Result<(String, Option<&'static str>), PatchError> {
    Ok(match value {
        UiValue::Null => ("#null".to_owned(), None),
        UiValue::Bool(value) => (if *value { "#true" } else { "#false" }.to_owned(), None),
        UiValue::I64(value) => (value.to_string(), None),
        UiValue::U64(value) => (value.to_string(), None),
        UiValue::F64(value) => (
            number(if annotation == Some("s") {
                *value / 1000.0
            } else {
                *value
            })?,
            None,
        ),
        UiValue::Str(value) if annotation == Some("x") => {
            let multiplier = value
                .strip_suffix('x')
                .and_then(|text| text.parse().ok())
                .ok_or_else(|| PatchError::Unsupported("invalid multiplier literal".to_owned()))?;
            (number(multiplier)?, None)
        }
        UiValue::Str(value) => {
            let force_string = !is_name && annotation.is_none() && needs_string_annotation(value);
            (quoted(value), force_string.then_some("string"))
        }
        UiValue::Length(length) => length_value(*length, annotation)?,
        UiValue::Color(color) => {
            let channels = color.to_array();
            if !channels.iter().all(|channel| (0.0..=1.0).contains(channel)) {
                return Err(PatchError::Unsupported(
                    "color is outside the authored sRGB range".to_owned(),
                ));
            }
            let [r, g, b, a] = channels.map(f64::from);
            let rgb = |linear: f64| {
                let srgb = if linear <= 0.0031308 {
                    12.92 * linear
                } else {
                    1.055 * linear.powf(1.0 / 2.4) - 0.055
                };
                (srgb * 255.0).round() as u8
            };
            let (r, g, b, a) = (rgb(r), rgb(g), rgb(b), (a * 255.0).round() as u8);
            let hex = if a == 255 {
                format!("#{r:02x}{g:02x}{b:02x}")
            } else {
                format!("#{r:02x}{g:02x}{b:02x}{a:02x}")
            };
            (quoted(&hex), Some("color"))
        }
        _ => {
            return Err(PatchError::Unsupported(format!(
                "{:?} has no equivalent authored KDL literal",
                ValueKind::from(value)
            )));
        }
    })
}

fn length_value(
    length: Length,
    annotation: Option<&str>,
) -> Result<(String, Option<&'static str>), PatchError> {
    let (value, unit) = match length {
        Length::Px(value) => (value, "px"),
        Length::Percent(value) => (value, if annotation == Some("%") { "%" } else { "pct" }),
        Length::Vw(value) => (value, "vw"),
        Length::Vh(value) => (value, "vh"),
        Length::Vmin(value) => (value, "vmin"),
        Length::Vmax(value) => (value, "vmax"),
        Length::Rem(value) => (value, "rem"),
        Length::SafeInset(edge, offset) if offset.is_finite() => {
            let edge = match edge {
                SafeEdge::Top => "top",
                SafeEdge::Right => "right",
                SafeEdge::Bottom => "bottom",
                SafeEdge::Left => "left",
                SafeEdge::InlineStart => "start",
                SafeEdge::InlineEnd => "end",
            };
            return Ok((quoted(&format!("safe-{edge}{offset:+}")), None));
        }
        _ => {
            return Err(PatchError::Unsupported(
                "length has no equivalent authored KDL literal".to_owned(),
            ));
        }
    };
    Ok((number(f64::from(value))?, Some(unit)))
}

fn number(value: f64) -> Result<String, PatchError> {
    if !value.is_finite() {
        return Err(PatchError::Unsupported(
            "non-finite numeric value".to_owned(),
        ));
    }
    let mut text = format!("{value:?}");
    if !text.contains(['.', 'e', 'E']) {
        text.push_str(".0");
    }
    Ok(text)
}

fn needs_string_annotation(text: &str) -> bool {
    if text.starts_with('#') || text.contains(['{', '}']) || text.starts_with("safe-") {
        return true;
    }
    let numeric = |ch: char| ch.is_ascii_digit() || matches!(ch, '+' | '-' | '.' | 'e' | 'E');
    let prefix = text.trim_start_matches(numeric);
    text[..text.len() - prefix.len()]
        .bytes()
        .any(|byte| byte.is_ascii_digit())
        && matches!(
            prefix,
            "px" | "%" | "vw" | "vh" | "vmin" | "vmax" | "rem" | "ms" | "s"
        )
}

fn quoted(text: &str) -> String {
    let mut result = String::from("\"");
    for ch in text.chars() {
        match ch {
            '"' => result.push_str("\\\""),
            '\\' => result.push_str("\\\\"),
            '\n' => result.push_str("\\n"),
            '\r' => result.push_str("\\r"),
            '\t' => result.push_str("\\t"),
            ch if ch.is_control()
                || matches!(ch, '\u{200e}'..='\u{200f}' | '\u{2028}'..='\u{202e}' | '\u{2066}'..='\u{2069}' | '\u{feff}') =>
            {
                let _ = write!(result, "\\u{{{:x}}}", u32::from(ch));
            }
            ch => result.push(ch),
        }
    }
    result.push('"');
    result
}
