//! CST source adapter for the hostless literal scrubber.

use fret_devtools::workbench::literals::{ByteRange, DurationUnit, LiteralSite, LiteralValue};
use fret_syntax::{
    SyntaxElement, SyntaxKind as K, SyntaxNode, SyntaxToken,
    ast::{AstNode, DirectiveField},
};

impl From<fret_devtools::workbench::literals::TextEdit> for crate::TextEdit {
    fn from(edit: fret_devtools::workbench::literals::TextEdit) -> Self {
        Self {
            start: edit.range.start,
            end: edit.range.end,
            replacement: edit.replacement,
        }
    }
}

/// Finds the complete editable expression at `byte` in a valid CST. Inner operands
/// of derived expressions have no independent override or writeback site.
pub fn literal_site(source: &str, byte: usize) -> Option<LiteralSite<'_>> {
    if byte >= source.len() || !source.is_char_boundary(byte) {
        return None;
    }
    let parse = fret_syntax::parse(source);
    if !parse.is_ok() {
        return None;
    }
    let root = parse.root();
    for expression in root.descendants().filter(|node| {
        matches!(node.kind(), K::LiteralExpr | K::PrefixExpr | K::CallExpr)
            && node.parent().is_some_and(editable_position)
    }) {
        let Some(range) = syntax_range(&expression) else {
            continue;
        };
        if range.start <= byte && byte < range.end {
            let value = expression_value(&expression)?;
            if has_comment(&expression, range) {
                return None;
            }
            return LiteralSite::from_cst(source, range, value);
        }
    }
    None
}

fn editable_position(parent: &SyntaxNode) -> bool {
    match parent.kind() {
        K::Property
        | K::Binding
        | K::Actual
        | K::TokenDefinition
        | K::TokenExport
        | K::TokenOverride
        | K::TrackField
        | K::Track
        | K::Handoff
        | K::ConstDecl
        | K::Let
        | K::State
        | K::DirectiveField => true,
        K::RecordField => parent.parent().is_some_and(|record| {
            record.kind() == K::RecordExpr
                && record
                    .parent()
                    .cloned()
                    .and_then(DirectiveField::cast)
                    .and_then(|field| field.name())
                    .and_then(|name| significant_tokens(name.syntax()).next())
                    .is_some_and(|token| token.text() == "params")
        }),
        _ => false,
    }
}

fn syntax_range(node: &SyntaxNode) -> Option<ByteRange> {
    Some(ByteRange {
        start: first_token(node)?.range().start as usize,
        end: last_token(node)?.range().end as usize,
    })
}

fn first_token(node: &SyntaxNode) -> Option<SyntaxToken> {
    node.children_with_tokens()
        .find_map(|element| match element {
            SyntaxElement::Node(child) => first_token(&child),
            SyntaxElement::Token(token) if !token.kind().is_trivia() => Some(token),
            _ => None,
        })
}

fn last_token(node: &SyntaxNode) -> Option<SyntaxToken> {
    node.children_with_tokens()
        .filter_map(|element| match element {
            SyntaxElement::Node(child) => last_token(&child),
            SyntaxElement::Token(token) if !token.kind().is_trivia() => Some(token),
            _ => None,
        })
        .last()
}

fn significant_tokens(node: &SyntaxNode) -> impl Iterator<Item = SyntaxToken> + '_ {
    node.children_with_tokens().filter_map(|item| match item {
        SyntaxElement::Token(token) if !token.kind().is_trivia() => Some(token),
        _ => None,
    })
}

fn has_comment(node: &SyntaxNode, range: ByteRange) -> bool {
    node.descendants().any(|node| {
        node.children_with_tokens().any(|item| {
            matches!(item, SyntaxElement::Token(token)
            if matches!(token.kind(), K::LineComment | K::DocComment | K::BlockComment)
                && token.range().start as usize >= range.start
                && token.range().end as usize <= range.end)
        })
    })
}

fn numeric_literal(node: &SyntaxNode) -> Option<(f64, &'static str)> {
    let (literal, sign) = match node.kind() {
        K::LiteralExpr => (node.clone(), 1.0),
        K::PrefixExpr if significant_tokens(node).next()?.kind() == K::Minus => {
            let inner = node.children().next()?;
            (inner, -1.0)
        }
        _ => return None,
    };
    if literal.kind() != K::LiteralExpr {
        return None;
    }
    let token = significant_tokens(&literal).next()?;
    if token.kind() != K::NumCandidate {
        return None;
    }
    let text = token.text();
    let (number, unit) = ["deg", "rad", "turn", "ms", "s"]
        .into_iter()
        .find_map(|unit| Some((text.strip_suffix(unit)?, unit)))
        .unwrap_or((text, ""));
    let value: f64 = if number.contains('_') {
        number.replace('_', "").parse().ok()?
    } else {
        number.parse().ok()?
    };
    value.is_finite().then_some((value * sign, unit))
}

fn expression_value(node: &SyntaxNode) -> Option<LiteralValue> {
    if node.kind() == K::CallExpr {
        let mut args = node.children();
        let name = args.next()?;
        if name.text().trim() != "oklch" {
            return None;
        }
        let (lightness, "") = numeric_literal(&args.next()?)? else {
            return None;
        };
        let (chroma, "") = numeric_literal(&args.next()?)? else {
            return None;
        };
        let (hue, unit) = numeric_literal(&args.next()?)?;
        let hue_degrees = match unit {
            "" | "deg" => hue,
            "rad" => hue.to_degrees(),
            "turn" => hue * 360.0,
            _ => return None,
        };
        let alpha = match args.next() {
            Some(arg) => {
                let (alpha, "") = numeric_literal(&arg)? else {
                    return None;
                };
                Some(alpha)
            }
            None => None,
        };
        return args.next().is_none().then_some(LiteralValue::Oklch {
            lightness,
            chroma,
            hue_degrees,
            alpha,
        });
    }
    let (amount, unit) = numeric_literal(node)?;
    Some(match unit {
        "" => LiteralValue::Scalar(amount),
        "ms" => LiteralValue::Duration {
            amount,
            unit: DurationUnit::Milliseconds,
        },
        "s" => LiteralValue::Duration {
            amount,
            unit: DurationUnit::Seconds,
        },
        _ => return None,
    })
}
