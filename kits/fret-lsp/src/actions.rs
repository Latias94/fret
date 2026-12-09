use std::collections::BTreeSet;

use fret_syntax::{
    SyntaxKind as K, SyntaxNode, SyntaxToken,
    ast::{AstNode, Expr},
};
use fret_tooling::{
    ByteSpan,
    semantic::{DocumentIndex, Reference, ReferenceKind, SymbolKind, SymbolSite},
};

use crate::{
    index::Index,
    syntax::{bytes, child, declaration_name, identifiers, name, spelling, tokens},
};

mod diagnostics;
mod wire;

pub(crate) use diagnostics::decorate;

pub(crate) struct Signature<'a> {
    document: &'a DocumentIndex,
    declaration: &'a SyntaxNode,
    host_id: String,
    codec: Option<String>,
    pub(crate) payload: Payload,
}

pub(crate) enum Payload {
    Absent,
    Value(SyntaxNode),
    Fields(Vec<Field>),
}

pub(crate) struct Field {
    pub(crate) name: String,
    pub(crate) ty: SyntaxNode,
}

impl<'a> Signature<'a> {
    pub(crate) fn read(document: &'a DocumentIndex, declaration: &'a SyntaxNode) -> Option<Self> {
        if declaration.kind() != K::Action
            || declaration.descendants().any(|node| {
                node.kind() == K::ErrorNode
                    || node
                        .children_with_tokens()
                        .any(|element| element.kind() == K::Missing)
            })
        {
            return None;
        }
        let (alias, _) = declaration_name(declaration)?;
        let host_id = if tokens(declaration).any(|token| token.kind() == K::Eq) {
            string(declaration)?
        } else {
            alias
        };
        let codec = declaration
            .children()
            .filter(|node| node.kind() == K::DirectiveAttachment)
            .find(|node| child(node, K::SurfaceKey).is_some_and(|key| spelling(&key).0 == "codec"));
        let codec = match codec {
            Some(node) => Some(string(&child(&node, K::DirectivePayload)?)?),
            None => None,
        };
        let mut names = BTreeSet::new();
        let fields = declaration
            .children()
            .filter(|node| node.kind() == K::PayloadField)
            .map(|node| {
                let name = identifiers(&node).next()?.text().to_owned();
                names.insert(name.clone()).then_some(())?;
                Some(Field {
                    name,
                    ty: child(&node, K::TypeExpr)?,
                })
            })
            .collect::<Option<Vec<_>>>()?;
        let payload = match child(declaration, K::TypeExpr) {
            Some(ty) => Payload::Value(ty),
            None if fields.is_empty() => Payload::Absent,
            None => Payload::Fields(fields),
        };
        Some(Self {
            document,
            declaration,
            host_id,
            codec,
            payload,
        })
    }
}

fn string(node: &SyntaxNode) -> Option<String> {
    let token = tokens(node).find(|token| matches!(token.kind(), K::String | K::Raw))?;
    fret_syntax::decode_string_literal(token.text())
}

pub(crate) struct Emission<'a> {
    node: &'a SyntaxNode,
    pub(crate) target: SyntaxNode,
    pub(crate) arguments: Option<ByteSpan>,
}

impl<'a> Emission<'a> {
    pub(crate) fn read(node: &'a SyntaxNode) -> Option<Self> {
        let target = child(node, K::Name)?;
        let mut delimiters = tokens(node);
        let arguments = delimiters
            .find(|token| token.kind() == K::LParen)
            .map(|open| {
                let end = delimiters
                    .find(|token| token.kind() == K::RParen)
                    .map_or(node.range().end, |token| token.range().start);
                ByteSpan {
                    start: open.range().end as usize,
                    end: end as usize,
                }
            });
        Some(Self {
            node,
            target,
            arguments,
        })
    }

    pub(crate) fn target_at<'doc>(
        &self,
        index: &'doc Index,
        document: &'doc DocumentIndex,
    ) -> Option<SymbolSite<'doc>> {
        let mut reference = reference(document, &self.target, ReferenceKind::Action)?.clone();
        // Bare emits can refer to local Action values that shadow a declaration.
        reference.kind = ReferenceKind::Value;
        index
            .resolve_reference(document, &reference)
            .map(|(site, _)| site)
    }

    fn args(&self) -> impl Iterator<Item = SyntaxNode> + '_ {
        self.node
            .children()
            .filter(|node| node.kind() == K::RecordField || Expr::cast(node.clone()).is_some())
    }

    pub(crate) fn argument_key_position(&self, replace: ByteSpan, byte: usize) -> Option<bool> {
        let arguments = self.arguments?;
        if replace.start < arguments.start || byte > arguments.end || replace.end > arguments.end {
            return None;
        }
        if let Some(arg) = self.args().find(|arg| {
            let span = bytes(arg.range());
            span.start < span.end && span.start <= byte && byte <= span.end
        }) {
            if let Some(key) = field_key(&arg) {
                return (bytes(key.range()) == replace).then_some(true);
            }
            return (arg.kind() == K::NameExpr && bytes(arg.range()) == replace).then_some(false);
        }
        let delimiter = tokens(self.node)
            .filter(|token| {
                matches!(token.kind(), K::LParen | K::Comma)
                    && token.range().end as usize <= replace.start
            })
            .last()?;
        // A key can start immediately after the opener or a comma, including at a missing argument.
        let start = delimiter.range().end as usize;
        self.node
            .children_with_tokens()
            .all(|element| {
                let range = bytes(element.range());
                range.end <= start
                    || range.start >= byte
                    || range.start == range.end
                    || (element.kind().is_trivia()
                        && (range.end <= byte || element.kind() == K::Whitespace))
            })
            .then_some(false)
    }

    pub(crate) fn supplied_keys(&self) -> impl Iterator<Item = SyntaxToken> + '_ {
        self.args().filter_map(|arg| field_key(&arg))
    }
}

pub(crate) fn field_key(node: &SyntaxNode) -> Option<SyntaxToken> {
    (node.kind() == K::RecordField).then_some(())?;
    identifiers(node).next()
}

fn reference<'a>(
    document: &'a DocumentIndex,
    name: &SyntaxNode,
    kind: ReferenceKind,
) -> Option<&'a Reference> {
    let span = bytes(identifiers(name).last()?.range());
    document
        .references()
        .iter()
        .find(|reference| reference.span.bytes == span && reference.kind == kind)
}

// TypeGraph is available after a successful compile. During recovery, follow plain type aliases
// through the same index as navigation, under a depth limit for broken alias chains.
fn underlying_type<'a>(
    index: &'a Index,
    mut document: &'a DocumentIndex,
    mut ty: SyntaxNode,
) -> (&'a DocumentIndex, SyntaxNode, bool) {
    let mut nullable = false;
    for _ in 0..32 {
        nullable |= tokens(&ty).any(|token| token.kind() == K::Question);
        let alias = child(&ty, K::Name).and_then(|name| {
            if tokens(&ty).any(|token| token.kind() == K::Lt) {
                return None;
            }
            let reference = reference(document, &name, ReferenceKind::Type)?;
            let (alias, _) = index.resolve_reference(document, reference)?;
            (alias.symbol().kind == SymbolKind::TypeAlias).then_some(alias)
        });
        let Some((next, target)) = alias.and_then(|alias| {
            let declaration = alias.syntax()?;
            Some((alias.index, child(&declaration, K::TypeExpr)?))
        }) else {
            break;
        };
        document = next;
        ty = target;
    }
    (document, ty, nullable)
}

impl Signature<'_> {
    pub(crate) fn permits_null(&self, index: &Index, ty: &SyntaxNode) -> bool {
        let (_, ty, nullable) = underlying_type(index, self.document, ty.clone());
        nullable || matches!(name(&ty).as_deref(), Some("Null" | "Value" | "Any"))
    }
}
