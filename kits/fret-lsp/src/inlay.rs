use fret_data::schema::canonical_property;
use fret_syntax::{
    SyntaxKind as K, SyntaxNode,
    ast::{AstNode, Expr},
};
use fret_tooling::{ByteSpan, Source, semantic::DocumentIndex};
use tower_lsp_server::ls_types::{InlayHint, InlayHintTooltip};

use crate::{
    positions::range,
    syntax::{bytes, child, name, spelling, tokens},
};

const MAX_COUNTER_BYTES: usize = 64;

#[derive(Debug)]
struct Property {
    name: String,
    value: SyntaxNode,
}

impl Property {
    fn number(&self) -> Option<f64> {
        literal_number(&self.value)
    }

    fn string(&self) -> Option<String> {
        string_literal(&self.value)
    }

    fn boolean(&self) -> Option<bool> {
        if self.value.kind() != K::LiteralExpr {
            return None;
        }
        match tokens(&self.value).next()?.text() {
            "true" => Some(true),
            "false" => Some(false),
            _ => None,
        }
    }

    fn is_null(&self) -> bool {
        self.value.kind() == K::LiteralExpr
            && tokens(&self.value).any(|token| token.text() == "null")
    }

    fn visible_color(&self) -> Option<bool> {
        let token = tokens(&self.value).find(|token| token.kind() == K::Color)?;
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
        if !matches!(
            owner.kind(),
            K::Node | K::RootBlock | K::SharedStyle | K::InlineStyle | K::NestedStyle
        ) {
            continue;
        }
        let tag = name(&owner).unwrap_or_default();
        let properties = properties(&owner, &tag);
        for property in &properties {
            let anchor = spelling(&property.value).1.end;
            if anchor < visible.start || anchor >= visible.end {
                continue;
            }
            let Some((label, detail)) = cost(&owner, &tag, property, &properties) else {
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

fn properties(owner: &SyntaxNode, tag: &str) -> Vec<Property> {
    owner
        .children()
        .filter(|node| node.kind() == K::Property)
        .filter_map(|node| {
            let key = child(&node, K::SurfaceKey)?;
            let binding = child(&node, K::Binding)?;
            Some(Property {
                name: canonical_property(tag, spelling(&key).0).to_owned(),
                value: expression(&binding)?,
            })
        })
        .collect()
}

fn expression(node: &SyntaxNode) -> Option<SyntaxNode> {
    node.children()
        .find(|child| Expr::cast(child.clone()).is_some())
}

fn literal_number(node: &SyntaxNode) -> Option<f64> {
    match node.kind() {
        K::PrefixExpr if tokens(node).next()?.kind() == K::Minus => {
            return Some(-literal_number(&expression(node)?)?);
        }
        K::ParenExpr => return literal_number(&expression(node)?),
        K::LiteralExpr => {}
        _ => return None,
    }
    let token = tokens(node).find(|token| token.kind() == K::NumCandidate)?;
    let text = token.text();
    let text = text.strip_suffix("px").unwrap_or(text);
    let number = text.replace('_', "").parse::<f64>().ok()?;
    number.is_finite().then_some(number)
}

fn string_literal(node: &SyntaxNode) -> Option<String> {
    if node.kind() != K::LiteralExpr {
        return None;
    }
    let token = tokens(node).next()?;
    fret_syntax::decode_string_literal(token.text())
}

type Hint = (&'static str, &'static str);

fn cost(
    owner: &SyntaxNode,
    tag: &str,
    property: &Property,
    properties: &[Property],
) -> Option<Hint> {
    if property.is_null() {
        return None;
    }
    match property.name.as_str() {
        "isolate-layer" => match property.boolean() {
            Some(false) => None,
            Some(true) => Some((
                "⚠ offscreen isolation",
                "An explicit isolated layer reserves an offscreen surface when painted.",
            )),
            None => Some((
                "⚠ possible offscreen isolation",
                "A true isolate-layer value requests an offscreen surface.",
            )),
        },
        "blend-mode" | "filter" => {
            let neutral = if property.name == "blend-mode" {
                "src-over"
            } else {
                "none"
            };
            match property.string().as_deref() {
                Some(value) if value == neutral => None,
                Some(_) => Some((
                    "⚠ offscreen isolation",
                    "Non-default blending and color filters require an isolated paint group.",
                )),
                None => Some((
                    "⚠ possible offscreen isolation",
                    "The resolved blend mode or filter can require an isolated paint group.",
                )),
            }
        }
        "opacity" if property.number().is_none_or(|value| value < 1.0) => Some((
            "⚠ group opacity may isolate",
            "Opacity below one requires an offscreen layer when painted descendants or overlays overlap.",
        )),
        "backdrop-blur" => match property.number() {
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
        "background"
            if property.visible_color() != Some(false)
                && (owner.kind() != K::Node
                    || matches!(tag, "box" | "row" | "col" | "stack" | "grid" | "text"))
                && !properties
                    .iter()
                    .any(|prop| quad_cost(prop).is_some() || compositing_or_transform(prop)) =>
        {
            Some((
                "✓ fs_simple candidate",
                "A visible flat background with zero border widths, square corners and no decoration is eligible for fs_simple. Actual cascade, transforms and paint geometry determine the pipeline.",
            ))
        }
        "font-variant-numeric" if property.string().as_deref() == Some("tabular") => {
            tabular_hint(owner, tag, properties)
        }
        _ => quad_cost(property),
    }
}

fn quad_cost(property: &Property) -> Option<Hint> {
    if property.is_null() {
        return None;
    }
    let key = property.name.as_str();
    let positive = || property.number().is_none_or(|value| value > 0.0);
    let non_neutral = |neutral| property.string().as_deref() != Some(neutral);
    if (key == "radius"
        || key.starts_with("radius-")
        || key == "border-width"
        || (key.starts_with("border-") && key.ends_with("-width")))
        && positive()
    {
        return Some((
            "⚠ fs_main if contour visible",
            "Positive resolved border widths or corner radii require the full quad shader for painted quads.",
        ));
    }
    match key {
        "border-style" if non_neutral("solid") => Some((
            "⚠ fs_main border",
            "Dashed borders require quad decoration.",
        )),
        "background-clip" if non_neutral("border-box") => Some((
            "⚠ fs_main clip",
            "Padding-box clipping requires quad decoration.",
        )),
        "gradient" | "box-shadow" if non_neutral("none") => Some((
            "⚠ fs_main decoration",
            "A non-empty gradient or shadow list requires the full quad shader.",
        )),
        "ring-width" if positive() => Some((
            "⚠ fs_main if ring visible",
            "A visible focus ring with positive width requires quad decoration.",
        )),
        "gradient-start" | "gradient-end" => Some((
            "⚠ fs_main gradient",
            "A gradient with stops requires the full quad shader.",
        )),
        key if (key.starts_with("shadow-") || key.starts_with("inset-shadow-"))
            && property.number() != Some(0.0)
            && property.visible_color() != Some(false) =>
        {
            Some((
                "⚠ fs_main if shadow visible",
                "A visible shadow requires the full quad shader.",
            ))
        }
        _ => None,
    }
}

fn compositing_or_transform(property: &Property) -> bool {
    if property.is_null() {
        return false;
    }
    match property.name.as_str() {
        "isolate-layer" => property.boolean() != Some(false),
        "blend-mode" => property.string().as_deref() != Some("src-over"),
        "filter" => property.string().as_deref() != Some("none"),
        "backdrop-blur" => property.number().is_none_or(|radius| radius > 0.0),
        "opacity" => property.number() != Some(1.0),
        "scale-x" | "scale-y" => property.number() != Some(1.0),
        "translate-x" | "translate-y" | "translate-z" | "rotate-x" | "rotate-y" | "rotation"
        | "perspective" | "skew-x" | "skew-y" => property.number() != Some(0.0),
        _ => false,
    }
}

fn tabular_hint(owner: &SyntaxNode, tag: &str, properties: &[Property]) -> Option<Hint> {
    if properties.iter().any(|prop| match prop.name.as_str() {
        "text-align" => prop.string().as_deref() != Some("start"),
        "text-direction" => !matches!(prop.string().as_deref(), Some("ltr" | "auto")),
        "letter-spacing" | "word-spacing" => prop.number() != Some(0.0),
        "font-features" => prop.string().as_deref() != Some(""),
        "text-decoration" => prop.string().as_deref() != Some("none"),
        "font-family" | "locale" => prop
            .string()
            .is_some_and(|text| text.len() > MAX_COUNTER_BYTES),
        _ => false,
    }) {
        return None;
    }
    if owner.kind() == K::Node && tag != "text" {
        return None;
    }
    let value = properties
        .iter()
        .find(|prop| prop.name == "value")
        .map(|prop| prop.value.clone())
        .or_else(|| {
            let actuals = child(owner, K::Actuals)?;
            actuals.children().find_map(|actual| {
                if actual.kind() != K::Actual {
                    return None;
                }
                if let Some(binding) = child(&actual, K::Binding) {
                    let key = tokens(&actual).find(|token| token.kind() == K::Ident)?;
                    (canonical_property(tag, key.text()) == "value")
                        .then(|| expression(&binding))
                        .flatten()
                } else {
                    expression(&actual)
                }
            })
        });
    match value.as_ref().and_then(string_literal) {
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
        let text = "@fret(1)\nstyle (.panel) { backdrop-blur: $(blur); isolate-layer: false; opacity: 0.5 }\ntemplate Main { text(\"12\") { font-variant-numeric: \"tabular\"; text-align: \"center\" } }\n";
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
