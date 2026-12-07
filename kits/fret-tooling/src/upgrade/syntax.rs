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
    fn visit(node: &GreenNode, text: &str, mut verbatim: bool, hash: &mut Sha256) {
        verbatim |= node.kind() == K::OpaqueTree;
        hash.update((node.kind() as u16).to_be_bytes());
        let mut offset = 0;
        for child in node.children() {
            let end = offset + child.text_len() as usize;
            match child {
                GreenElement::Node(child) => visit(child, &text[offset..end], verbatim, hash),
                GreenElement::Token(token) if verbatim || !token.kind.is_trivia() => {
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
    visit(root.green(), root.text(), false, &mut hash);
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
                | K::FocusEntry
                | K::ContextEntry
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
    verbatim: bool,
}

impl<'a> Document<'a> {
    pub fn new(parsed: &'a Parse) -> Self {
        fn collect(node: &GreenNode, start: usize, verbatim: bool, tokens: &mut Vec<Token>) {
            let verbatim = verbatim || node.kind() == K::OpaqueTree;
            let mut offset = start;
            for child in node.children() {
                let end = offset + child.text_len() as usize;
                match child {
                    GreenElement::Node(child) => collect(child, offset, verbatim, tokens),
                    GreenElement::Token(token) if offset < end => tokens.push(Token {
                        kind: token.kind,
                        range: offset..end,
                        verbatim,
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
        collect(root.green(), 0, false, &mut doc.tokens);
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
            role: K::Block,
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
        let template = (node.kind() == K::Template).then(|| label.clone());
        let scope = template.as_deref().or(place.scope);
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
        let direct: Vec<_> = node.children().collect();
        let mut groups = Vec::new();
        let first_block = direct_delimiters(&node, K::LBrace, K::RBrace);
        let body_start = first_block.first().map_or(core.end, |(open, _)| open.start);
        let attachments: Vec<_> = direct
            .iter()
            .filter(|child| {
                matches!(
                    child.kind(),
                    K::DirectiveAttachment | K::ExportPart | K::RootSpread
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
                .find(|token| !token.kind.is_trivia())
                .map_or(core.start, |token| token.range.end)
        };
        let args_end = last_significant(head_end);
        let attachments_end = last_significant(body_start);
        let args = match node.kind() {
            K::Node => Some(K::Actuals),
            K::Slot => Some(K::SlotArgs),
            _ => None,
        };
        if let Some(kind) = args {
            let input = child(&node, kind).and_then(|group| {
                let (open, close) = direct_delimiters(&group, K::LParen, K::RParen).pop()?;
                Some(ListInput {
                    span: open.start..close.end,
                    inner: open.end..close.start,
                    nodes: group.children().collect(),
                })
            });
            groups.push(self.add_list(place, "$args", ListKind::Comma, input, args_end));
        }
        if attachment_span.is_some()
            || matches!(
                node.kind(),
                K::Node
                    | K::Slot
                    | K::Template
                    | K::Theme
                    | K::Keyframes
                    | K::InlineStyle
                    | K::SharedStyle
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
        if has_list_body(&node) {
            for (number, (open, close)) in first_block.into_iter().enumerate() {
                let inner = open.end..close.start;
                let kind = if node.kind() == K::Enum {
                    ListKind::Comma
                } else {
                    ListKind::Hard
                };
                let input = ListInput {
                    span: open.start..close.end,
                    nodes: direct
                        .iter()
                        .filter(|child| inside(&offset(child), &inner))
                        .cloned()
                        .collect(),
                    inner,
                };
                groups.push(self.add_list(
                    place,
                    &format!("$body{number}"),
                    kind,
                    Some(input),
                    core.end,
                ));
            }
        }
        if matches!(node.kind(), K::Node | K::Slot)
            && !groups
                .iter()
                .any(|&group| self.sites[group].label == "$body0")
        {
            groups.push(self.add_list(place, "$body0", ListKind::Hard, None, core.end));
        }
        if node.kind() == K::IfNode
            && let Some(otherwise) = child(&node, K::IfNode)
        {
            let (_, span) = self.item_ranges(&otherwise);
            groups.push(self.add_list(
                place,
                "$else-if",
                ListKind::Group,
                Some(ListInput {
                    inner: span.clone(),
                    span,
                    nodes: vec![otherwise],
                }),
                core.end,
            ));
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
                    token.verbatim || !token.kind.is_trivia()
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
                    .any(|token| is_comment(token.kind) || token.verbatim) =>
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

fn has_list_body(node: &SyntaxNode) -> bool {
    matches!(
        node.kind(),
        K::Template
            | K::Enum
            | K::Struct
            | K::Theme
            | K::LayerBlock
            | K::SharedStyle
            | K::InlineStyle
            | K::NestedStyle
            | K::Keyframes
            | K::Frame
            | K::Node
            | K::Slot
            | K::RootBlock
            | K::IfNode
            | K::ForNode
            | K::MatchNode
            | K::NodeArm
            | K::CommandContext
            | K::Choreo
            | K::Edge
            | K::MotionTarget
            | K::Keymap
    ) || node.kind() == K::StandaloneBlock && child(node, K::OpaqueTree).is_none()
}

fn label(node: &SyntaxNode) -> (String, Vec<String>) {
    let node_kind = node.kind();
    let mut aliases = Vec::new();
    let name = match node_kind {
        K::Node => {
            let ast = ast::Node::cast(node.clone()).expect("node role");
            aliases.extend(ast.reference().map(|reference| compact(reference.syntax())));
            for attachment in ast.directives().filter(|directive| {
                directive
                    .key()
                    .is_some_and(|key| key.syntax().text() == "part")
            }) {
                if let Some(payload) = attachment.payload() {
                    let static_name = key(payload.syntax()).or_else(|| {
                        let field = payload.fields().next()?;
                        let expression = field.expression()?;
                        let text = compact(expression.syntax());
                        fret_syntax::decode_string_literal(&text)
                            .or_else(|| (expression.syntax().kind() == K::NameExpr).then_some(text))
                    });
                    aliases.extend(static_name.map(|name| format!("@part({name})")));
                }
            }
            aliases.extend(
                ast.exported_parts()
                    .filter_map(|part| key(part.syntax()))
                    .map(|name| format!("export @part({name})")),
            );
            aliases.first().cloned().or_else(|| {
                ast.name()
                    .map(|name| format!("node {}", compact(name.syntax())))
            })
        }
        K::Slot => key(node).map(|key| {
            let label = format!("slot {key}");
            aliases.push(label.clone());
            label
        }),
        K::Template | K::Enum | K::Struct => child(node, K::Name).map(|name| {
            format!(
                "{} {}",
                direct_words(node)
                    .find(|word| word != "export")
                    .unwrap_or_default(),
                compact(&name)
            )
        }),
        K::LayerBlock | K::Theme | K::Keyframes | K::Keymap | K::Choreo => Some(
            direct_words(node)
                .filter(|word| word != "export")
                .take(2)
                .collect::<Vec<_>>()
                .join(" "),
        ),
        K::SharedStyle | K::InlineStyle => {
            let selectors: Vec<_> = node
                .children()
                .filter(|child| child.kind() == K::Selector)
                .map(|selector| compact(&selector))
                .collect();
            let layer = direct_words(node).skip_while(|word| word != "layer").nth(1);
            let style =
                layer.map_or_else(|| "style".into(), |layer| format!("style layer {layer}"));
            Some(if selectors.is_empty() {
                style
            } else {
                format!("{style} ({})", selectors.join(", "))
            })
        }
        K::NestedStyle => child(node, K::PredRun).map(|predicates| compact(&predicates)),
        K::Property => key(node).map(|name| {
            let tag = node
                .parent()
                .filter(|parent| parent.kind() == K::Node)
                .and_then(|parent| child(parent, K::Name))
                .map(|name| compact(&name));
            fret_data::schema::canonical_property(tag.as_deref().unwrap_or(""), &name).to_owned()
        }),
        K::Actual => {
            let tag = node
                .parent()
                .and_then(SyntaxNode::parent)
                .and_then(|node| child(node, K::Name))
                .map(|name| compact(&name));
            if child(node, K::Binding).is_some() {
                direct_words(node).next().map(|name| {
                    fret_data::schema::canonical_property(tag.as_deref().unwrap_or(""), &name)
                        .into()
                })
            } else {
                Some(
                    match tag.as_deref() {
                        Some("text" | "button" | "rich_text") => "value",
                        Some("icon") => "icon-path",
                        _ => "$positional",
                    }
                    .into(),
                )
            }
        }
        K::Field | K::EnumCase | K::SlotHeadArg => direct_words(node).next(),
        K::RootBlock => Some("root".into()),
        K::On => child(node, K::EventKey).map(|key| format!("on {}", compact(&key))),
        K::Extern | K::Param | K::State | K::Computed | K::Event | K::Action | K::Out | K::Let => {
            let mut words = direct_words(node)
                .filter(|word| !matches!(word.as_str(), "readonly" | "secret" | "inout"));
            words
                .next()
                .zip(words.next())
                .map(|(kind, name)| format!("{kind} {name}"))
        }
        K::Frame => node
            .children_with_tokens()
            .find(|element| !element.kind().is_trivia())
            .map(|element| format!("frame {}", element.text())),
        K::Import => {
            let alias = direct_words(node).skip_while(|word| word != "as").nth(1);
            alias
                .or_else(|| {
                    let literal =
                        ast::token(node, K::String).or_else(|| ast::token(node, K::Raw))?;
                    fret_syntax::decode_string_literal(literal.text())
                })
                .map(|name| format!("import {name}"))
        }
        K::DirectiveAttachment | K::StandaloneLeaf | K::StandaloneBlock => key(node).map(|name| {
            let qualifier = child(node, K::DirectivePayload).and_then(|payload| {
                if matches!(name.as_str(), "class" | "fact" | "cue" | "transition") {
                    return key(&payload);
                }
                if name == "animation" {
                    let field = ast::children::<ast::DirectiveField>(&payload)
                        .find(|field| key(field.syntax()).as_deref() == Some("track"))?;
                    return fret_syntax::decode_string_literal(field.string()?.text());
                }
                None
            });
            qualifier.map_or_else(
                || format!("@{name}"),
                |qualifier| format!("@{name}({qualifier})"),
            )
        }),
        K::ExportPart => key(node).map(|name| format!("export @part({name})")),
        K::FocusEntry | K::ContextEntry | K::StyleFact => key(node),
        K::TokenDefinition | K::TokenExport | K::TokenOverride => {
            child(node, K::TokenPath).map(|path| compact(&path))
        }
        K::NodeArm => child(node, K::Pattern).map(|pattern| compact(&pattern)),
        _ => None,
    };
    (name.unwrap_or_else(|| format!("{node_kind:?}")), aliases)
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
