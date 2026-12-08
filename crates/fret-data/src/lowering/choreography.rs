//! CST lowering for template choreography declarations.

use fret_syntax::{
    SyntaxElement, SyntaxKind as K, SyntaxNode, SyntaxToken, TextRange,
    ast::{AstNode, Expr},
};

use crate::blueprint::{Parsed, invalid, need};
use crate::{BlueprintEntry as Entry, BlueprintNode as Node, PropExpr, SourceSpan, UiValue};

/// Lowers one already syntax-checked template item using the enclosing expression scope.
pub(crate) fn lower(
    node: &SyntaxNode,
    file_id: u32,
    value: impl Fn(&SyntaxNode, Option<&str>) -> Parsed<Entry>,
) -> Parsed<Node> {
    let lower = Lower { file_id, value };
    let name = lower.token(node, K::Ident, 1)?;
    let expression = lower.expr(node, 0)?;
    let entries = vec![
        lower.literal(node, None, name.text()),
        (lower.value)(&expression, Some("observe"))?,
    ];
    let edges = children(node, K::Edge)
        .map(|edge| lower.edge(&edge))
        .collect::<Parsed<_>>()?;
    Ok(lower.node(node, "@choreography", entries, edges))
}

pub(crate) fn keyframes_reference(node: &SyntaxNode, file_id: u32) -> Parsed<Entry> {
    let (name, name_span) = if let Some(name) = children(node, K::Name).next() {
        (compact(&name), span(file_id, name.range()))
    } else {
        // TODO(wave-4-cutover): Remove quoted keyframes references.
        let token = need(
            tokens(node).find(|token| matches!(token.kind(), K::String | K::Raw)),
            span(file_id, node.range()),
            "missing keyframes name",
        )?;
        let token_span = span(file_id, token.range());
        let name = crate::expr::decode_string(&token)
            .map_err(|error| invalid(token_span, error.to_string()))?;
        (name, token_span)
    };
    Ok(Entry {
        name: None,
        value: PropExpr::Literal(name.into()),
        annotation: None,
        span: name_span,
    })
}

struct Lower<F> {
    file_id: u32,
    value: F,
}

impl<F: Fn(&SyntaxNode, Option<&str>) -> Parsed<Entry>> Lower<F> {
    fn edge(&self, node: &SyntaxNode) -> Parsed<Node> {
        let mut elements = node.children_with_tokens();
        let from = self.edge_side(
            node,
            "from",
            elements
                .by_ref()
                .take_while(|element| element.kind() != K::ThinArrow),
        )?;
        let mut entries = vec![from, self.edge_side(node, "to", elements)?];
        if let Some(handoff) = children(node, K::Handoff).next() {
            let mode = self.get(&handoff, K::SurfaceKey)?;
            entries.push(self.literal(&mode, Some("handoff"), compact(&mode)));
            if let Some(duration) = expressions(&handoff).next() {
                entries.push((self.value)(&duration, Some("overlap"))?);
            }
        }
        let mut items = Vec::new();
        for item in node.children() {
            match item.kind() {
                K::MotionTarget => {
                    let reference = self.get(&item, K::Ref)?;
                    let handle = self.token(&reference, K::Ident, 0)?;
                    for track in children(&item, K::Track) {
                        items.push(self.track(&track, handle.text())?);
                    }
                }
                K::MotionCue => items.push(self.cue(&item)?),
                _ => {}
            }
        }
        Ok(self.node(node, "@edge", entries, items))
    }

    fn edge_side(
        &self,
        node: &SyntaxNode,
        side: &str,
        elements: impl Iterator<Item = SyntaxElement>,
    ) -> Parsed<Entry> {
        let mut states = elements.filter_map(|element| match element {
            SyntaxElement::Node(name) if name.kind() == K::Name => {
                Some((compact(&name), name.range()))
            }
            SyntaxElement::Token(token) if token.kind() == K::Star => {
                Some((String::from("*"), token.range()))
            }
            _ => None,
        });
        let (mut packed, mut range) = need(
            states.next(),
            self.at(node),
            "missing choreography edge states",
        )?;
        // `|` separates labels and cannot occur inside a qualified name.
        for (label, label_range) in states {
            packed.push('|');
            packed.push_str(&label);
            range.end = label_range.end;
        }
        Ok(Entry {
            span: span(self.file_id, range),
            ..self.literal(node, Some(side), packed)
        })
    }

    fn track(&self, node: &SyntaxNode, handle: &str) -> Parsed<Node> {
        let operation = self.token(node, K::Ident, 0)?;
        let reference = match operation.text() {
            "play" => keyframes_reference(node, self.file_id)?,
            "transition" => {
                let property = self.get(node, K::SurfaceKey)?;
                self.literal(&property, None, compact(&property))
            }
            _ => return Err(invalid(self.at(node), "expected play or transition")),
        };
        let mut entries = vec![reference, self.literal(node, Some("target"), handle)];
        for field in children(node, K::TrackField) {
            let name = self.token(&field, K::Ident, 0)?;
            let expression = self.expr(&field, 0)?;
            let entry = if name.text() == "phase" {
                self.literal(&expression, Some("phase"), compact(&expression))
            } else {
                (self.value)(&expression, Some(name.text()))?
            };
            entries.push(entry);
        }
        if let Some(offset) = expressions(node).next() {
            entries.push((self.value)(&offset, Some("at"))?);
        }
        Ok(self.node(node, operation.text(), entries, Vec::new()))
    }

    fn cue(&self, node: &SyntaxNode) -> Parsed<Node> {
        let mut entries = vec![
            (self.value)(&self.expr(node, 0)?, None)?,
            (self.value)(&self.expr(node, 1)?, Some("at"))?,
        ];
        for field in children(node, K::DirectiveField) {
            let name = compact(&self.get(&field, K::SurfaceKey)?);
            let entry = if let Some(expr) = expressions(&field).next() {
                (self.value)(&expr, Some(&name))?
            } else {
                let token = need(
                    tokens(&field).find(|token| matches!(token.kind(), K::String | K::Raw)),
                    self.at(&field),
                    "missing cue field value",
                )?;
                let value = crate::expr::decode_string(&token)
                    .map_err(|error| invalid(self.at(&field), error.to_string()))?;
                self.literal(&field, Some(&name), value)
            };
            entries.push(entry);
        }
        Ok(self.node(node, "cue", entries, Vec::new()))
    }

    fn at(&self, node: &SyntaxNode) -> SourceSpan {
        span(self.file_id, node.range())
    }

    fn literal(&self, syntax: &SyntaxNode, name: Option<&str>, value: impl Into<UiValue>) -> Entry {
        Entry {
            name: name.map(Into::into),
            value: PropExpr::Literal(value.into()),
            annotation: None,
            span: self.at(syntax),
        }
    }

    fn node(
        &self,
        syntax: &SyntaxNode,
        tag: &str,
        entries: Vec<Entry>,
        children: Vec<Node>,
    ) -> Node {
        Node {
            tag: tag.into(),
            entries: entries.into(),
            children,
            span: self.at(syntax),
            exported: false,
            has_block: tokens(syntax).any(|token| token.kind() == K::LBrace),
        }
    }

    fn token(&self, node: &SyntaxNode, kind: K, index: usize) -> Parsed<SyntaxToken> {
        need(
            tokens(node).filter(|token| token.kind() == kind).nth(index),
            self.at(node),
            "missing choreography token",
        )
    }

    fn get(&self, node: &SyntaxNode, kind: K) -> Parsed<SyntaxNode> {
        need(
            children(node, kind).next(),
            self.at(node),
            "missing choreography operand",
        )
    }

    fn expr(&self, node: &SyntaxNode, index: usize) -> Parsed<SyntaxNode> {
        need(
            expressions(node).nth(index),
            self.at(node),
            "missing choreography expression",
        )
    }
}

fn span(file_id: u32, range: TextRange) -> SourceSpan {
    SourceSpan {
        file_id,
        start: range.start as usize,
        len: range.len() as usize,
    }
}

fn children(node: &SyntaxNode, kind: K) -> impl Iterator<Item = SyntaxNode> + '_ {
    node.children().filter(move |node| node.kind() == kind)
}

fn expressions(node: &SyntaxNode) -> impl Iterator<Item = SyntaxNode> + '_ {
    node.children()
        .filter(|node| Expr::cast(node.clone()).is_some())
}

fn tokens(node: &SyntaxNode) -> impl Iterator<Item = SyntaxToken> + '_ {
    node.children_with_tokens()
        .filter_map(|element| match element {
            SyntaxElement::Token(token) if !token.kind().is_trivia() => Some(token),
            _ => None,
        })
}

fn compact(node: &SyntaxNode) -> String {
    fn append(node: &SyntaxNode, output: &mut String) {
        for element in node.children_with_tokens() {
            match element {
                SyntaxElement::Node(node) => append(&node, output),
                SyntaxElement::Token(token) if !token.kind().is_trivia() => {
                    output.push_str(token.text())
                }
                _ => {}
            }
        }
    }
    let mut output = String::new();
    append(node, &mut output);
    output
}
