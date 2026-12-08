use fret_data::{SourceSpan, UiBlueprint, schema::canonical_property};
use fret_syntax::{
    Parse,
    ast::{AstNode, Expr},
};

use super::{bindings::read_binding, *};
use crate::semantic::index::{child, key, trimmed};

#[derive(Default)]
pub(crate) struct FixSites(BTreeMap<u32, Parse>);

impl FixSites {
    pub(crate) fn root(&mut self, blueprint: &UiBlueprint, span: SourceSpan) -> Option<SyntaxNode> {
        let source = blueprint.source_snapshot(span.file_id)?;
        let source = std::str::from_utf8(source.bytes()).ok()?;
        let parsed = self
            .0
            .entry(span.file_id)
            .or_insert_with(|| fret_syntax::parse(source));
        parsed.is_ok().then(|| parsed.root())
    }
}

pub(crate) fn set_edits(issue: &mut Diagnostic, edits: Vec<TextEdit>) {
    if issue.version.is_some() && !edits.is_empty() {
        issue.edits = edits;
        issue.applicability = Some(Applicability::MachineApplicable);
    }
}

fn site(root: &SyntaxNode, span: SourceSpan, kind: K) -> Option<SyntaxNode> {
    if span.len == 0 {
        return None;
    }
    let mut node = root.clone();
    loop {
        let next = node.children().find(|node| {
            let range = bytes(node.range());
            range.start <= span.start && span.start + span.len <= range.end
        });
        match next {
            Some(next) => node = next,
            None => break,
        }
    }
    std::iter::successors(Some(&node), |node| node.parent())
        .find(|node| node.kind() == kind)
        .cloned()
}

fn property(root: &SyntaxNode, span: SourceSpan, name: &str) -> Option<SyntaxNode> {
    let property = site(root, span, K::Property)?;
    let (found, _) = bindings::binding_key(&property)?;
    (canonical_property("", &found) == name).then_some(property)
}

pub(crate) fn popup_height(root: &SyntaxNode, span: SourceSpan) -> Option<TextEdit> {
    let property = property(root, span, "height")?;
    read_binding(&property)?;
    let node = property.parent()?;
    if node.kind() != K::Node
        || bindings::bindings(node).any(|binding| {
            bindings::binding_key(&binding)
                .is_some_and(|(name, _)| canonical_property("", &name) == "max-height")
        })
    {
        return None;
    }
    Some(edit(trimmed(&key(&property)?).1, "max-height"))
}

pub(crate) fn resize_cursor(root: &SyntaxNode, span: SourceSpan, cursor: &str) -> Option<TextEdit> {
    let node = site(root, span, K::Node)?;
    let mut properties = bindings::bindings(&node).filter(|node| {
        bindings::binding_key(node)
            .is_some_and(|(name, _)| canonical_property("", &name) == "cursor")
    });
    if let Some(property) = properties.next() {
        let (_, value) = read_binding(&property)?;
        if properties.next().is_some() || value.kind() != K::LiteralExpr {
            return None;
        }
        let literal = tokens(&value).next()?;
        return Some(edit(literal.range(), format!("\"{cursor}\"")));
    }

    let property = format!("cursor: \"{cursor}\"");
    let Some(open) = tokens(&node).find(|token| token.kind() == K::LBrace) else {
        let end = node
            .children_with_tokens()
            .filter(|item| !item.kind().is_trivia() && item.kind() != K::Semicolon)
            .last()?
            .range()
            .end;
        return Some(edit(TextRange::new(end, end), format!(" {{ {property} }}")));
    };
    let start = open.range().end;
    let close = tokens(&node)
        .filter(|token| token.kind() == K::RBrace)
        .last()?;
    let source = root.text();
    let body = &source[start as usize..close.range().start as usize];
    let on_line = |offset: usize| source[..offset].rsplit('\n').next().unwrap_or_default();
    let line_indent = |offset| {
        let line = on_line(offset);
        &line[..line.len() - line.trim_start_matches([' ', '\t']).len()]
    };
    if let Some((first_line, _)) = body.split_once('\n') {
        let newline = if first_line.ends_with('\r') {
            "\r\n"
        } else {
            "\n"
        };
        let closing_line = on_line(close.range().start as usize);
        let indent = body
            .lines()
            .skip(1)
            .find(|line| !line.trim().is_empty())
            .map_or_else(
                || format!("{}    ", line_indent(open.range().start as usize)),
                |line| line[..line.len() - line.trim_start_matches([' ', '\t']).len()].to_owned(),
            );
        // With no body items, keep comments above the newly inserted property.
        if node.children().all(|child| child.range().end <= start) && closing_line.trim().is_empty()
        {
            let insertion = close.range().start - closing_line.len() as u32;
            return Some(edit(
                TextRange::new(insertion, insertion),
                format!("{indent}{property}{newline}"),
            ));
        }
        if first_line.trim().is_empty() {
            return Some(edit(
                TextRange::new(start, start),
                format!("{newline}{indent}{property}"),
            ));
        }
    }
    // Include the brace so an edit to the first property can start immediately after it.
    Some(edit(open.range(), format!("{{ {property};")))
}

pub(crate) fn rtl_rotation(
    root: &SyntaxNode,
    span: SourceSpan,
    can_remove_inline: bool,
) -> Vec<TextEdit> {
    let Some(property) = property(root, span, "rotation") else {
        return Vec::new();
    };
    let Some(parent) = property.parent() else {
        return Vec::new();
    };
    let Some(owner) = under(&property, &[K::Node, K::SharedStyle]) else {
        return Vec::new();
    };
    if owner.kind() != K::Node || crate::semantic::index::name(owner).as_deref() != Some("icon") {
        return Vec::new();
    }
    // Local style rules can share a selector list. Require a single RTL pose.
    let local_rtl = parent.kind() == K::NestedStyle
        && child(parent, K::PredRun).is_some_and(|run| trimmed(&run).0 == ":rtl");
    if !local_rtl && !(parent.kind() == K::Node && can_remove_inline) {
        return Vec::new();
    }
    let mut start = trimmed(&key(&property).expect("property has a key"))
        .1
        .start;
    let mut edits = Vec::new();
    let mut last = start;
    let mut leaves = property
        .descendants()
        .flat_map(|node| {
            node.children_with_tokens()
                .filter_map(|element| match element {
                    SyntaxElement::Token(token) => Some(token),
                    _ => None,
                })
                .collect::<Vec<_>>()
        })
        .collect::<Vec<_>>();
    leaves.sort_by_key(|token| token.range().start);
    for token in leaves {
        let range = token.range();
        if range.start < start {
            continue;
        }
        if matches!(
            token.kind(),
            K::LineComment | K::DocComment | K::BlockComment
        ) {
            if last > start {
                edits.push(edit(TextRange::new(start, last), ""));
            }
            start = range.end;
        } else if !token.kind().is_trivia() {
            last = range.end;
        }
    }
    if last > start {
        edits.push(edit(TextRange::new(start, last), ""));
    }
    edits
}

pub(crate) fn keyed_literal(root: &SyntaxNode, span: SourceSpan, value: &str) -> Option<TextEdit> {
    let node = site(root, span, K::Property).or_else(|| site(root, span, K::Actual))?;
    if bindings::binding_key(&node)?.0 != "item-key" {
        return None;
    }
    let (_, mut expression) = read_binding(&node)?;
    while expression.kind() == K::ParenExpr {
        let inner = expression
            .children()
            .find(|node| Expr::cast(node.clone()).is_some())?;
        expression = inner;
    }
    if !matches!(expression.kind(), K::LiteralExpr | K::PrefixExpr) {
        return None;
    }
    let (_, range) = trimmed(&expression);
    (!comments(&expression, range)).then(|| edit(range, format!("\"{value}\"")))
}

pub(crate) fn mark_unused(
    index: &DocumentIndex,
    root: &SyntaxNode,
    range: TextRange,
    local: &str,
    shorthand: bool,
) -> Option<crate::diagnostics::QuickFix> {
    let replacement = format!("_{local}");
    let at = SourceSpan {
        file_id: 0,
        start: range.start as usize,
        len: (range.end - range.start) as usize,
    };
    if shorthand
        && let Some(field) = site(root, at, K::BindField)
        && field
            .parent()?
            .children()
            .filter(|node| node.kind() == K::BindField)
            .count()
            == 1
    {
        // A lone shorthand event binder may be positional or name a payload field.
        return None;
    }
    let arm = [K::NodeArm, K::ValueArm, K::HandlerArm]
        .into_iter()
        .find_map(|kind| site(root, at, kind));
    if let Some(arm) = arm {
        let repeated = arm
            .children()
            .filter(|node| matches!(node.kind(), K::Pattern | K::TuplePattern))
            .any(|node| {
                node.descendants().any(|node| {
                    tokens(&node).any(|token| {
                        token.range() != range && token.kind() == K::Ident && token.text() == local
                    })
                })
            });
        if repeated {
            return None;
        }
    }
    let scope = [K::Template, K::FnDecl, K::Computed, K::Module]
        .into_iter()
        .find_map(|kind| site(root, at, kind))?;
    if scope.descendants().any(|node| {
        tokens(&node).any(|token| token.kind() == K::Ident && token.text() == replacement)
    }) {
        return None;
    }
    Some(crate::diagnostics::QuickFix {
        title: format!("Prefix `{local}` with `_`"),
        revision: index.revision().to_owned(),
        edits: vec![edit(
            range,
            if shorthand {
                format!("{local}: {replacement}")
            } else {
                replacement
            },
        )],
    })
}
