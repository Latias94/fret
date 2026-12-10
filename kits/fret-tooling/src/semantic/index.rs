use fret_syntax::{
    SyntaxElement, SyntaxKind as K, SyntaxNode, SyntaxToken, TextRange,
    ast::{self, AstNode},
};

use super::*;

pub(crate) fn child(node: &SyntaxNode, kind: K) -> Option<SyntaxNode> {
    node.children().find(|child| child.kind() == kind)
}

pub(crate) fn direct_tokens(node: &SyntaxNode) -> impl Iterator<Item = SyntaxToken> + '_ {
    node.children_with_tokens()
        .filter_map(|element| match element {
            SyntaxElement::Token(token) if !token.kind().is_trivia() => Some(token),
            _ => None,
        })
}

pub(crate) fn enclosing_node(
    root: &SyntaxNode,
    span: ByteSpan,
    matches: impl Fn(&SyntaxNode) -> bool,
) -> Option<SyntaxNode> {
    if span.start >= span.end {
        return None;
    }
    let mut node = root.clone();
    loop {
        let next = node.children().find(|child| {
            let range = bytes(child.range());
            range.start <= span.start && span.end <= range.end
        });
        let Some(child) = next else { break };
        node = child;
    }
    std::iter::successors(Some(&node), |node| node.parent())
        .find(|node| matches(node))
        .cloned()
}

pub fn documentation(node: &SyntaxNode) -> Option<String> {
    let comments = node.leading_doc_comments();
    (!comments.is_empty()).then(|| {
        comments
            .iter()
            .map(|comment| {
                let text = comment.text().strip_prefix("///").unwrap_or_default();
                text.strip_prefix(' ').unwrap_or(text)
            })
            .collect::<Vec<_>>()
            .join("\n")
    })
}

pub fn deprecation(node: &SyntaxNode) -> Option<Deprecation> {
    let suffix = child(node, K::DeclSuffix)?;
    let payload = child(&suffix, K::DirectivePayload)?;
    let field = |field_name| {
        let field = directive_field(&payload, K::DeprecatedField, field_name)?;
        let token = string_token(&field)?;
        fret_syntax::decode_string_literal(token.text())
    };
    Some(Deprecation {
        note: field("note"),
        since: field("since"),
    })
}

fn visibility(node: &SyntaxNode) -> Visibility {
    if let Some(visibility) = child(node, K::PackageVisibility) {
        if has_word(&visibility, "package") {
            Visibility::Package
        } else {
            Visibility::Public
        }
    } else if matches!(node.kind(), K::PartSpec | K::ExportPart) && has_word(node, "export") {
        Visibility::Public
    } else {
        Visibility::Private
    }
}

pub(super) fn identifier(node: &SyntaxNode, nth: usize) -> Option<SyntaxToken> {
    direct_tokens(node)
        .filter(|token| token.kind() == K::Ident)
        .nth(nth)
}

pub(super) fn ancestor(node: &SyntaxNode, kind: K) -> Option<&SyntaxNode> {
    std::iter::successors(node.parent(), |parent| parent.parent())
        .find(|parent| parent.kind() == kind)
}

pub(crate) fn key(node: &SyntaxNode) -> Option<SyntaxNode> {
    child(node, K::SurfaceKey)
}

pub(crate) fn trimmed(node: &SyntaxNode) -> (&str, TextRange) {
    let text = node.text().trim();
    let leading = node.text().len() - node.text().trim_start().len();
    let start = node.range().start + leading as u32;
    (text, TextRange::new(start, start + text.len() as u32))
}

pub(crate) fn name(node: &SyntaxNode) -> Option<String> {
    qualified_name(&child(node, K::Name)?)
}

fn qualified_name(node: &SyntaxNode) -> Option<String> {
    let segments: Vec<_> = direct_tokens(node)
        .filter(|token| token.kind() == K::Ident)
        .map(|token| token.text().to_owned())
        .collect();
    (!segments.is_empty()).then(|| segments.join("::"))
}

fn named_token(node: &SyntaxNode, nth: usize) -> Option<SyntaxToken> {
    identifier(
        &node
            .children()
            .filter(|node| node.kind() == K::Name)
            .nth(nth)?,
        0,
    )
}

fn has_word(node: &SyntaxNode, word: &str) -> bool {
    direct_tokens(node).any(|token| token.kind() == K::Ident && token.text() == word)
}

pub(super) use fret_syntax::is_value_name as is_surface_key;

fn scope_of(node: &SyntaxNode, kinds: &[K]) -> ByteSpan {
    std::iter::successors(node.parent(), |parent| parent.parent())
        .find(|parent| kinds.contains(&parent.kind()))
        .map_or_else(|| bytes(node.range()), |parent| bytes(parent.range()))
}

const COMPONENT_SCOPE: &[K] = &[K::Component, K::Module];
const MODULE_SCOPE: &[K] = &[K::Module];
const LEXICAL_SCOPES: &[K] = &[
    K::PureBlock,
    K::SkinBody,
    K::SkinLeafBody,
    K::WhenBlock,
    K::Handler,
    K::Body,
    K::NodeBody,
    K::ComponentBody,
    K::Module,
];

impl DocumentIndex {
    pub(super) fn collect(&mut self) {
        if self.parse.revision() != Some("1") {
            return;
        }
        let root = self.parse.root();
        for node in root.descendants() {
            if node.kind() != K::ErrorNode && ancestor(&node, K::ErrorNode).is_none() {
                self.collect_node(&node);
            }
        }
        self.symbols.sort_by_key(|symbol| symbol.span.bytes);
        self.references
            .sort_by_key(|reference| reference.span.bytes);
    }

    fn collect_node(&mut self, node: &SyntaxNode) {
        use ReferenceKind as R;
        use SymbolKind as S;
        let declaration = match node.kind() {
            K::Component => Some((S::Template, MODULE_SCOPE)),
            K::Enum => Some((S::Enum, MODULE_SCOPE)),
            K::Struct => Some((S::Record, MODULE_SCOPE)),
            K::TypeAlias => Some((S::TypeAlias, MODULE_SCOPE)),
            K::Skin => Some((S::Skin, MODULE_SCOPE)),
            K::Theme => Some((S::Theme, MODULE_SCOPE)),
            K::Tokens => Some((S::TokenSchema, MODULE_SCOPE)),
            K::Keyframes => Some((S::Keyframes, MODULE_SCOPE)),
            K::Keymap => Some((S::Keymap, MODULE_SCOPE)),
            K::ContextDecl => Some((S::Context, MODULE_SCOPE)),
            K::ConstDecl => Some((S::Constant, MODULE_SCOPE)),
            K::FnDecl => Some((S::Function, MODULE_SCOPE)),
            K::EnumCase => Some((S::EnumCase, &[K::Enum][..])),
            K::Param => Some((S::Param, COMPONENT_SCOPE)),
            K::SkinParam => Some((S::Param, &[K::Skin][..])),
            K::State => Some((S::State, COMPONENT_SCOPE)),
            K::Computed => Some((S::Computed, COMPONENT_SCOPE)),
            K::Extern => Some((S::Extern, MODULE_SCOPE)),
            K::Action => Some((S::Action, MODULE_SCOPE)),
            K::Event => Some((S::Event, COMPONENT_SCOPE)),
            K::Out => Some((S::Output, COMPONENT_SCOPE)),
            _ => None,
        };
        if let Some((kind, scopes)) = declaration
            && let Some(token) = named_token(node, 0)
        {
            self.declare(node, kind, &token, scope_of(node, scopes));
        }
        match node.kind() {
            K::Import | K::Reexport => self.collect_import(node),
            K::Tokens => {
                if let Some(alias) = named_token(node, 1) {
                    self.declare(node, S::TokenAlias, &alias, scope_of(node, MODULE_SCOPE));
                }
            }
            K::TypeParams => {
                if let Some(owner) = node.parent() {
                    for token in direct_tokens(node).filter(|token| token.kind() == K::Ident) {
                        self.declare(node, S::TypeParameter, &token, bytes(owner.range()));
                    }
                }
            }
            K::Field | K::Slot => {
                if let Some(key) = key(node).and_then(|key| identifier(&key, 0)) {
                    let (kind, scope) = if node.kind() == K::Slot {
                        (S::Slot, scope_of(node, COMPONENT_SCOPE))
                    } else {
                        (S::Field, scope_of(node, &[K::Struct]))
                    };
                    self.declare(node, kind, &key, scope);
                }
            }
            K::LocalBind => self.collect_binder(node),
            K::Consume => {
                if let Some(alias) = named_token(node, 1) {
                    self.declare(
                        node,
                        S::Local,
                        &alias,
                        after(node, scope_of(node, LEXICAL_SCOPES)),
                    );
                }
            }
            K::Ref => {
                if let Some(token) = identifier(node, 0) {
                    if node
                        .parent()
                        .is_some_and(|parent| matches!(parent.kind(), K::Node | K::SlotHeadArg))
                    {
                        self.declare(node, S::Handle, &token, scope_of(node, COMPONENT_SCOPE));
                    } else {
                        self.reference(R::Handle, token.text(), None, token.range(), None);
                    }
                }
            }
            K::Name => self.collect_name(node),
            K::VariantName => self.qualified_reference(R::EnumCase, node),
            K::Actual => {
                if let Some(key) = key(node).and_then(|key| identifier(&key, 0)) {
                    self.reference(
                        R::Param,
                        key.text(),
                        None,
                        key.range(),
                        ancestor(node, K::Node).and_then(name),
                    );
                }
            }
            K::Arg => {
                let owner = node.parent().and_then(|parent| match parent.kind() {
                    K::SkinSpread => name(parent),
                    K::CallExpr if skin_expression(parent) => name(parent),
                    _ => None,
                });
                if let (Some(owner), Some(key)) =
                    (owner, key(node).and_then(|key| identifier(&key, 0)))
                {
                    self.reference(R::Param, key.text(), None, key.range(), Some(owner));
                }
            }
            K::EventKey => {
                if let Some(token) = identifier(node, 0) {
                    self.reference(
                        R::Event,
                        token.text(),
                        None,
                        token.range(),
                        ancestor(node, K::Node).and_then(name),
                    );
                }
            }
            K::FillSlot => {
                if let Some(key) = key(node).and_then(|node| identifier(&node, 0)) {
                    self.reference(
                        R::Slot,
                        key.text(),
                        None,
                        key.range(),
                        ancestor(node, K::Node).and_then(name),
                    );
                }
            }
            K::PostfixField => {
                if let Some(handle) = child(node, K::Ref).and_then(|node| identifier(&node, 0))
                    && let Some(member) = direct_tokens(node).find(|token| token.kind() == K::Ident)
                {
                    self.reference(
                        R::Output,
                        member.text(),
                        None,
                        member.range(),
                        Some(format!("&{}", handle.text())),
                    );
                }
            }
            K::TokenPath
                if node
                    .parent()
                    .is_some_and(|parent| parent.kind() == K::Query) =>
            {
                self.collect_query(node)
            }
            K::TokenField | K::TokenGroup | K::ThemeField | K::ThemeGroup => {
                self.collect_token_key(node)
            }
            K::PartSpec | K::ExportPart => self.collect_part(node),
            K::OverridePart | K::ModPart => {
                if let Some(key) = key(node).and_then(|key| identifier(&key, 0)) {
                    let owner = ancestor(node, K::ModOverride)
                        .and_then(name)
                        .or_else(|| ancestor(node, K::Node).and_then(name));
                    self.reference(R::PublicPart, key.text(), None, key.range(), owner);
                }
            }
            _ => {}
        }
        self.collect_construct(node);
    }

    fn collect_name(&mut self, node: &SyntaxNode) {
        use ReferenceKind as R;
        let Some(parent) = node.parent() else { return };
        let kind = match parent.kind() {
            K::Node | K::ModOverride => R::Node,
            K::WrapsClause => R::Node,
            K::NameExpr | K::CallExpr => expression_reference(parent),
            K::TypeExpr => R::Type,
            K::SkinSpread => R::Skin,
            K::EmitOp => {
                let mut tokens = direct_tokens(node).filter(|token| token.kind() == K::Ident);
                if tokens.next().is_some_and(|token| token.text() == "self")
                    && let Some(event) = tokens.next()
                {
                    self.reference(R::Event, event.text(), None, event.range(), None);
                    return;
                }
                R::Action
            }
            K::Writable => R::Write,
            K::Consume | K::Provide => {
                if child(parent, K::Name).is_none_or(|name| name.range() != node.range()) {
                    return;
                }
                R::Context
            }
            K::EdgeState => R::EnumCase,
            K::Track => R::Keyframes,
            K::Theme => {
                let mut names = parent.children().filter(|node| node.kind() == K::Name);
                match names.position(|name| name.range() == node.range()) {
                    Some(1) => R::TokenRoot,
                    Some(2) => R::Theme,
                    _ => return,
                }
            }
            _ => return,
        };
        self.qualified_reference(kind, node);
    }

    fn collect_binder(&mut self, node: &SyntaxNode) {
        use SymbolKind as S;
        let Some(token) = identifier(node, 0).filter(|token| token.text() != "_") else {
            return;
        };
        let Some(owner) =
            std::iter::successors(node.parent(), |parent| parent.parent()).find(|node| {
                matches!(
                    node.kind(),
                    K::Let
                        | K::PureAlias
                        | K::FnParam
                        | K::BindField
                        | K::FillArg
                        | K::ForNode
                        | K::IfLet
                        | K::NodeArm
                        | K::ValueArm
                        | K::HandlerArm
                )
            })
        else {
            return;
        };
        let (kind, scope) = match owner.kind() {
            K::PureAlias => (S::Constant, scope_of(owner, MODULE_SCOPE)),
            K::Let => (S::Local, after(owner, scope_of(owner, LEXICAL_SCOPES))),
            K::FnParam => (S::Local, scope_of(owner, &[K::FnDecl])),
            K::BindField => (S::Local, after(owner, scope_of(owner, &[K::On]))),
            K::FillArg => (S::SlotBinding, scope_of(owner, &[K::FillSlot])),
            K::ForNode => {
                let Some(source) = child(owner, K::ForSource) else {
                    return;
                };
                let scope = direct_tokens(&source)
                    .find(|token| token.text() == "key")
                    .map_or(source.range().end, |key| key.range().end);
                (
                    S::Local,
                    ByteSpan {
                        start: scope as usize,
                        end: owner.range().end as usize,
                    },
                )
            }
            K::IfLet => {
                let Some(body) = owner
                    .parent()
                    .and_then(SyntaxNode::parent)
                    .and_then(|branch| {
                        child(branch, K::Body).or_else(|| child(branch, K::Handler))
                    })
                else {
                    return;
                };
                (S::Local, bytes(body.range()))
            }
            _ => (S::Local, bytes(owner.range())),
        };
        let scope = if matches!(owner.kind(), K::NodeArm | K::ValueArm | K::HandlerArm) {
            let Some(pattern) = child(owner, K::Pattern) else {
                return;
            };
            after(&pattern, bytes(owner.range()))
        } else {
            scope
        };
        self.declare(owner, kind, &token, scope);
    }

    fn collect_import(&mut self, node: &SyntaxNode) {
        let alias = named_token(node, 0);
        if let Some(token) = &alias {
            self.declare(
                node,
                SymbolKind::ImportAlias,
                token,
                scope_of(node, MODULE_SCOPE),
            );
        }
        let Some(path) = string_token(node) else {
            return;
        };
        let (Some(path_text), Some(span)) = (
            fret_syntax::decode_string_literal(path.text()),
            self.span(path.range()),
        ) else {
            return;
        };
        let selection = child(node, K::ImportList).map(|list| {
            list.children()
                .filter_map(|item| {
                    let name = named_token(&item, 0)?;
                    self.reference(
                        ReferenceKind::ImportItem,
                        name.text(),
                        None,
                        name.range(),
                        None,
                    );
                    let alias = named_token(&item, 1).and_then(|alias| {
                        self.declare(
                            &item,
                            SymbolKind::SelectiveAlias,
                            &alias,
                            scope_of(&item, MODULE_SCOPE),
                        );
                        self.span(alias.range())
                    });
                    Some(ImportSelection {
                        name: name.text().to_owned(),
                        span: self.span(name.range())?,
                        alias,
                    })
                })
                .collect()
        });
        let visibility = visibility(node);
        self.imports.push(Import {
            path: path_text,
            span,
            alias: alias.map(|token| token.text().to_owned()),
            scope: scope_of(node, MODULE_SCOPE),
            exported: visibility != Visibility::Private,
            visibility,
            selection,
        });
    }

    fn collect_part(&mut self, node: &SyntaxNode) {
        let mut keys = node
            .children()
            .filter(|node| node.kind() == K::SurfaceKey)
            .filter_map(|key| identifier(&key, 0));
        if let Some(public) = keys.next() {
            let kind = if visibility(node) == Visibility::Public {
                SymbolKind::PublicPart
            } else {
                SymbolKind::PrivatePart
            };
            self.declare(node, kind, &public, scope_of(node, COMPONENT_SCOPE));
            if let Some(inner) = keys.next() {
                self.reference(
                    ReferenceKind::PartExport,
                    inner.text(),
                    None,
                    inner.range(),
                    ancestor(node, K::Node).and_then(name),
                );
            }
        }
    }

    fn collect_query(&mut self, node: &SyntaxNode) {
        let Some(path) = ast::TokenPath::cast(node.clone()) else {
            return;
        };
        let Some(owner) = qualified_name(node) else {
            return;
        };
        self.qualified_reference(ReferenceKind::TokenRoot, node);
        let mut label = String::new();
        for segment in path.segments() {
            let token = match segment {
                ast::TokenSegment::Field(key) => key.identifier(),
                ast::TokenSegment::StringIndex(token) => Some(token),
            };
            let Some(token) = token else { return };
            let Some(segment) = normalized_key(&token) else {
                return;
            };
            push_token_segment(&mut label, &segment);
            self.reference(
                ReferenceKind::Token,
                &label,
                None,
                token.range(),
                Some(owner.clone()),
            );
        }
    }

    fn collect_token_key(&mut self, node: &SyntaxNode) {
        let mut chain = Vec::new();
        let mut owner = None;
        for parent in std::iter::successors(Some(node), |parent| parent.parent()) {
            if matches!(parent.kind(), K::Tokens | K::Theme) {
                owner = Some(parent);
                break;
            }
            let Some(key) = child(parent, K::TokenKey)
                .and_then(ast::TokenKey::cast)
                .and_then(|key| key.spelling())
            else {
                return;
            };
            chain.push(key);
        }
        let (Some(owner), Some(last)) = (owner, chain.first()) else {
            return;
        };
        let mut label = String::new();
        for key in chain.iter().rev() {
            let Some(segment) = normalized_key(key) else {
                return;
            };
            push_token_segment(&mut label, &segment);
        }
        if owner.kind() == K::Tokens {
            self.symbol(
                node,
                SymbolKind::Token,
                &label,
                last.range(),
                bytes(owner.range()),
            );
        } else if let Some(schema) = owner
            .children()
            .filter(|child| child.kind() == K::Name)
            .nth(1)
            .and_then(|schema| qualified_name(&schema))
        {
            self.reference(
                ReferenceKind::Token,
                &label,
                None,
                last.range(),
                Some(schema),
            );
        }
    }

    fn collect_construct(&mut self, node: &SyntaxNode) {
        if ast::Item::cast(node.clone()).is_none()
            && !matches!(
                node.kind(),
                K::Param
                    | K::SkinParam
                    | K::Actual
                    | K::Binding
                    | K::PlaceField
                    | K::PlaceIndex
                    | K::EnumCase
                    | K::Field
                    | K::TypeParams
                    | K::Edge
                    | K::PartSpec
                    | K::TokenPath
                    | K::TokenField
                    | K::TokenGroup
                    | K::ThemeField
                    | K::ThemeGroup
                    | K::Query
                    | K::DirectiveAttachment
                    | K::DeclSuffix
                    | K::Ref
            )
        {
            return;
        }
        let Some(span) = self.span(node.range()) else {
            return;
        };
        let named = key(node)
            .or_else(|| child(node, K::Name))
            .or_else(|| child(node, K::TokenKey));
        let (name, name_span) = if let Some(key) = named {
            let (text, range) = trimmed(&key);
            (Some(text.to_owned()), self.span(range))
        } else if matches!(node.kind(), K::TokenPath | K::Ref) {
            let (text, range) = trimmed(node);
            (Some(text.to_owned()), self.span(range))
        } else {
            (None, None)
        };
        self.constructs.push(Construct {
            kind: node.kind(),
            span,
            name,
            name_span,
        });
    }

    fn qualified_reference(&mut self, kind: ReferenceKind, node: &SyntaxNode) {
        let tokens = direct_tokens(node)
            .filter(|token| token.kind() == K::Ident)
            .collect::<Vec<_>>();
        let Some((last, namespaces)) = tokens.split_last() else {
            return;
        };
        let mut qualifier = None;
        for (index, token) in namespaces.iter().enumerate() {
            let type_owner = index + 1 == namespaces.len()
                && matches!(
                    kind,
                    ReferenceKind::EnumCase | ReferenceKind::Value | ReferenceKind::Call
                )
                && token.text().starts_with(|c: char| c.is_ascii_uppercase());
            self.reference(
                if type_owner {
                    ReferenceKind::TypeQualifier
                } else {
                    ReferenceKind::ImportAlias
                },
                token.text(),
                qualifier.clone(),
                token.range(),
                None,
            );
            qualifier = Some(qualifier.map_or_else(
                || token.text().to_owned(),
                |prefix| format!("{prefix}::{}", token.text()),
            ));
        }
        self.reference(kind, last.text(), qualifier, last.range(), None);
    }

    fn declare(
        &mut self,
        node: &SyntaxNode,
        kind: SymbolKind,
        token: &SyntaxToken,
        scope: ByteSpan,
    ) {
        self.symbol(node, kind, token.text(), token.range(), scope);
    }

    fn symbol(
        &mut self,
        node: &SyntaxNode,
        kind: SymbolKind,
        name: &str,
        range: TextRange,
        scope: ByteSpan,
    ) {
        if !name.is_empty()
            && let (Some(span), Some(declaration)) = (self.span(range), self.span(node.range()))
        {
            let visibility = visibility(node);
            self.symbols.push(Symbol {
                name: name.to_owned(),
                kind,
                span,
                declaration,
                scope,
                exported: visibility != Visibility::Private,
                visibility,
                documentation: documentation(node),
                deprecation: deprecation(node),
            });
        }
    }

    fn reference(
        &mut self,
        kind: ReferenceKind,
        name: &str,
        qualifier: Option<String>,
        range: TextRange,
        owner: Option<String>,
    ) {
        if !name.is_empty()
            && let Some(span) = self.span(range)
        {
            self.references.push(Reference {
                name: name.to_owned(),
                qualifier,
                kind,
                span,
                owner,
            });
        }
    }
}

fn after(node: &SyntaxNode, mut scope: ByteSpan) -> ByteSpan {
    scope.start = node.range().end as usize;
    scope
}

fn skin_expression(value: &SyntaxNode) -> bool {
    let Some(parent) = value.parent() else {
        return false;
    };
    let site = if parent.kind() == K::Binding {
        parent.parent()
    } else {
        Some(parent)
    };
    site.filter(|site| matches!(site.kind(), K::Actual | K::Property))
        .and_then(key)
        .is_some_and(|key| trimmed(&key).0 == "skin")
}

fn expression_reference(value: &SyntaxNode) -> ReferenceKind {
    use ReferenceKind as R;
    if skin_expression(value) {
        return R::Skin;
    }
    let mut containers = std::iter::successors(value.parent(), |parent| parent.parent());
    let wrapper = containers.next();
    if let Some(field) = wrapper
        .into_iter()
        .chain(containers)
        .find(|node| !matches!(node.kind(), K::ListExpr | K::ListSpread))
    {
        let directive = field.parent().and_then(SyntaxNode::parent).and_then(key);
        let field_key = key(field);
        if let (Some(directive), Some(field_key)) = (directive, field_key) {
            match (trimmed(&directive).0, trimmed(&field_key).0) {
                ("theme", "apply") => {
                    return if wrapper.is_some_and(|node| node.kind() == K::ListSpread) {
                        R::Constant
                    } else {
                        R::Theme
                    };
                }
                ("animation", "frames") => return R::Keyframes,
                ("bounded", "max")
                | (
                    "virtual",
                    "capacity" | "rows" | "cols" | "overscan" | "frozen_rows" | "frozen_cols",
                ) => return R::Constant,
                _ => {}
            }
        }
    }
    if value.kind() == K::CallExpr {
        R::Call
    } else {
        R::Value
    }
}

fn directive_field(payload: &SyntaxNode, kind: K, name: &str) -> Option<SyntaxNode> {
    payload
        .children()
        .find(|child| child.kind() == kind && key(child).is_some_and(|key| trimmed(&key).0 == name))
}

fn normalized_key(token: &SyntaxToken) -> Option<String> {
    if token.kind() == K::Ident {
        Some(token.text().to_owned())
    } else {
        fret_syntax::decode_string_literal(token.text())
    }
}

fn push_token_segment(path: &mut String, segment: &str) {
    if is_surface_key(segment) {
        if !path.is_empty() {
            path.push('.');
        }
        path.push_str(segment);
    } else {
        path.push('[');
        path.push_str(&format!("{segment:?}"));
        path.push(']');
    }
}

pub(super) fn replace_token_segment(path: &str, spelling: &str, name: &str) -> Option<String> {
    let segment = fret_syntax::decode_string_literal(spelling);
    let mut suffix = String::new();
    push_token_segment(&mut suffix, segment.as_deref().unwrap_or(spelling));
    let prefix = path.strip_suffix(&suffix)?.trim_end_matches('.');
    let mut path = prefix.to_owned();
    push_token_segment(&mut path, name);
    Some(path)
}

fn string_token(node: &SyntaxNode) -> Option<SyntaxToken> {
    direct_tokens(node).find(|token| matches!(token.kind(), K::String | K::Raw))
}
