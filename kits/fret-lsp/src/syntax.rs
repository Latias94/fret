use fret_syntax::{SyntaxElement, SyntaxKind as K, SyntaxNode, SyntaxToken, TextRange};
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
    let name = child(node, K::Name)?;
    Some(
        identifiers(&name)
            .map(|token| token.text().to_owned())
            .collect::<Vec<_>>()
            .join("::"),
    )
}

pub(crate) fn has_export(node: &SyntaxNode) -> bool {
    tokens(node)
        .next()
        .is_some_and(|token| token.text() == "export")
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

pub(crate) fn declaration_name(node: &SyntaxNode) -> Option<(String, ByteSpan)> {
    let key = match node.kind() {
        K::Template | K::Enum | K::Struct | K::TypeAlias => K::Name,
        K::Slot | K::StyleFact | K::ExportPart => K::SurfaceKey,
        K::TokenDefinition | K::TokenExport | K::TokenOverride => K::TokenPath,
        _ => {
            let token = match node.kind() {
                K::EnumCase | K::Field | K::FnParam => identifiers(node).next(),
                K::Param | K::Extern | K::Consume => identifiers(node)
                    .skip(1)
                    .find(|token| !matches!(token.text(), "inout" | "readonly" | "secret" | "as")),
                _ => identifiers(node).nth(1 + usize::from(has_export(node))),
            }?;
            return Some((token.text().to_owned(), bytes(token.range())));
        }
    };
    let key = child(node, key)?;
    let (name, site) = spelling(&key);
    (!name.is_empty()).then(|| (name.to_owned(), site))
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
                K::Template => SymbolKind::CLASS,
                K::Enum => SymbolKind::ENUM,
                K::Struct | K::TypeAlias => SymbolKind::STRUCT,
                K::EnumCase => SymbolKind::ENUM_MEMBER,
                K::Field | K::Param | K::Out | K::StyleFact => SymbolKind::FIELD,
                K::State | K::Computed | K::Extern => SymbolKind::VARIABLE,
                K::ConstDecl | K::TokenDefinition | K::TokenExport | K::TokenOverride => {
                    SymbolKind::CONSTANT
                }
                K::Event => SymbolKind::EVENT,
                K::Action | K::Choreo | K::FnDecl => SymbolKind::FUNCTION,
                K::Slot => SymbolKind::OBJECT,
                K::ContextDecl | K::Theme | K::Keyframes | K::Keymap => SymbolKind::NAMESPACE,
                K::Block | K::StandaloneBlock => return outline_children(&child, source),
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
