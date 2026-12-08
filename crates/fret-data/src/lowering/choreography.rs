//! CST lowering for template choreography declarations.

use fret_syntax::{
    SyntaxElement, SyntaxKind as K, SyntaxNode, SyntaxToken,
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

struct Lower<F> {
    file_id: u32,
    value: F,
}

impl<F: Fn(&SyntaxNode, Option<&str>) -> Parsed<Entry>> Lower<F> {
    fn edge(&self, node: &SyntaxNode) -> Parsed<Node> {
        let mut side = "from";
        let mut entries = Vec::new();
        for element in node.children_with_tokens() {
            match element {
                SyntaxElement::Token(token) if token.kind() == K::ThinArrow => side = "to",
                SyntaxElement::Token(token) if token.kind() == K::Star => {
                    entries.push(Entry {
                        span: self.span(token.range()),
                        ..self.literal(node, Some(side), "*")
                    });
                }
                SyntaxElement::Node(name) if name.kind() == K::Name => {
                    entries.push(self.literal(&name, Some(side), compact(&name)));
                }
                _ => {}
            }
        }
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

    fn track(&self, node: &SyntaxNode, handle: &str) -> Parsed<Node> {
        let operation = self.token(node, K::Ident, 0)?;
        let reference = match operation.text() {
            "play" => {
                if let Some(name) = children(node, K::Name).next() {
                    self.literal(&name, None, compact(&name))
                } else {
                    // TODO(wave-4-cutover): Remove quoted keyframes references.
                    let token = need(
                        tokens(node).find(|token| matches!(token.kind(), K::String | K::Raw)),
                        self.at(node),
                        "missing keyframes name",
                    )?;
                    let span = self.span(token.range());
                    let name = crate::expr::decode_string(&token)
                        .map_err(|error| invalid(span, error.to_string()))?;
                    Entry {
                        span,
                        ..self.literal(node, None, name)
                    }
                }
            }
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
        self.span(node.range())
    }

    fn span(&self, range: fret_syntax::TextRange) -> SourceSpan {
        SourceSpan {
            file_id: self.file_id,
            start: range.start as usize,
            len: (range.end - range.start) as usize,
        }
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
