use std::ops::Range;

use fret_syntax::{
    GreenElement, GreenNode, Parse, SyntaxElement, SyntaxKind as K, SyntaxNode,
    ast::{self, AstNode},
};
use sha2::{Digest, Sha256};

use super::{InputSide, SyntaxError};

pub(super) type DigestBytes = [u8; 32];

pub(super) fn parse(bytes: &[u8], side: InputSide) -> Result<Parse, SyntaxError> {
    let error = |diagnostic: &fret_syntax::Diagnostic| SyntaxError {
        side,
        code: diagnostic.code,
        span: crate::ByteSpan {
            start: diagnostic.range.start as usize,
            end: diagnostic.range.end as usize,
        },
        message: diagnostic.message.clone(),
    };
    let parsed = fret_syntax::parse_bytes(bytes).map_err(|diagnostic| error(&diagnostic))?;
    if let Some(diagnostic) = parsed.diagnostics().first() {
        return Err(error(diagnostic));
    }
    Ok(parsed)
}

pub(super) fn digest(root: &SyntaxNode) -> String {
    fn visit(node: &GreenNode, text: &str, hash: &mut Sha256) {
        hash.update((node.kind() as u16).to_be_bytes());
        let mut offset = 0;
        for child in node.children() {
            let end = offset + child.text_len() as usize;
            match child {
                GreenElement::Node(child) => visit(child, &text[offset..end], hash),
                GreenElement::Token(token) if !token.kind.is_trivia() => {
                    hash_token(hash, token.kind, &text[offset..end]);
                }
                _ => {}
            }
            offset = end;
        }
        hash.update(u16::MAX.to_be_bytes());
    }

    use std::fmt::Write as _;
    let mut hash = Sha256::new();
    visit(root.green(), root.text(), &mut hash);
    let digest = hash.finalize();
    let mut out = String::with_capacity(digest.len() * 2);
    for byte in digest {
        let _ = write!(out, "{byte:02x}");
    }
    out
}

fn hash_token(hash: &mut Sha256, kind: K, text: &str) {
    hash.update((kind as u16).to_be_bytes());
    hash.update((text.len() as u32).to_be_bytes());
    hash.update(text.as_bytes());
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum ListKind {
    Hard,
    Comma,
    Attachments,
    Group,
}

pub(super) enum Layout {
    Item,
    List {
        kind: ListKind,
        inner: Range<usize>,
        present: bool,
    },
}

pub(super) struct Site {
    pub label: String,
    pub scope: Option<String>,
    pub aliases: Vec<String>,
    pub role: K,
    pub parent: Option<usize>,
    pub core: Range<usize>,
    pub span: Range<usize>,
    pub layout: Layout,
    pub children: Vec<usize>,
    pub own: DigestBytes,
    pub comments: DigestBytes,
    pub tree: DigestBytes,
}

impl Site {
    pub fn list(&self) -> bool {
        matches!(self.layout, Layout::List { .. })
    }

    pub fn present_list(&self) -> bool {
        matches!(self.layout, Layout::List { present: true, .. })
    }

    pub fn order_sensitive(&self) -> bool {
        !matches!(
            self.role,
            K::Property
                | K::Field
                | K::ContextEntry
                | K::TokenField
                | K::ThemeField
                | K::DirectiveAttachment
                | K::SlotHeadArg
        ) && !(self.role == K::Actual && !self.label.starts_with('$'))
    }
}

pub(super) struct Document<'a> {
    pub text: &'a str,
    pub sites: Vec<Site>,
    tokens: Vec<Token>,
}

struct Token {
    kind: K,
    range: Range<usize>,
}

impl<'a> Document<'a> {
    pub fn new(parsed: &'a Parse) -> Self {
        fn collect(node: &GreenNode, start: usize, tokens: &mut Vec<Token>) {
            let mut offset = start;
            for child in node.children() {
                let end = offset + child.text_len() as usize;
                match child {
                    GreenElement::Node(child) => collect(child, offset, tokens),
                    GreenElement::Token(token) if offset < end => tokens.push(Token {
                        kind: token.kind,
                        range: offset..end,
                    }),
                    _ => {}
                }
                offset = end;
            }
        }

        let root = parsed.root();
        let mut doc = Self {
            text: parsed.source(),
            sites: Vec::new(),
            tokens: Vec::new(),
        };
        collect(root.green(), 0, &mut doc.tokens);
        let header_end = child(&root, K::FretHeader).map_or(0, |header| offset(&header).end);
        let span = 0..doc.text.len();
        doc.add_list(
            Place {
                parent: None,
                scope: None,
            },
            "$module",
            ListKind::Hard,
            Some(ListInput {
                span: span.clone(),
                inner: header_end..span.end,
                nodes: root
                    .children()
                    .filter(|node| node.kind() != K::FretHeader)
                    .collect(),
            }),
            0,
        );
        doc
    }

    fn add_list(
        &mut self,
        place: Place<'_>,
        label: &str,
        kind: ListKind,
        input: Option<ListInput>,
        empty: usize,
    ) -> usize {
        let present = input.is_some();
        let ListInput { span, inner, nodes } = input.unwrap_or_else(|| ListInput {
            span: empty..empty,
            inner: empty..empty,
            nodes: Vec::new(),
        });
        let index = self.sites.len();
        self.sites.push(Site {
            label: label.into(),
            scope: None,
            aliases: Vec::new(),
            role: K::Body,
            parent: place.parent,
            core: span.clone(),
            span,
            layout: Layout::List {
                kind,
                inner: inner.clone(),
                present,
            },
            children: Vec::new(),
            own: Sha256::digest([kind as u8, u8::from(present)]).into(),
            comments: [0; 32],
            tree: [0; 32],
        });
        let ranges: Vec<_> = nodes.iter().map(|node| self.item_ranges(node)).collect();
        let mut previous = inner.start;
        let mut children = Vec::with_capacity(nodes.len());
        for (position, (node, (core, raw))) in nodes.into_iter().zip(&ranges).enumerate() {
            let next = ranges
                .get(position + 1)
                .map_or(inner.end, |(_, raw)| raw.start);
            let span = if matches!(kind, ListKind::Hard | ListKind::Comma) {
                self.owned_span(raw, previous, next, kind == ListKind::Hard)
            } else {
                raw.clone()
            };
            previous = span.end;
            children.push(self.add_item(
                node,
                core.clone(),
                span,
                Place {
                    parent: Some(index),
                    scope: place.scope,
                },
            ));
        }
        self.sites[index].children = children;
        self.finish(index);
        index
    }

    fn add_item(
        &mut self,
        node: SyntaxNode,
        core: Range<usize>,
        span: Range<usize>,
        place: Place<'_>,
    ) -> usize {
        let index = self.sites.len();
        let (label, aliases) = label(&node);
        let component = (node.kind() == K::Component).then(|| label.clone());
        let scope = component.as_deref().or(place.scope);
        self.sites.push(Site {
            label,
            scope: (!aliases.is_empty())
                .then(|| scope.map(str::to_owned))
                .flatten(),
            aliases,
            role: node.kind(),
            parent: place.parent,
            core: core.clone(),
            span,
            layout: Layout::Item,
            children: Vec::new(),
            own: [0; 32],
            comments: [0; 32],
            tree: [0; 32],
        });
        let place = Place {
            parent: Some(index),
            scope,
        };
        let mut groups = Vec::new();
        let wrapped_body = match node.kind() {
            K::Component => child(&node, K::ComponentBody),
            K::Node => child(&node, K::NodeBody),
            K::Skin => child(&node, K::SkinBody),
            K::PartSkin | K::OverridePart => child(&node, K::SkinLeafBody),
            K::ModOverride => child(&node, K::ModBody),
            K::ModPart => child(&node, K::ModPartBody),
            K::Slot | K::FillSlot | K::IfNode | K::ElseNode | K::ForNode | K::NodeArm => {
                child(&node, K::Body)
            }
            K::On | K::IfHandler | K::ElseHandler | K::HandlerArm => child(&node, K::Handler),
            _ => None,
        };
        let body = wrapped_body
            .as_ref()
            .or_else(|| direct_body(&node).then_some(&node));
        let body_start = body
            .and_then(|node| direct_delimiters(node, K::LBrace, K::RBrace).pop())
            .map_or(core.end, |(open, _)| open.start);
        let direct: Vec<_> = node.children().collect();
        let attachments: Vec<_> = direct
            .iter()
            .filter(|child| {
                matches!(
                    child.kind(),
                    K::DirectiveAttachment | K::DeclSuffix | K::PartSpec
                ) && offset(child).end <= body_start
            })
            .cloned()
            .collect();
        let attachment_span = attachments
            .first()
            .zip(attachments.last())
            .map(|(first, last)| offset(first).start..offset(last).end);
        let head_end = attachment_span
            .as_ref()
            .map_or(body_start, |span| span.start);
        let last_significant = |end| {
            self.tokens_in(core.start..end)
                .iter()
                .rev()
                .find(|token| !token.kind.is_trivia() && token.kind != K::Semicolon)
                .map_or(core.start, |token| token.range.end)
        };
        let args_end = last_significant(head_end);
        let attachments_end = last_significant(body_start);
        let args = match node.kind() {
            K::Node => child(&node, K::Actuals),
            K::Component => child(&node, K::CompParams),
            K::Slot => child(&node, K::SlotArgs),
            K::Skin | K::FillSlot => Some(node.clone()),
            _ => None,
        };
        if args.is_some() || matches!(node.kind(), K::Node | K::Slot) {
            let input = args
                .as_ref()
                .and_then(|group| list_input(group, K::LParen, K::RParen));
            groups.push(self.add_list(place, "$args", ListKind::Comma, input, args_end));
        }
        if attachment_span.is_some()
            || matches!(
                node.kind(),
                K::Node
                    | K::Component
                    | K::Skin
                    | K::Tokens
                    | K::Theme
                    | K::Slot
                    | K::Keyframes
                    | K::IfNode
                    | K::ForNode
                    | K::MatchNode
                    | K::NodeArm
            )
        {
            let input = attachment_span.map(|span| ListInput {
                inner: span.clone(),
                span,
                nodes: attachments,
            });
            groups.push(self.add_list(
                place,
                "$attachments",
                ListKind::Attachments,
                input,
                attachments_end,
            ));
        }
        if body.is_some() || matches!(node.kind(), K::Node | K::Slot | K::FillSlot) {
            let input = body.and_then(|node| list_input(node, K::LBrace, K::RBrace));
            let kind = if node.kind() == K::Enum {
                ListKind::Comma
            } else {
                ListKind::Hard
            };
            groups.push(self.add_list(place, "$body0", kind, input, core.end));
        }
        let branch = match node.kind() {
            K::IfNode => child(&node, K::ElseNode),
            K::IfHandler => child(&node, K::ElseHandler),
            K::ElseNode => child(&node, K::IfNode),
            K::ElseHandler => child(&node, K::IfHandler),
            _ => None,
        };
        if let Some(branch) = branch {
            let (_, span) = self.item_ranges(&branch);
            groups.push(self.add_list(
                place,
                "$else",
                ListKind::Group,
                Some(ListInput {
                    inner: span.clone(),
                    span,
                    nodes: vec![branch],
                }),
                core.end,
            ));
        }
        if matches!(
            node.kind(),
            K::Actual | K::Property | K::RecordField | K::ThemeField | K::TokenField
        ) {
            let expression = if node.kind() == K::Actual {
                child(&node, K::Binding).and_then(|binding| child(&binding, K::RecordExpr))
            } else {
                child(&node, K::RecordExpr)
            };
            if let Some(record) = expression
                .as_ref()
                .and_then(|record| list_input(record, K::LBrace, K::RBrace))
            {
                groups.push(self.add_list(
                    place,
                    "$record",
                    ListKind::Comma,
                    Some(record),
                    core.end,
                ));
            }
        }
        groups.sort_by_key(|&index| {
            let span = &self.sites[index].span;
            (span.start, span.end)
        });
        self.sites[index].children = groups;
        let mut own = Sha256::new();
        own.update((node.kind() as u16).to_be_bytes());
        self.own_tokens(index, core, false, &mut own);
        self.sites[index].own = own.finalize().into();
        self.finish(index);
        index
    }

    fn finish(&mut self, index: usize) {
        let site = &self.sites[index];
        let mut tree = Sha256::new();
        tree.update(site.own);
        for &child in &site.children {
            tree.update(self.sites[child].tree);
        }
        let mut comments = Sha256::new();
        self.own_tokens(index, site.span.clone(), true, &mut comments);
        self.sites[index].comments = comments.finalize().into();
        self.sites[index].tree = tree.finalize().into();
    }

    fn own_tokens(&self, index: usize, range: Range<usize>, comments: bool, hash: &mut Sha256) {
        let mut start = range.start;
        for end in self.sites[index]
            .children
            .iter()
            .map(|&child| self.sites[child].span.clone())
            .chain(std::iter::once(range.end..range.end))
        {
            for token in self.tokens_in(start..end.start) {
                let selected = if comments {
                    is_comment(token.kind)
                } else {
                    !token.kind.is_trivia()
                };
                if selected {
                    hash_token(hash, token.kind, &self.text[token.range.clone()]);
                }
            }
            start = end.end;
        }
    }

    fn tokens_in(&self, range: Range<usize>) -> &[Token] {
        let start = self
            .tokens
            .partition_point(|token| token.range.start < range.start);
        let end = self.tokens[start..].partition_point(|token| token.range.end <= range.end);
        &self.tokens[start..start + end]
    }

    fn item_ranges(&self, node: &SyntaxNode) -> (Range<usize>, Range<usize>) {
        let span = offset(node);
        let tokens = self.tokens_in(span.clone());
        let mut significant = tokens.iter().filter(|token| !token.kind.is_trivia());
        let Some(first) = significant.next() else {
            return (span.clone(), span);
        };
        let raw_end = significant.next_back().unwrap_or(first).range.end;
        let core_end = tokens
            .iter()
            .rev()
            .find(|token| {
                !token.kind.is_trivia()
                    && token.kind != K::Semicolon
                    && !(node.kind() == K::Field && token.kind == K::Comma)
            })
            .unwrap_or(first)
            .range
            .end;
        (first.range.start..core_end, first.range.start..raw_end)
    }

    fn owned_span(
        &self,
        raw: &Range<usize>,
        previous: usize,
        next: usize,
        hard: bool,
    ) -> Range<usize> {
        let mut end = raw.end;
        let mut start = raw.start;
        for token in self.tokens_in(raw.end..next) {
            if token.kind == K::Whitespace {
                continue;
            }
            if !is_comment(token.kind) {
                break;
            }
            end = token.range.end;
            if self.text[token.range.clone()].contains('\n') {
                break;
            }
        }
        if hard {
            for token in self
                .tokens_in(previous..raw.start)
                .iter()
                .rev()
                .filter(|token| is_comment(token.kind))
            {
                if !one_newline(&self.text[token.range.end..start])
                    || !self.text[previous..token.range.start].contains('\n')
                {
                    break;
                }
                start = token.range.start;
            }
        }
        start..end
    }

    pub fn indent(&self, start: usize) -> Option<&'a str> {
        let prefix = &self.text[..start];
        let tail = prefix.rsplit_once('\n').map_or(prefix, |(_, tail)| tail);
        tail.bytes()
            .all(|byte| matches!(byte, b' ' | b'\t'))
            .then_some(tail)
    }

    pub fn newline(&self) -> &'static str {
        if self
            .text
            .split_inclusive('\n')
            .next()
            .is_some_and(|line| line.ends_with("\r\n"))
        {
            "\r\n"
        } else {
            "\n"
        }
    }

    pub fn has_comment(&self, range: Range<usize>) -> bool {
        self.tokens_in(range)
            .iter()
            .any(|token| is_comment(token.kind))
    }

    pub fn has_terminator(&self, site: &Site) -> bool {
        self.tokens_in(site.core.end..site.span.end)
            .iter()
            .any(|token| matches!(token.kind, K::Semicolon | K::Comma))
    }

    pub fn ends_line_comment(&self, site: &Site) -> bool {
        self.tokens_in(site.core.end..site.span.end)
            .last()
            .is_some_and(|token| matches!(token.kind, K::LineComment | K::DocComment))
    }

    pub fn copy_gap(&self, range: Range<usize>, without_comma: bool, output: &mut String) {
        if without_comma
            && let Some(comma) = self
                .tokens_in(range.clone())
                .iter()
                .find(|token| token.kind == K::Comma)
        {
            output.push_str(&self.text[range.start..comma.range.start]);
            output.push_str(&self.text[comma.range.end..range.end]);
        } else {
            output.push_str(&self.text[range]);
        }
    }

    pub fn replace_core(
        &self,
        old: Range<usize>,
        next: &Self,
        new: Range<usize>,
        output: &mut String,
    ) {
        let before: Vec<_> = self
            .tokens_in(old.clone())
            .iter()
            .filter(|token| !token.kind.is_trivia())
            .collect();
        let after: Vec<_> = next
            .tokens_in(new.clone())
            .iter()
            .filter(|token| !token.kind.is_trivia())
            .collect();
        let same = |left: &Token, right: &Token| {
            left.kind == right.kind
                && self.text[left.range.clone()] == next.text[right.range.clone()]
        };
        let prefix = before
            .iter()
            .zip(&after)
            .take_while(|(left, right)| same(left, right))
            .count();
        let suffix = before[prefix..]
            .iter()
            .rev()
            .zip(after[prefix..].iter().rev())
            .take_while(|(left, right)| same(left, right))
            .count();
        let before = &before[prefix..before.len() - suffix];
        let after = &after[prefix..after.len() - suffix];
        match (
            before.first().zip(before.last()),
            after.first().zip(after.last()),
        ) {
            (Some((first, last)), Some((new_first, new_last)))
                if !self
                    .tokens_in(first.range.start..last.range.end)
                    .iter()
                    .any(|token| is_comment(token.kind)) =>
            {
                output.push_str(&self.text[old.start..first.range.start]);
                output.push_str(&next.text[new_first.range.start..new_last.range.end]);
                output.push_str(&self.text[last.range.end..old.end]);
            }
            _ => output.push_str(&next.text[new]),
        }
    }
}

#[derive(Clone, Copy)]
struct Place<'a> {
    parent: Option<usize>,
    scope: Option<&'a str>,
}

struct ListInput {
    span: Range<usize>,
    inner: Range<usize>,
    nodes: Vec<SyntaxNode>,
}

fn one_newline(text: &str) -> bool {
    text.bytes()
        .all(|byte| matches!(byte, b' ' | b'\t' | b'\r' | b'\n'))
        && text.bytes().filter(|&byte| byte == b'\n').count() == 1
}

fn is_comment(kind: K) -> bool {
    matches!(kind, K::LineComment | K::DocComment | K::BlockComment)
}

fn inside(needle: &Range<usize>, container: &Range<usize>) -> bool {
    needle.start >= container.start && needle.end <= container.end
}

fn offset(node: &SyntaxNode) -> Range<usize> {
    let range = node.range();
    range.start as usize..range.end as usize
}

fn child(node: &SyntaxNode, kind: K) -> Option<SyntaxNode> {
    node.children().find(|child| child.kind() == kind)
}

fn key(node: &SyntaxNode) -> Option<String> {
    child(node, K::SurfaceKey).map(|key| key.text().to_owned())
}

fn direct_words(node: &SyntaxNode) -> impl Iterator<Item = String> + '_ {
    node.children_with_tokens()
        .take_while(|element| element.kind() != K::LBrace)
        .filter_map(|element| match element {
            SyntaxElement::Token(token) if token.kind() == K::Ident => {
                Some(token.text().to_owned())
            }
            _ => None,
        })
}

fn direct_delimiters(node: &SyntaxNode, opener: K, closer: K) -> Vec<(Range<usize>, Range<usize>)> {
    let mut pairs = Vec::new();
    let mut pending = None;
    for element in node.children_with_tokens() {
        if let SyntaxElement::Token(token) = element {
            let range = token.range();
            let range = range.start as usize..range.end as usize;
            if token.kind() == opener {
                pending = Some(range);
            } else if token.kind() == closer
                && let Some(open) = pending.take()
            {
                pairs.push((open, range));
            }
        }
    }
    pairs
}

fn compact(node: &SyntaxNode) -> String {
    fn append(node: &SyntaxNode, text: &mut String) {
        for element in node.children_with_tokens() {
            match element {
                SyntaxElement::Node(node) => append(&node, text),
                SyntaxElement::Token(token) if !token.kind().is_trivia() => {
                    text.push_str(token.text())
                }
                _ => {}
            }
        }
    }
    let mut text = String::new();
    append(node, &mut text);
    text
}

fn list_input(node: &SyntaxNode, opener: K, closer: K) -> Option<ListInput> {
    let (open, close) = direct_delimiters(node, opener, closer).pop()?;
    let inner = open.end..close.start;
    Some(ListInput {
        span: open.start..close.end,
        nodes: node
            .children()
            .filter(|child| inside(&offset(child), &inner))
            .collect(),
        inner,
    })
}

fn direct_body(node: &SyntaxNode) -> bool {
    matches!(
        node.kind(),
        K::Enum
            | K::Struct
            | K::Tokens
            | K::TokenGroup
            | K::Theme
            | K::ThemeGroup
            | K::WhenBlock
            | K::Keyframes
            | K::Frame
            | K::MatchNode
            | K::MatchHandler
            | K::CommandContext
            | K::Choreo
            | K::Edge
            | K::MotionTarget
            | K::Keymap
    )
}

fn part_label(node: &SyntaxNode) -> Option<String> {
    let name = key(node)?;
    if direct_words(node).any(|word| word == "export") {
        Some(format!("export part {name}"))
    } else {
        Some(format!("part {name}"))
    }
}

fn declaration_label(node: &SyntaxNode, prefix: &str) -> Option<String> {
    Some(format!("{prefix} {}", crate::semantic::index::name(node)?))
}

fn label(node: &SyntaxNode) -> (String, Vec<String>) {
    let node_kind = node.kind();
    let mut aliases = Vec::new();
    let name = match node_kind {
        K::Node => {
            aliases.extend(child(node, K::Ref).map(|reference| compact(&reference)));
            aliases.extend(
                node.children()
                    .filter(|part| part.kind() == K::PartSpec)
                    .filter_map(|part| part_label(&part)),
            );
            aliases
                .first()
                .cloned()
                .or_else(|| declaration_label(node, "node"))
        }
        K::Slot => key(node).map(|key| {
            let label = format!("slot {key}");
            aliases.push(label.clone());
            label
        }),
        K::FillSlot => Some(key(node).map_or_else(|| "fill".into(), |key| format!("fill {key}"))),
        K::Component => declaration_label(node, "component"),
        K::Skin => declaration_label(node, "skin"),
        K::Enum => declaration_label(node, "enum"),
        K::Struct => declaration_label(node, "struct"),
        K::TypeAlias => declaration_label(node, "type"),
        K::Tokens => declaration_label(node, "tokens"),
        K::Theme => declaration_label(node, "theme"),
        K::Keyframes => declaration_label(node, "keyframes"),
        K::Keymap => declaration_label(node, "keymap"),
        K::Choreo => declaration_label(node, "choreography"),
        K::Extern => declaration_label(node, "extern"),
        K::State => declaration_label(node, "state"),
        K::Computed => declaration_label(node, "computed"),
        K::Event => declaration_label(node, "event"),
        K::Action => declaration_label(node, "action"),
        K::Out => declaration_label(node, "out"),
        K::ConstDecl => declaration_label(node, "const"),
        K::ContextDecl => declaration_label(node, "context"),
        K::FnDecl => declaration_label(node, "fn"),
        K::ModOverride => declaration_label(node, "@mod override"),
        K::SkinSpread => declaration_label(node, "..."),
        K::Param | K::SkinParam | K::EnumCase | K::SlotHeadArg => {
            crate::semantic::index::name(node).or_else(|| key(node))
        }
        K::Actual => key(node).or_else(|| Some("$positional".into())),
        K::Property | K::Field | K::RecordField | K::ContextEntry | K::ContextMask => key(node),
        K::TokenGroup | K::TokenField | K::ThemeGroup | K::ThemeField => child(node, K::TokenKey)
            .and_then(ast::TokenKey::cast)
            .and_then(|key| key.spelling())
            .map(|token| {
                fret_syntax::decode_string_literal(token.text())
                    .unwrap_or_else(|| token.text().to_owned())
            }),
        K::Let | K::PureAlias => {
            child(node, K::LetPattern).map(|pattern| format!("let {}", compact(&pattern)))
        }
        K::WhenBlock => {
            ast::child::<ast::Expr>(node).map(|expr| format!("when {}", compact(expr.syntax())))
        }
        K::On => child(node, K::EventKey).map(|key| format!("on {}", compact(&key))),
        K::Frame => ast::Frame::cast(node.clone())
            .and_then(|frame| frame.position())
            .map(|position| {
                format!(
                    "frame {}",
                    match position.text() {
                        "from" => "0%",
                        "to" => "100%",
                        text => text,
                    }
                )
            }),
        K::Import | K::Reexport => {
            let source = ast::token(node, K::String).or_else(|| ast::token(node, K::Raw));
            crate::semantic::index::name(node)
                .or_else(|| fret_syntax::decode_string_literal(source?.text()))
                .map(|name| format!("import {name}"))
        }
        K::Directive => child(node, K::DirectiveAttachment).and_then(|node| directive_label(&node)),
        K::DirectiveAttachment | K::DeclSuffix => directive_label(node),
        K::PartSpec | K::ExportPart | K::PartSkin | K::ModPart => part_label(node),
        K::OverridePart => key(node).map(|name| format!("override part {name}")),
        K::NodeArm | K::HandlerArm => child(node, K::Pattern).map(|pattern| compact(&pattern)),
        K::MotionTarget => child(node, K::Ref).map(|reference| compact(&reference)),
        _ => None,
    };
    (name.unwrap_or_else(|| format!("{node_kind:?}")), aliases)
}

fn directive_label(node: &SyntaxNode) -> Option<String> {
    let name = key(node)?;
    let field = match name.as_str() {
        "transition" => "prop",
        "animation" => "track",
        _ => return Some(format!("@{name}")),
    };
    let qualifier = child(node, K::DirectivePayload).and_then(|payload| {
        ast::children::<ast::Arg>(&payload)
            .find(|arg| key(arg.syntax()).as_deref() == Some(field))?
            .value()
            .map(|value| compact(value.syntax()))
    });
    Some(qualifier.map_or_else(
        || format!("@{name}"),
        |qualifier| format!("@{name}({qualifier})"),
    ))
}

pub(super) fn reindent(text: &str, from: &str, to: &str, output: &mut String) {
    if from == to || !text.contains('\n') {
        output.push_str(text);
        return;
    }
    let parsed = fret_syntax::lexer::lex(text, fret_syntax::ParseLimits::default());
    let mut start = 0;
    for token in parsed.tokens {
        if token.kind != K::Newline {
            continue;
        }
        let next = token.range.end as usize;
        if next < text.len() && text[next..].starts_with(from) {
            output.push_str(&text[start..next]);
            output.push_str(to);
            start = next + from.len();
        }
    }
    output.push_str(&text[start..]);
}
