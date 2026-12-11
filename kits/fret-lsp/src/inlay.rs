use fret_syntax::{
    SyntaxKind as K, SyntaxNode,
    ast::{self, AstNode, BindingMode, Expr},
};
use fret_tooling::{ByteSpan, Source, semantic::DocumentIndex};
use tower_lsp_server::ls_types::{InlayHint, InlayHintTooltip};

use crate::{
    positions::range,
    syntax::{bytes, path, spelling},
};

const MAX_COUNTER_BYTES: usize = 64;

#[derive(Debug)]
struct Property {
    name: String,
    value: Expr,
}

impl Property {
    fn number(&self) -> Option<f64> {
        literal_number(&self.value)
    }

    fn string(&self) -> Option<String> {
        string_literal(&self.value)
    }

    fn is_variant(&self, name: &str) -> bool {
        matches!(&self.value, Expr::DotEnum(value) if value.member().is_some_and(|token| token.text() == name))
    }

    fn is_null(&self) -> bool {
        matches!(&self.value, Expr::Literal(value) if value.value().is_some_and(|token| token.text() == "null"))
    }

    fn visible_color(&self) -> Option<bool> {
        let Expr::Literal(value) = &self.value else {
            return None;
        };
        let token = value.value().filter(|token| token.kind() == K::Color)?;
        Some(match token.text().len() {
            5 => !token.text().ends_with('0'),
            9 => !token.text().ends_with("00"),
            _ => true,
        })
    }
}

pub(crate) fn hints(index: &DocumentIndex, source: &Source, visible: ByteSpan) -> Vec<InlayHint> {
    if index.parse().revision() != Some("1")
        || !index.parse().is_ok()
        || visible.start >= visible.end
    {
        return Vec::new();
    }
    let mut hints = Vec::new();
    let mut pending = vec![index.parse().root()];
    while let Some(owner) = pending.pop() {
        let span = bytes(owner.range());
        if span.end < visible.start || span.start >= visible.end {
            continue;
        }
        pending.extend(owner.children());
        let (tag, properties) = if let Some(node) = ast::Node::cast(owner.clone()) {
            let tag = node.name().map(|name| path(&name));
            let properties = node_properties(&node, tag.as_deref() == Some("text"));
            (tag, properties)
        } else if matches!(
            owner.kind(),
            K::SkinBody | K::SkinLeafBody | K::ModPartBody | K::WhenBlock
        ) {
            (None, skin_properties(&owner))
        } else {
            continue;
        };
        for property in &properties {
            let anchor = spelling(property.value.syntax()).1.end;
            if anchor < visible.start || anchor >= visible.end {
                continue;
            }
            let Some((label, detail)) = cost(tag.as_deref(), property, &properties) else {
                continue;
            };
            let Some(position) = range(
                source,
                ByteSpan {
                    start: anchor,
                    end: anchor,
                },
            ) else {
                continue;
            };
            hints.push(InlayHint {
                position: position.start,
                label: label.to_owned().into(),
                kind: None,
                text_edits: None,
                tooltip: Some(InlayHintTooltip::String(detail.to_owned())),
                padding_left: Some(true),
                padding_right: None,
                data: None,
            });
        }
    }
    hints.sort_by_key(|hint| (hint.position.line, hint.position.character));
    hints
}

fn node_properties(node: &ast::Node, text: bool) -> Vec<Property> {
    node.actuals()
        .iter()
        .flat_map(ast::Actuals::arguments)
        .enumerate()
        .filter_map(|(position, actual)| {
            if let Some(binding) = actual.binding() {
                if binding.mode() != Some(BindingMode::Read) {
                    return None;
                }
                return Some(Property {
                    name: actual.key()?.identifier()?.text().to_owned(),
                    value: binding.expression()?,
                });
            }
            (text && position == 0).then_some(())?;
            Some(Property {
                name: "value".into(),
                value: actual.expression()?,
            })
        })
        .collect()
}

fn skin_properties(owner: &SyntaxNode) -> Vec<Property> {
    ast::children::<ast::Property>(owner)
        .filter_map(|property| {
            Some(Property {
                name: property.key()?.identifier()?.text().to_owned(),
                value: property.value()?,
            })
        })
        .collect()
}

fn literal_number(expr: &Expr) -> Option<f64> {
    match expr {
        Expr::Prefix(prefix) if prefix.operator()?.kind() == K::Minus => {
            return Some(-literal_number(&prefix.operand()?)?);
        }
        Expr::Group(group) => return literal_number(&group.expression()?),
        Expr::Literal(_) => {}
        _ => return None,
    }
    let Expr::Literal(value) = expr else {
        return None;
    };
    let token = value
        .value()
        .filter(|token| token.kind() == K::NumCandidate)?;
    let text = token.text();
    let (text, scale) = text.strip_suffix('%').map_or_else(
        || {
            (
                text.trim_end_matches(|character: char| character.is_ascii_alphabetic()),
                1.0,
            )
        },
        |number| (number, 0.01),
    );
    let number = text.replace('_', "").parse::<f64>().ok()? * scale;
    number.is_finite().then_some(number)
}

fn string_literal(value: &Expr) -> Option<String> {
    let Expr::Literal(value) = value else {
        return None;
    };
    let token = value.value()?;
    fret_syntax::decode_string_literal(token.text())
}

type Hint = (&'static str, &'static str);

fn cost(tag: Option<&str>, property: &Property, properties: &[Property]) -> Option<Hint> {
    if property.is_null() {
        return None;
    }
    match property.name.as_str() {
        "isolation" if !property.is_variant("auto") => {
            if property.is_variant("isolate") {
                Some((
                    "⚠ offscreen isolation",
                    "An explicit isolated layer reserves an offscreen surface when painted.",
                ))
            } else {
                Some((
                    "⚠ possible offscreen isolation",
                    "A resolved .isolate value requests an offscreen surface.",
                ))
            }
        }
        "blend_mode" if !property.is_variant("normal") => {
            if matches!(property.value, Expr::DotEnum(_)) {
                Some((
                    "⚠ offscreen isolation",
                    "Non-default blending requires an isolated paint group.",
                ))
            } else {
                Some((
                    "⚠ possible offscreen isolation",
                    "The resolved blend mode can require an isolated paint group.",
                ))
            }
        }
        "opacity" if property.number().is_none_or(|value| value < 1.0) => Some((
            "⚠ group opacity may isolate",
            "Opacity below one requires an offscreen layer when painted descendants or overlays overlap.",
        )),
        "backdrop_blur" => match property.number() {
            Some(value) if value <= 0.0 => None,
            Some(_) => Some((
                "⚠ backdrop-blur capture",
                "A positive backdrop radius requires a scene capture and filter pass.",
            )),
            None => Some((
                "⚠ backdrop-blur may capture",
                "A positive resolved radius requires a scene capture and filter pass.",
            )),
        },
        "bg" if property.visible_color() == Some(true)
            && tag.is_none_or(|tag| {
                matches!(
                    tag,
                    "row" | "col" | "flow" | "stack" | "grid" | "frame" | "text"
                )
            })
            && !properties
                .iter()
                .any(|prop| quad_cost(prop).is_some() || compositing_or_transform(prop)) =>
        {
            Some((
                "✓ fs_simple candidate",
                "A visible flat background with zero border widths, square corners and no decoration is eligible for fs_simple. Actual cascade, transforms and paint geometry determine the pipeline.",
            ))
        }
        "font_numeric" if property.is_variant("tabular") => tabular_hint(tag, properties),
        _ => quad_cost(property),
    }
}

fn quad_cost(property: &Property) -> Option<Hint> {
    if property.is_null() {
        return None;
    }
    let key = property.name.as_str();
    let positive = || property.number().is_none_or(|value| value > 0.0);
    let border = || match &property.value {
        Expr::Record(record) => record
            .fields()
            .find(|field| {
                field
                    .key()
                    .and_then(|key| key.identifier())
                    .is_some_and(|key| key.text() == "width")
            })
            .and_then(|field| literal_number(&field.value()?))
            .is_none_or(|width| width > 0.0),
        _ => true,
    };
    if (key == "radius"
        || key.starts_with("radius_")
        || (key.starts_with("border_") && key.ends_with("_width")))
        && positive()
        || matches!(
            key,
            "border" | "border_start" | "border_end" | "border_top" | "border_bottom"
        ) && border()
    {
        return Some((
            "⚠ fs_main if contour visible",
            "Positive resolved border widths or corner radii require the full quad shader for painted quads.",
        ));
    }
    match key {
        "border_style" if !property.is_variant("solid") => Some((
            "⚠ fs_main border",
            "Dashed borders require quad decoration.",
        )),
        "bg_image" | "box_shadow"
            if !property.is_variant("none")
                && !matches!(&property.value, Expr::List(list) if list.items().next().is_none()) =>
        {
            Some((
                "⚠ fs_main decoration",
                "A non-empty gradient or shadow list requires the full quad shader.",
            ))
        }
        "outline" if border() => Some((
            "⚠ fs_main if ring visible",
            "A visible focus ring with positive width requires quad decoration.",
        )),
        _ => None,
    }
}

fn compositing_or_transform(property: &Property) -> bool {
    if property.is_null() {
        return false;
    }
    match property.name.as_str() {
        "isolation" => !property.is_variant("auto"),
        "blend_mode" => !property.is_variant("normal"),
        "backdrop_blur" => property.number().is_none_or(|radius| radius > 0.0),
        "opacity" => property.number() != Some(1.0),
        "scale" | "scale_x" | "scale_y" => property.number() != Some(1.0),
        "x" | "y" | "rotate" => property.number() != Some(0.0),
        "transform" => true,
        _ => false,
    }
}

fn tabular_hint(tag: Option<&str>, properties: &[Property]) -> Option<Hint> {
    if properties.iter().any(|prop| match prop.name.as_str() {
        "text_align" => !prop.is_variant("start"),
        "direction" => !prop.is_variant("ltr") && !prop.is_variant("auto"),
        "letter_spacing" => prop.number() != Some(0.0),
        "text_outline" | "text_shadow" | "text_style" => !prop.is_null(),
        "font_family" | "lang" => prop
            .string()
            .is_some_and(|text| text.len() > MAX_COUNTER_BYTES),
        _ => false,
    }) {
        return None;
    }
    if tag.is_some_and(|tag| tag != "text") {
        return None;
    }
    let value = properties
        .iter()
        .find(|prop| prop.name == "value")
        .map(|prop| &prop.value);
    match value.and_then(string_literal) {
        Some(text) if numeric_ascii(&text) => Some((
            "✓ tabular-ascii fastpath candidate",
            "This counter fits the numeric ASCII repertoire. The font probe, resolved text style and available line width determine fast-path eligibility.",
        )),
        Some(_) => None,
        None => Some((
            "tabular-ascii if numeric",
            "Tabular digits can use the fast path for short ASCII counters. Content, font probe, resolved text style and available line width must qualify.",
        )),
    }
}

fn numeric_ascii(text: &str) -> bool {
    if text.is_empty() || text.len() > MAX_COUNTER_BYTES || text.trim() != text {
        return false;
    }
    let mut digit = false;
    let mut suffix = 0;
    let mut space = false;
    for byte in text.bytes() {
        match byte {
            b'a'..=b'z' | b'A'..=b'Z' => suffix += 1,
            b' ' if suffix == 0 && !space => (),
            b'0'..=b'9' | b'.' | b'-' | b'+' | b':' | b'%' | b'/' if suffix == 0 => {
                digit |= byte.is_ascii_digit()
            }
            _ => return false,
        }
        space = byte == b' ';
    }
    digit && suffix <= 4
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn numeric_repertoire_matches_counter_constraints() {
        for text in ["123", "-1.25 ms", "12:34", "99%", "1/2"] {
            assert!(numeric_ascii(text), "{text}");
        }
        for text in [
            "",
            "123 ",
            "123  ms",
            "12 units",
            "123ms4",
            "数字123",
            "abc",
            "1\n2",
        ] {
            assert!(!numeric_ascii(text), "{text}");
        }
    }

    #[test]
    fn styles_and_dynamic_costs_are_advisory() {
        let text = "@fret(1)\ntokens Palette { blur: Length = 4dp }\nskin Panel { backdrop_blur: $Palette.blur; isolation: .auto; when .hover { opacity: 0.5 } }\nexport component Main() { text(\"12\", font_numeric: .tabular, text_align: .center) }\n";
        let source = Source::new("panel.fret", text);
        let index = DocumentIndex::new(source.uri(), text);
        let hints = hints(
            &index,
            &source,
            ByteSpan {
                start: 0,
                end: text.len(),
            },
        );
        let labels: Vec<_> = hints
            .iter()
            .filter_map(|hint| match &hint.label {
                tower_lsp_server::ls_types::InlayHintLabel::String(text) => Some(text.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(
            labels,
            ["⚠ backdrop-blur may capture", "⚠ group opacity may isolate"]
        );
    }
}
