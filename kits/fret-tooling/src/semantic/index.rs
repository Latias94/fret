use std::cell::OnceCell;

use fret_syntax::{
    ParseLimits, SyntaxElement, SyntaxKind as K, SyntaxNode, SyntaxToken, TextRange,
    ast::{AstNode, On},
    lexer::{LexToken, lex},
};

use super::*;

pub(crate) fn child(node: &SyntaxNode, kind: K) -> Option<SyntaxNode> {
    node.children().find(|child| child.kind() == kind)
}

pub(super) fn direct_tokens(node: &SyntaxNode) -> impl Iterator<Item = SyntaxToken> + '_ {
    node.children_with_tokens()
        .filter_map(|element| match element {
            SyntaxElement::Token(token) if !token.kind().is_trivia() => Some(token),
            _ => None,
        })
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
    let annotation = node.children().find(|attachment| {
        attachment.kind() == K::DirectiveAttachment
            && key(attachment).is_some_and(|key| trimmed(&key).0 == "deprecated")
    })?;
    let payload = child(&annotation, K::DirectivePayload);
    let field = |name| {
        let token = string_token(&directive_field(payload.as_ref()?, name)?)?;
        fret_syntax::decode_string_literal(token.text())
    };
    let shorthand = || {
        let tokens = payload_tokens(payload.as_ref()?);
        let [token] = tokens.as_slice() else {
            return None;
        };
        fret_syntax::decode_string_literal(token.text())
    };
    Some(Deprecation {
        note: field("note").or_else(shorthand),
        since: field("since"),
    })
}

fn visibility(node: &SyntaxNode) -> Visibility {
    if direct_tokens(node)
        .next()
        .is_none_or(|token| token.text() != "export")
    {
        Visibility::Private
    } else if child(node, K::PackageVisibility).is_some() {
        Visibility::Package
    } else {
        Visibility::Public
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
    let node = child(node, K::Name)?;
    let segments: Vec<_> = direct_tokens(&node)
        .filter(|token| token.kind() == K::Ident)
        .map(|token| token.text().to_owned())
        .collect();
    (!segments.is_empty()).then(|| segments.join("::"))
}

pub(super) fn selector_name(node: &SyntaxNode) -> Option<String> {
    let segments: Vec<_> = node
        .children()
        .filter(|node| node.kind() == K::SelectorName)
        .filter_map(|node| identifier(&node, 0))
        .map(|token| token.text().to_owned())
        .collect();
    (!segments.is_empty()).then(|| segments.join("::"))
}

fn path_name(node: &SyntaxNode) -> Option<String> {
    // Canonical segment representation keeps a quoted segment containing a dot
    // distinct from two separate segments.
    let mut segments = Vec::new();
    for element in node.children_with_tokens() {
        match element {
            SyntaxElement::Node(node) if node.kind() == K::SurfaceKey => {
                let (segment, _) = trimmed(&node);
                if segment.is_empty() {
                    return None;
                }
                segments.push(segment.to_owned());
            }
            SyntaxElement::Token(token) if matches!(token.kind(), K::String | K::Raw) => {
                segments.push(fret_syntax::decode_string_literal(token.text())?);
            }
            _ => {}
        }
    }
    let mut segments = segments.into_iter();
    let mut result = segments.next()?;
    for segment in segments {
        if is_surface_key(&segment) {
            result.push('.');
            result.push_str(&segment);
        } else {
            result.push('[');
            result.push_str(&serde_json::to_string(&segment).ok()?);
            result.push(']');
        }
    }
    Some(result)
}

pub(super) fn is_surface_key(text: &str) -> bool {
    text.as_bytes().first().is_some_and(u8::is_ascii_lowercase)
        && text.split('-').all(|segment| {
            !segment.is_empty()
                && segment
                    .bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
        })
}

fn scope_of(node: &SyntaxNode, kinds: &[K]) -> ByteSpan {
    std::iter::successors(node.parent(), |parent| parent.parent())
        .find(|parent| kinds.contains(&parent.kind()))
        .map_or_else(|| bytes(node.range()), |parent| bytes(parent.range()))
}

impl DocumentIndex {
    pub(super) fn collect(&mut self) {
        let root = self.parse.root();
        let motion_tokens = OnceCell::new();
        for node in root.descendants() {
            if ancestor(&node, K::ErrorNode).is_some() || ancestor(&node, K::OpaqueTree).is_some() {
                continue;
            }
            self.collect_node(&node, &motion_tokens);
        }
        self.symbols.sort_by_key(|symbol| symbol.span.bytes);
        self.references
            .sort_by_key(|reference| reference.span.bytes);
    }

    fn collect_node(&mut self, node: &SyntaxNode, motion_tokens: &OnceCell<Vec<LexToken>>) {
        use ReferenceKind as R;
        use SymbolKind as S;
        match node.kind() {
            K::Import => self.collect_import(node),
            K::Template | K::Enum | K::Struct | K::TypeAlias => {
                if let Some(token) = child(node, K::Name).and_then(|name| identifier(&name, 0)) {
                    let kind = match node.kind() {
                        K::Template => S::Template,
                        K::Enum => S::Enum,
                        K::Struct => S::Record,
                        _ => S::TypeAlias,
                    };
                    self.symbol(node, kind, token.text(), token.range(), &[K::Module]);
                }
            }
            K::TypeParams => {
                if let Some(owner) = node.parent() {
                    for token in direct_tokens(node).filter(|token| token.kind() == K::Ident) {
                        self.symbol_in_scope(
                            node,
                            S::TypeParameter,
                            token.text(),
                            token.range(),
                            bytes(owner.range()),
                        );
                    }
                }
            }
            K::EnumCase | K::Field | K::Event | K::Out | K::Let | K::FnParam => {
                let (kind, nth) = match node.kind() {
                    K::EnumCase => (S::EnumCase, 0),
                    K::Field => (S::Field, 0),
                    K::Event => (S::Event, 1),
                    K::Out => (S::Output, 1),
                    K::FnParam => (S::Local, 0),
                    _ => (S::Local, 1),
                };
                if let Some(token) = identifier(node, nth).filter(|token| token.text() != "_") {
                    let mut scope = scope_of(
                        node,
                        match node.kind() {
                            K::EnumCase | K::Field => &[K::Enum, K::Struct],
                            K::FnParam => &[K::FnDecl],
                            K::Let => LEXICAL_SCOPES,
                            _ => &[K::Template, K::Module],
                        },
                    );
                    if node.kind() == K::Let {
                        scope.start = node.range().end as usize;
                    }
                    self.symbol_in_scope(node, kind, token.text(), token.range(), scope);
                }
            }
            K::StyleFact => {
                if let Some(key) = key(node) {
                    let (text, range) = trimmed(&key);
                    self.symbol(node, S::StyleFact, text, range, &[K::Module]);
                }
            }
            K::Param | K::State | K::Computed | K::Extern | K::Action => {
                let kind = match node.kind() {
                    K::Param => S::Param,
                    K::State => S::State,
                    K::Computed => S::Computed,
                    K::Extern => S::Extern,
                    _ => S::Action,
                };
                if let Some(token) = direct_tokens(node)
                    .filter(|token| token.kind() == K::Ident)
                    .skip(1)
                    .find(|token| !matches!(token.text(), "inout" | "readonly" | "secret"))
                {
                    self.symbol(
                        node,
                        kind,
                        token.text(),
                        token.range(),
                        &[K::Template, K::Module],
                    );
                }
            }
            K::Theme
            | K::LayerBlock
            | K::Keyframes
            | K::Keymap
            | K::ContextDecl
            | K::ConstDecl
            | K::FnDecl => {
                let kind = match node.kind() {
                    K::Theme => S::Theme,
                    K::LayerBlock => S::Layer,
                    K::Keyframes => S::Keyframes,
                    K::Keymap => S::Keymap,
                    K::ContextDecl => S::Context,
                    K::ConstDecl => S::Constant,
                    _ => S::Function,
                };
                let nth = 1 + usize::from(visibility(node) != Visibility::Private);
                if let Some(token) = identifier(node, nth) {
                    self.symbol(
                        node,
                        kind,
                        token.text(),
                        token.range(),
                        &[K::Theme, K::Module],
                    );
                }
            }
            K::Slot => {
                if let Some(key) = key(node) {
                    let (text, range) = trimmed(&key);
                    self.symbol(node, S::Slot, text, range, &[K::Template, K::Module]);
                }
                self.collect_slot_bindings(node);
            }
            K::ForNode => {
                let mut scope = bytes(node.range());
                if let Some(key) = direct_tokens(node).find(|token| token.text() == "key") {
                    scope.start = key.range().end as usize;
                }
                for token in direct_tokens(node)
                    .skip(1)
                    .take_while(|token| {
                        matches!(token.kind(), K::Ident | K::Comma) && token.text() != "in"
                    })
                    .filter(|token| token.kind() == K::Ident && token.text() != "_")
                {
                    self.symbol_in_scope(node, S::Local, token.text(), token.range(), scope);
                }
            }
            K::On => {
                if let Some(binder) = On::cast(node.clone()).and_then(|on| on.payload_binder()) {
                    self.symbol_in_scope(
                        node,
                        S::Local,
                        binder.text(),
                        binder.range(),
                        bytes(node.range()),
                    );
                }
            }
            K::Provide | K::Consume => {
                if let Some(token) = string_token(node) {
                    self.string_reference(R::Context, token.text(), token.range());
                }
                if node.kind() == K::Consume
                    && let Some(alias) = direct_tokens(node)
                        .skip_while(|token| token.text() != "as")
                        .nth(1)
                    && alias.kind() == K::Ident
                {
                    let mut scope = scope_of(node, LEXICAL_SCOPES);
                    scope.start = node.range().end as usize;
                    self.symbol_in_scope(node, S::Local, alias.text(), alias.range(), scope);
                }
            }
            K::Ref => {
                if let Some(token) = identifier(node, 0) {
                    if node.parent().is_some_and(|parent| {
                        parent.kind() == K::Node
                            || (parent.kind() == K::SlotHeadArg
                                && identifier(parent, 0)
                                    .is_some_and(|name| name.text() == "handle"))
                    }) {
                        self.symbol(
                            node,
                            S::Handle,
                            token.text(),
                            token.range(),
                            &[K::Template, K::Module],
                        );
                    } else {
                        self.reference(R::Handle, token.text(), None, token.range(), None);
                    }
                }
            }
            K::Name => {
                let Some(parent) = node.parent() else { return };
                let kind = match parent.kind() {
                    K::Node => R::Node,
                    K::NameExpr => theme_application_reference(parent).unwrap_or(R::Value),
                    K::CallExpr => R::Call,
                    K::TypeExpr => R::Type,
                    K::EmitOp => R::Action,
                    K::Provide | K::Consume => R::Context,
                    K::Case | K::Edge => R::EnumCase,
                    K::DirectiveField => {
                        let Some(kind) = directive_field_reference(parent) else {
                            return;
                        };
                        kind
                    }
                    _ => return,
                };
                let tokens: Vec<_> = direct_tokens(node)
                    .filter(|token| token.kind() == K::Ident)
                    .collect();
                self.qualified_reference(kind, &tokens);
            }
            K::LiteralExpr if theme_application_reference(node) == Some(R::Theme) => {
                self.motion_reference(R::Theme, node);
            }
            K::Selector | K::FlatSelector => {
                let names: Vec<_> = node
                    .children()
                    .filter(|node| node.kind() == K::SelectorName)
                    .filter_map(|name| identifier(&name, 0))
                    .collect();
                self.qualified_reference(R::Selector, &names);
            }
            K::Writable => {
                if let Some(token) = identifier(node, 0) {
                    self.reference(R::Write, token.text(), None, token.range(), None);
                }
            }
            K::Actual => {
                if child(node, K::Binding).is_some()
                    && let Some(token) = identifier(node, 0)
                {
                    self.reference(
                        R::Param,
                        token.text(),
                        None,
                        token.range(),
                        ancestor(node, K::Node).and_then(name),
                    );
                }
            }
            K::PartTail => {
                if let Some(key) = key(node) {
                    let (text, range) = trimmed(&key);
                    self.reference(
                        R::PublicPart,
                        text,
                        None,
                        range,
                        node.parent().and_then(selector_name),
                    );
                }
            }
            K::TokenPath => {
                if let Some(path) = path_name(node) {
                    let (_, range) = trimmed(node);
                    match node.parent().map(SyntaxNode::kind) {
                        Some(K::TokenDefinition | K::TokenExport) => {
                            if let Some(declaration) = node.parent() {
                                self.symbol(
                                    declaration,
                                    S::Token,
                                    &path,
                                    range,
                                    &[K::Node, K::Template, K::Theme, K::Module],
                                );
                            }
                        }
                        Some(K::Query) => {
                            let qualifier = node.parent().and_then(|parent| identifier(parent, 0));
                            if let Some(token) = &qualifier {
                                self.reference(
                                    R::ImportAlias,
                                    token.text(),
                                    None,
                                    token.range(),
                                    None,
                                );
                            }
                            self.reference(
                                R::Token,
                                &path,
                                qualifier.map(|token| token.text().to_owned()),
                                range,
                                None,
                            );
                        }
                        _ => {}
                    }
                }
            }
            K::ExportPart => self.collect_public_part(node),
            K::Track if identifier(node, 0).is_some_and(|token| token.text() == "play") => {
                self.motion_reference(R::Keyframes, node);
            }
            K::DirectiveAttachment | K::StandaloneLeaf | K::StandaloneBlock => {
                self.collect_directive(node, motion_tokens);
            }
            _ => {}
        }
        self.collect_construct(node);
    }

    fn collect_import(&mut self, node: &SyntaxNode) {
        let alias = direct_tokens(node)
            .skip_while(|token| token.text() != "as")
            .nth(1)
            .filter(|token| token.kind() == K::Ident);
        if let Some(token) = &alias {
            self.symbol(
                node,
                SymbolKind::ImportAlias,
                token.text(),
                token.range(),
                &[K::Theme, K::Module],
            );
        }
        let Some(path) =
            direct_tokens(node).find(|token| matches!(token.kind(), K::String | K::Raw))
        else {
            return;
        };
        if let (Some(path_text), Some(span)) = (
            fret_syntax::decode_string_literal(path.text()),
            self.span(path.range()),
        ) {
            let selections = child(node, K::ImportList).map(|list| {
                list.children()
                    .filter_map(|item| {
                        let name = identifier(&item, 0)?;
                        self.reference(
                            ReferenceKind::ImportItem,
                            name.text(),
                            None,
                            name.range(),
                            None,
                        );
                        let alias = identifier(&item, 2).and_then(|alias| {
                            self.symbol(
                                &item,
                                SymbolKind::SelectiveAlias,
                                alias.text(),
                                alias.range(),
                                &[K::Theme, K::Module],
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
                scope: scope_of(node, &[K::Theme, K::Module]),
                exported: visibility != Visibility::Private,
                visibility,
                selection: selections,
            });
        }
    }

    fn collect_slot_bindings(&mut self, node: &SyntaxNode) {
        let Some(args) = child(node, K::SlotArgs) else {
            return;
        };
        let Some(open) = direct_tokens(node).find(|token| token.kind() == K::LBrace) else {
            return;
        };
        let scope = ByteSpan {
            start: open.range().end as usize,
            end: node.range().end as usize,
        };
        let owner = ancestor(node, K::Node).and_then(name);
        for arg in args
            .children()
            .filter(|child| child.kind() == K::SlotHeadArg)
        {
            let Some(export) = identifier(&arg, 0) else {
                continue;
            };
            if matches!(
                export.text(),
                "merge" | "anchor" | "relay" | "part" | "handle"
            ) {
                continue;
            }
            let explicit_alias = direct_tokens(&arg).any(|token| token.kind() == K::Colon);
            let local = if explicit_alias {
                let Some(alias) = child(&arg, K::NameExpr).and_then(|expr| child(&expr, K::Name))
                else {
                    continue;
                };
                if direct_tokens(&alias).count() != 1 {
                    continue;
                }
                let Some(token) = identifier(&alias, 0) else {
                    continue;
                };
                token
            } else {
                export
            };
            self.symbol_in_scope(
                &arg,
                SymbolKind::SlotBinding,
                local.text(),
                local.range(),
                scope,
            );
            self.slot_bindings.push(super::projection::SlotBinding {
                span: bytes(local.range()),
                owner: owner.clone(),
                explicit_alias,
            });
        }
    }

    fn collect_directive(&mut self, node: &SyntaxNode, motion_tokens: &OnceCell<Vec<LexToken>>) {
        use SymbolKind as S;
        let Some(directive_key) = key(node) else {
            return;
        };
        let Some(payload) = child(node, K::DirectivePayload) else {
            return;
        };
        match trimmed(&directive_key).0 {
            "anchor" => {
                if let Some(token) =
                    direct_tokens(&payload).find(|token| matches!(token.kind(), K::String | K::Raw))
                    && let Some(value) = fret_syntax::decode_string_literal(token.text())
                {
                    self.symbol(
                        node,
                        S::Anchor,
                        &value,
                        token.range(),
                        &[K::Template, K::Theme, K::Module],
                    );
                }
            }
            "part" => {
                if let Some(private) = key(&payload)
                    && let Some(owner) = node.parent().filter(|owner| owner.kind() == K::Node)
                {
                    let (text, range) = trimmed(&private);
                    self.symbol_in_scope(node, S::PrivatePart, text, range, bytes(owner.range()));
                }
            }
            "animation" | "exit" => {
                if let Some(field) = directive_field(&payload, "frames")
                    .filter(|field| direct_tokens(field).any(|token| token.kind() == K::Colon))
                {
                    self.motion_reference(ReferenceKind::Keyframes, &field);
                } else {
                    self.positional_motion_reference(node, motion_tokens);
                }
            }
            _ => {}
        }
    }

    fn motion_reference(&mut self, kind: ReferenceKind, node: &SyntaxNode) {
        if let Some(token) = string_token(node) {
            self.string_reference(kind, token.text(), token.range());
        } else if let Some(name) = child(node, K::Name) {
            let tokens = direct_tokens(&name)
                .filter(|token| token.kind() == K::Ident)
                .collect::<Vec<_>>();
            self.qualified_reference(kind, &tokens);
        }
    }

    fn positional_motion_reference(
        &mut self,
        node: &SyntaxNode,
        motion_tokens: &OnceCell<Vec<LexToken>>,
    ) {
        let Some(open) = direct_tokens(node).find(|token| token.kind() == K::LParen) else {
            return;
        };
        let root = self.parse.root();
        let source = root.text();
        // The named-field reader can end the recovered attachment just before `::`.
        let tokens = motion_tokens.get_or_init(|| lex(source, ParseLimits::default()).tokens);
        let start = tokens.partition_point(|token| token.range.start < open.range().end);
        let mut args = tokens[start..]
            .iter()
            .filter(|token| !token.kind.is_trivia());
        let Some(mut token) = args.next() else { return };
        let text = |token: &LexToken| &source[token.range.start as usize..token.range.end as usize];
        let kind = ReferenceKind::Keyframes;
        if matches!(token.kind, K::String | K::Raw) {
            if args.next().is_some_and(|next| next.kind == K::RParen) {
                self.string_reference(kind, text(token), token.range);
            }
            return;
        }

        let mut names = Vec::new();
        loop {
            if token.kind != K::Ident || !value_name(text(token)) {
                return;
            }
            names.push((text(token), token.range));
            match args.next().map(|next| next.kind) {
                Some(K::RParen) => break,
                Some(K::ColonColon) => {
                    let Some(next) = args.next() else { return };
                    token = next;
                }
                _ => return,
            }
        }
        self.reference_path(kind, names.into_iter());
    }

    fn string_reference(&mut self, kind: ReferenceKind, text: &str, range: TextRange) {
        let Some(decoded) = fret_syntax::decode_string_literal(text) else {
            return;
        };
        if !decoded.split("::").all(value_name) {
            return;
        }
        let Some(opener) = text.find('"') else {
            return;
        };
        let mut source = &text[opener + 1..];
        let mut start = range.start + opener as u32 + 1;
        let mut segments = decoded.split("::").peekable();
        let mut qualifier = None;
        while let Some(segment) = segments.next() {
            let alias = segments.peek().is_some();
            // Valid names are ASCII. A cooked escape in a name can only be a Unicode scalar escape.
            let Some(name) = encoded_prefix(source, segment.len()) else {
                return;
            };
            let end = start + name.len() as u32;
            self.reference(
                if alias {
                    ReferenceKind::ImportAlias
                } else {
                    kind
                },
                segment,
                qualifier.clone(),
                TextRange::new(start, end),
                None,
            );
            if alias {
                let Some(separator) = encoded_prefix(&source[name.len()..], 2) else {
                    return;
                };
                let consumed = name.len() + separator.len();
                source = &source[consumed..];
                start += consumed as u32;
                qualifier = Some(qualifier.map_or_else(
                    || segment.to_owned(),
                    |prefix| format!("{prefix}::{segment}"),
                ));
            }
        }
    }

    fn collect_public_part(&mut self, node: &SyntaxNode) {
        let mut keys = node.children().filter(|node| node.kind() == K::SurfaceKey);
        if let Some(public) = keys.next() {
            let (text, range) = trimmed(&public);
            self.symbol(
                node,
                SymbolKind::PublicPart,
                text,
                range,
                &[K::Template, K::Module],
            );
            let private = keys.next().unwrap_or(public);
            let (text, range) = trimmed(&private);
            self.reference(
                ReferenceKind::PartExport,
                text,
                None,
                range,
                ancestor(node, K::Node).and_then(name),
            );
        }
    }

    fn collect_construct(&mut self, node: &SyntaxNode) {
        if !matches!(
            node.kind(),
            K::Import
                | K::Template
                | K::Param
                | K::State
                | K::Computed
                | K::Extern
                | K::Action
                | K::Node
                | K::Slot
                | K::Theme
                | K::Enum
                | K::EnumCase
                | K::Struct
                | K::TypeAlias
                | K::TypeParams
                | K::ConstDecl
                | K::FnDecl
                | K::ContextDecl
                | K::Field
                | K::StyleFact
                | K::Choreo
                | K::Edge
                | K::ExportPart
                | K::Event
                | K::Out
                | K::Let
                | K::LayerBlock
                | K::SharedStyle
                | K::InlineStyle
                | K::Selector
                | K::FlatSelector
                | K::ClassSelector
                | K::StateSelector
                | K::PartTail
                | K::Property
                | K::TokenPath
                | K::Query
                | K::DirectiveAttachment
                | K::StandaloneBlock
                | K::StandaloneLeaf
                | K::On
                | K::Keymap
                | K::Keyframes
                | K::Ref
        ) {
            return;
        }
        let Some(span) = self.span(node.range()) else {
            return;
        };
        let key = key(node).or_else(|| child(node, K::Name));
        let (name, name_span) = if let Some(key) = key {
            let (text, range) = trimmed(&key);
            (Some(text.to_owned()), self.span(range))
        } else if matches!(node.kind(), K::Selector | K::FlatSelector | K::TokenPath) {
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

    fn qualified_reference(&mut self, kind: ReferenceKind, tokens: &[SyntaxToken]) {
        self.reference_path(
            kind,
            tokens.iter().map(|token| (token.text(), token.range())),
        );
    }

    fn reference_path<'a>(
        &mut self,
        kind: ReferenceKind,
        mut names: impl DoubleEndedIterator<Item = (&'a str, TextRange)> + ExactSizeIterator,
    ) {
        let count = names.len();
        let Some((last, range)) = names.next_back() else {
            return;
        };
        let mut qualifier = None;
        for (id, (name, range)) in names.enumerate() {
            let type_owner = id + 2 == count
                && matches!(
                    kind,
                    ReferenceKind::EnumCase | ReferenceKind::Value | ReferenceKind::Call
                )
                && name.starts_with(|c: char| c.is_ascii_uppercase());
            self.reference(
                if type_owner {
                    ReferenceKind::TypeQualifier
                } else {
                    ReferenceKind::ImportAlias
                },
                name,
                qualifier.clone(),
                range,
                None,
            );
            qualifier = Some(
                qualifier.map_or_else(|| name.to_owned(), |prefix| format!("{prefix}::{name}")),
            );
        }
        self.reference(kind, last, qualifier, range, None);
    }

    fn symbol(
        &mut self,
        node: &SyntaxNode,
        kind: SymbolKind,
        name: &str,
        range: TextRange,
        scope_kinds: &[K],
    ) {
        self.symbol_in_scope(node, kind, name, range, scope_of(node, scope_kinds));
    }

    fn symbol_in_scope(
        &mut self,
        node: &SyntaxNode,
        kind: SymbolKind,
        name: &str,
        range: TextRange,
        scope: ByteSpan,
    ) {
        if name.is_empty() {
            return;
        }
        if let (Some(span), Some(declaration)) = (self.span(range), self.span(node.range())) {
            let visibility = visibility(node);
            let exported = visibility != Visibility::Private;
            self.symbols.push(Symbol {
                name: name.to_owned(),
                kind,
                span,
                declaration,
                scope,
                exported,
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

fn directive_field(payload: &SyntaxNode, name: &str) -> Option<SyntaxNode> {
    payload.children().find(|child| {
        child.kind() == K::DirectiveField && key(child).is_some_and(|key| trimmed(&key).0 == name)
    })
}

fn directive_field_reference(field: &SyntaxNode) -> Option<ReferenceKind> {
    if field.kind() != K::DirectiveField {
        return None;
    }
    let directive = key(field.parent()?.parent()?)?;
    match (trimmed(&directive).0, trimmed(&key(field)?).0) {
        ("theme", "apply") => Some(ReferenceKind::Theme),
        ("bounded", "max")
        | ("virtual", "capacity" | "rows" | "cols" | "overscan" | "frozen-rows" | "frozen-cols") => {
            Some(ReferenceKind::Constant)
        }
        _ => None,
    }
}

fn theme_application_reference(value: &SyntaxNode) -> Option<ReferenceKind> {
    let parent = value.parent()?;
    let field = std::iter::successors(Some(parent), |node| node.parent())
        .find(|node| !matches!(node.kind(), K::ListExpr | K::ListSpread))?;
    (directive_field_reference(field) == Some(ReferenceKind::Theme)).then_some(
        if parent.kind() == K::ListSpread {
            ReferenceKind::Constant
        } else {
            ReferenceKind::Theme
        },
    )
}

fn string_token(node: &SyntaxNode) -> Option<SyntaxToken> {
    direct_tokens(node).find(|token| matches!(token.kind(), K::String | K::Raw))
}

fn payload_tokens(node: &SyntaxNode) -> Vec<SyntaxToken> {
    let mut tokens = node
        .descendants()
        .flat_map(|node| direct_tokens(&node).collect::<Vec<_>>())
        .filter(|token| token.kind() != K::Missing)
        .collect::<Vec<_>>();
    tokens.sort_by_key(|token| token.range().start);
    tokens
}

const LEXICAL_SCOPES: &[K] = &[
    K::PureBlock,
    K::FnDecl,
    K::Block,
    K::Node,
    K::IfNode,
    K::ForNode,
    K::NodeArm,
    K::ValueArm,
    K::Slot,
    K::Template,
    K::Module,
];

pub(super) fn value_name(name: &str) -> bool {
    name.as_bytes().first().is_some_and(u8::is_ascii_lowercase)
        && name.split('_').all(|segment| {
            !segment.is_empty()
                && segment
                    .bytes()
                    .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit())
        })
}

fn encoded_prefix(text: &str, decoded_len: usize) -> Option<&str> {
    let mut rest = text;
    for _ in 0..decoded_len {
        let len = if rest.starts_with("\\u{") {
            rest.find('}')? + 1
        } else {
            1
        };
        rest = rest.get(len..)?;
    }
    text.get(..text.len() - rest.len())
}
