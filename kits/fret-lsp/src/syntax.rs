use fret_syntax::{
    SyntaxElement, SyntaxKind as K, SyntaxNode, SyntaxToken, TextRange,
    ast::{self, AstNode},
};
use fret_tooling::{ByteSpan, Source, semantic::DocumentIndex};
use tower_lsp_server::ls_types::{DocumentSymbol, SymbolKind};

use crate::positions::range;

pub(crate) fn bytes(span: TextRange) -> ByteSpan {
    ByteSpan {
        start: span.start as usize,
        end: span.end as usize,
    }
}

pub(crate) fn child(node: &SyntaxNode, kind: K) -> Option<SyntaxNode> {
    node.children().find(|node| node.kind() == kind)
}

pub(crate) fn tokens(node: &SyntaxNode) -> impl Iterator<Item = SyntaxToken> + '_ {
    node.children_with_tokens()
        .filter_map(|element| match element {
            SyntaxElement::Token(token)
                if !token.kind().is_trivia() && !matches!(token.kind(), K::Eof | K::Missing) =>
            {
                Some(token)
            }
            _ => None,
        })
}

pub(crate) fn identifiers(node: &SyntaxNode) -> impl Iterator<Item = SyntaxToken> + '_ {
    tokens(node).filter(|token| token.kind() == K::Ident)
}

pub(crate) fn spelling(node: &SyntaxNode) -> (&str, ByteSpan) {
    let text = node.text().trim();
    let start = node.range().start as usize + node.text().len() - node.text().trim_start().len();
    (
        text,
        ByteSpan {
            start,
            end: start + text.len(),
        },
    )
}

pub(crate) fn name(node: &SyntaxNode) -> Option<String> {
    Some(path(&ast::child(node)?))
}

pub(crate) fn path(name: &ast::Name) -> String {
    name.segments()
        .map(|token| token.text().to_owned())
        .collect::<Vec<_>>()
        .join("::")
}

pub(crate) fn contains(node: &SyntaxNode, byte: usize) -> bool {
    let span = bytes(node.range());
    span.start <= byte && byte <= span.end
}

pub(crate) fn ancestors(node: &SyntaxNode) -> impl Iterator<Item = &SyntaxNode> {
    std::iter::successors(Some(node), |node| node.parent())
}

pub(crate) fn context(index: &DocumentIndex, byte: usize) -> SyntaxNode {
    let mut node = index.parse().root();
    while let Some(child) = node.children().filter(|node| contains(node, byte)).last() {
        node = child;
    }
    node
}

pub(crate) fn argument_span(node: &SyntaxNode) -> Option<ByteSpan> {
    let mut delimiters = tokens(node);
    let open = delimiters.find(|token| token.kind() == K::LParen)?;
    let end = delimiters
        .find(|token| token.kind() == K::RParen)
        .map_or(node.range().end, |token| token.range().start);
    Some(ByteSpan {
        start: open.range().end as usize,
        end: end as usize,
    })
}

pub(crate) fn argument_key_position(
    node: &SyntaxNode,
    replace: ByteSpan,
    byte: usize,
) -> Option<bool> {
    let arguments = argument_span(node)?;
    if replace.start < arguments.start || byte > arguments.end || replace.end > arguments.end {
        return None;
    }
    if let Some(arg) = ast::children::<ast::Arg>(node).find(|arg| {
        let span = bytes(arg.syntax().range());
        span.start < span.end && span.start <= byte && byte <= span.end
    }) {
        if let Some(key) = arg.key().and_then(|key| key.identifier()) {
            return (bytes(key.range()) == replace).then_some(true);
        }
        let ast::Expr::Name(value) = arg.value()? else {
            return None;
        };
        return (spelling(value.syntax()).1 == replace).then_some(false);
    }
    argument_gap(node, replace, byte).then_some(false)
}

pub(crate) fn argument_gap(node: &SyntaxNode, replace: ByteSpan, byte: usize) -> bool {
    let Some(delimiter) = tokens(node)
        .filter(|token| {
            matches!(token.kind(), K::LParen | K::Comma)
                && token.range().end as usize <= replace.start
        })
        .last()
    else {
        return false;
    };
    let start = delimiter.range().end as usize;
    node.children_with_tokens().all(|element| {
        let span = bytes(element.range());
        span.end <= start
            || span.start >= byte
            || span.start == span.end
            || (element.kind().is_trivia() && (span.end <= byte || element.kind() == K::Whitespace))
    })
}

pub(crate) fn declaration_name(node: &SyntaxNode) -> Option<(String, ByteSpan)> {
    if let Some(name) = ast::child::<ast::Name>(node) {
        let (text, span) = spelling(name.syntax());
        return (!text.is_empty()).then(|| (path(&name), span));
    }
    if let Some(key) = ast::child::<ast::TokenKey>(node) {
        let token = key.spelling()?;
        let label = if token.kind() == K::Ident {
            token.text().to_owned()
        } else {
            fret_syntax::decode_string_literal(token.text())?
        };
        return Some((label, bytes(token.range())));
    }
    let token = match node.kind() {
        K::FnParam => ast::child::<ast::LocalBind>(node)?.identifier(),
        K::Param => {
            // The root spread parameter has a fixed name, represented as a direct token.
            identifiers(node).find(|token| token.text() == "root")
        }
        _ => ast::child::<ast::SurfaceKey>(node)?.identifier(),
    }?;
    Some((token.text().to_owned(), bytes(token.range())))
}

pub(crate) fn exported_parts(component: &ast::Component) -> impl Iterator<Item = SyntaxNode> + '_ {
    component.syntax().descendants().filter(|node| {
        ast::PartSpec::cast(node.clone()).is_some_and(|part| part.is_exported())
            || node.kind() == K::ExportPart
    })
}

pub(crate) fn outline(index: &DocumentIndex, source: &Source) -> Vec<DocumentSymbol> {
    let root = index.parse().root();
    if index.parse().revision() == Some("1") {
        return outline_children(&root, source);
    }
    let mut result = Vec::new();
    let mut head: Option<ByteSpan> = None;
    let mut last = 0;
    for item in root.children_with_tokens() {
        match item {
            SyntaxElement::Token(token) => match token.kind() {
                K::Semicolon | K::Newline => head = None,
                K::BlockComment if token.text().contains('\n') => head = None,
                kind if !kind.is_trivia() && !matches!(kind, K::Missing | K::Eof) => {
                    let span = bytes(token.range());
                    head.get_or_insert(span);
                    last = span.end;
                }
                _ => {}
            },
            SyntaxElement::Node(node) if node.kind() == K::TokenTreeGroup => {
                let Some(start) = head else { continue };
                if tokens(&node)
                    .next()
                    .is_some_and(|token| token.kind() == K::LBrace)
                {
                    let span = ByteSpan {
                        start: start.start,
                        end: node.range().end as usize,
                    };
                    if let Some(symbol) = outline_symbol(
                        source,
                        source.text()[start.start..last].trim().to_owned(),
                        SymbolKind::OBJECT,
                        span,
                        start,
                        Vec::new(),
                    ) {
                        result.push(symbol);
                    }
                    head = None;
                }
            }
            _ => {}
        }
    }
    result
}

fn outline_children(node: &SyntaxNode, source: &Source) -> Vec<DocumentSymbol> {
    node.children()
        .flat_map(|child| {
            let kind = match child.kind() {
                K::Component => SymbolKind::CLASS,
                K::Enum => SymbolKind::ENUM,
                K::Struct | K::TypeAlias => SymbolKind::STRUCT,
                K::EnumCase => SymbolKind::ENUM_MEMBER,
                K::Field | K::Param | K::SkinParam | K::Out | K::ThemeField => SymbolKind::FIELD,
                K::State | K::Computed | K::Extern => SymbolKind::VARIABLE,
                K::ConstDecl | K::TokenField => SymbolKind::CONSTANT,
                K::Event => SymbolKind::EVENT,
                K::Action | K::Choreo | K::FnDecl => SymbolKind::FUNCTION,
                K::Slot | K::ExportPart | K::ModPart => SymbolKind::OBJECT,
                K::PartSpec
                    if ast::PartSpec::cast(child.clone())
                        .is_some_and(|part| part.is_exported()) =>
                {
                    SymbolKind::OBJECT
                }
                K::ContextDecl
                | K::Tokens
                | K::TokenGroup
                | K::Theme
                | K::ThemeGroup
                | K::Skin
                | K::Keyframes
                | K::Keymap
                | K::ModOverride => SymbolKind::NAMESPACE,
                K::ComponentBody
                | K::CompParams
                | K::Node
                | K::NodeBody
                | K::Body
                | K::IfNode
                | K::ElseNode
                | K::MatchNode
                | K::NodeArm
                | K::ForNode
                | K::FillSlot
                | K::ModBody => return outline_children(&child, source),
                _ => return Vec::new(),
            };
            let Some((name, selection)) = declaration_name(&child) else {
                return Vec::new();
            };
            outline_symbol(
                source,
                name,
                kind,
                bytes(child.range()),
                selection,
                outline_children(&child, source),
            )
            .into_iter()
            .collect()
        })
        .collect()
}

#[allow(deprecated)]
fn outline_symbol(
    source: &Source,
    name: String,
    kind: SymbolKind,
    span: ByteSpan,
    selection: ByteSpan,
    children: Vec<DocumentSymbol>,
) -> Option<DocumentSymbol> {
    Some(DocumentSymbol {
        name,
        kind,
        range: range(source, span)?,
        selection_range: range(source, selection)?,
        detail: None,
        tags: None,
        deprecated: None,
        children: (!children.is_empty()).then_some(children),
    })
}
