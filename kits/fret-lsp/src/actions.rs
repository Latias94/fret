use std::collections::BTreeSet;

use fret_syntax::{
    SyntaxKind as K, SyntaxNode, SyntaxToken,
    ast::{self, AstNode, TypeExpr},
};
use fret_tooling::{
    ByteSpan,
    semantic::{DocumentIndex, Reference, ReferenceKind, SymbolKind, SymbolSite},
};

use crate::{
    index::Index,
    syntax::{argument_key_position, argument_span, bytes, path},
};

mod diagnostics;
mod wire;

pub(crate) use diagnostics::decorate;

pub(crate) struct Signature<'a> {
    document: &'a DocumentIndex,
    declaration: &'a SyntaxNode,
    host_id: String,
    pub(crate) payload: Payload,
}

pub(crate) enum Payload {
    Absent,
    Value(TypeExpr),
    Fields(Vec<Field>),
}

pub(crate) struct Field {
    pub(crate) name: String,
    pub(crate) ty: TypeExpr,
}

impl<'a> Signature<'a> {
    pub(crate) fn read(document: &'a DocumentIndex, declaration: &'a SyntaxNode) -> Option<Self> {
        let action = ast::Action::cast(declaration.clone())?;
        if declaration.descendants().any(|node| {
            node.kind() == K::ErrorNode
                || node
                    .children_with_tokens()
                    .any(|element| element.kind() == K::Missing)
        }) {
            return None;
        }
        let host_id = match action.host_name() {
            Some(token) => fret_syntax::decode_string_literal(token.text())?,
            None => path(&action.name()?),
        };
        let payload = match action.payload() {
            Some(payload) => {
                if let Some(ty) = payload.positional() {
                    Payload::Value(ty)
                } else {
                    let mut names = BTreeSet::new();
                    let fields = payload
                        .fields()
                        .map(|field| {
                            let name = field.key()?.identifier()?.text().to_owned();
                            names.insert(name.clone()).then_some(())?;
                            Some(Field {
                                name,
                                ty: field.type_expr()?,
                            })
                        })
                        .collect::<Option<Vec<_>>>()?;
                    Payload::Fields(fields)
                }
            }
            None => Payload::Absent,
        };
        Some(Self {
            document,
            declaration,
            host_id,
            payload,
        })
    }
}

pub(crate) struct Emission<'a> {
    node: &'a SyntaxNode,
    ast: ast::EmitOp,
    pub(crate) target: ast::Name,
    pub(crate) arguments: Option<ByteSpan>,
}

impl<'a> Emission<'a> {
    pub(crate) fn read(node: &'a SyntaxNode) -> Option<Self> {
        let ast = ast::EmitOp::cast(node.clone())?;
        let target = ast.action()?;
        Some(Self {
            node,
            ast,
            target,
            arguments: argument_span(node),
        })
    }

    pub(crate) fn target_at<'doc>(
        &self,
        index: &'doc Index,
        document: &'doc DocumentIndex,
    ) -> Option<SymbolSite<'doc>> {
        let reference = reference(document, &self.target, ReferenceKind::Action)?;
        let (site, _) = index.resolve_reference(document, reference)?;
        (site.symbol().kind == SymbolKind::Action).then_some(site)
    }

    fn args(&self) -> impl Iterator<Item = ast::Arg> + '_ {
        self.ast.arguments()
    }

    pub(crate) fn argument_key_position(&self, replace: ByteSpan, byte: usize) -> Option<bool> {
        argument_key_position(self.node, replace, byte)
    }

    pub(crate) fn supplied_keys(&self) -> impl Iterator<Item = SyntaxToken> + '_ {
        self.args().filter_map(|arg| arg.key()?.identifier())
    }
}

pub(crate) fn field_key(node: &SyntaxNode) -> Option<SyntaxToken> {
    ast::Arg::cast(node.clone())?.key()?.identifier()
}

pub(crate) fn reference<'a>(
    document: &'a DocumentIndex,
    name: &ast::Name,
    kind: ReferenceKind,
) -> Option<&'a Reference> {
    let span = bytes(name.segments().last()?.range());
    document
        .references()
        .iter()
        .find(|reference| reference.span.bytes == span && reference.kind == kind)
}

// TypeGraph is available after a successful compile. During recovery, follow plain type aliases
// through the same index as navigation, under a depth limit for broken alias chains.
pub(crate) fn underlying_type<'a>(
    index: &'a Index,
    mut document: &'a DocumentIndex,
    mut ty: TypeExpr,
) -> (&'a DocumentIndex, TypeExpr, bool) {
    let mut nullable = false;
    for _ in 0..32 {
        nullable |= ty.is_nullable();
        if let Some(inner) = ty.grouping().and_then(|group| group.inner()) {
            ty = inner;
            continue;
        }
        let alias = ty.name().and_then(|name| {
            if ty.arguments().is_some() {
                return None;
            }
            let reference = reference(document, &name, ReferenceKind::Type)?;
            let (alias, _) = index.resolve_reference(document, reference)?;
            (alias.symbol().kind == SymbolKind::TypeAlias).then_some(alias)
        });
        let Some((next, target)) = alias.and_then(|alias| {
            let declaration = ast::TypeAlias::cast(alias.syntax()?)?;
            Some((alias.index, declaration.type_expr()?))
        }) else {
            break;
        };
        document = next;
        ty = target;
    }
    (document, ty, nullable)
}

impl Signature<'_> {
    pub(crate) fn permits_null(&self, index: &Index, ty: &TypeExpr) -> bool {
        underlying_type(index, self.document, ty.clone()).2
    }
}
