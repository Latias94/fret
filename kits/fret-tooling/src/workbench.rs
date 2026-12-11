//! CST source adapter for the hostless literal scrubber.

use fret_devtools::workbench::literals::{ByteRange, DurationUnit, LiteralSite, LiteralValue};
use fret_syntax::{
    SyntaxElement, SyntaxKind as K, SyntaxNode, SyntaxToken,
    ast::{self, AstNode},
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
        | K::TokenField
        | K::ThemeField
        | K::TrackField
        | K::TrackOffset
        | K::ConstDecl
        | K::Let
        | K::PureAlias
        | K::State => true,
        K::Arg => parent.parent().is_some_and(|owner| match owner.kind() {
            K::DirectivePayload | K::MotionCue => true,
            K::DotEnum => {
                owner.parent().is_some_and(|node| node.kind() == K::Handoff)
                    && ast::DotEnum::cast(owner.clone())
                        .and_then(|value| value.member())
                        .is_some_and(|member| member.text() == "overlap")
            }
            _ => false,
        }),
        K::RecordField => {
            parent
                .parent()
                .filter(|record| record.kind() == K::RecordExpr)
                .and_then(|record| record.parent())
                .and_then(|argument| {
                    let directive = argument.parent()?.parent()?.clone();
                    let key = ast::Arg::cast(argument.clone())?.key()?.identifier()?;
                    (key.text() == "params").then_some(ast::DirectiveAttachment::cast(directive)?)
                })
                .and_then(|directive| directive.builtin())
                == Some(fret_syntax::BuiltinDirective::Material)
        }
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
    if let Some(call) = ast::CallExpr::cast(node.clone()) {
        let name = call.name()?;
        let mut segments = name.segments();
        if segments.next()?.text() != "oklch" || segments.next().is_some() {
            return None;
        }
        let mut args = call.arguments();
        let mut numeric_arg = || numeric_literal(args.next()?.value()?.syntax());
        let (lightness, "") = numeric_arg()? else {
            return None;
        };
        let (chroma, "") = numeric_arg()? else {
            return None;
        };
        let (hue, unit) = numeric_arg()?;
        let hue_degrees = match unit {
            "" | "deg" => hue,
            "rad" => hue.to_degrees(),
            "turn" => hue * 360.0,
            _ => return None,
        };
        return args.next().is_none().then_some(LiteralValue::Oklch {
            lightness,
            chroma,
            hue_degrees,
            alpha: None,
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
