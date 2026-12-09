use crate::{
    Diagnostic, DiagnosticCode as D, DirectiveOwner as Owner, GreenElement, GreenNode, GreenToken,
    ParseLimits, SyntaxKind as K, TextRange,
    lexer::{self, LexToken},
};
use std::collections::{HashMap, VecDeque};
use std::sync::Arc;

mod body;
mod directive;
mod expr;
mod items;
mod motion;
mod selector;
mod tree;

pub use directive::BuiltinDirective;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Entry {
    Module,
    TokenTree,
    Expr,
    Selector,
    Path,
    Type,
    Body,
    Top,
    SkinProp,
    Interpolation,
    Directive(Owner, bool),
}

impl Entry {
    pub(crate) fn root_kind(self) -> K {
        match self {
            Self::Module => K::Module,
            Self::TokenTree => K::TokenTree,
            _ => K::Fragment,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum NlMode {
    Hard,
    Soft,
}

pub(crate) struct Parser<'a> {
    source: &'a str,
    tokens: VecDeque<LexToken>,
    children: Vec<GreenElement>,
    diagnostics: Vec<Diagnostic>,
    limits: ParseLimits,
    mode: NlMode,
    depth: usize,
    loop_depth: usize,
    previous: u32,
    balanced: HashMap<u32, u32>,
    eof: u32,
    at_source_end: bool,
    errors: usize,
}

impl<'a> Parser<'a> {
    pub(crate) fn run(
        source: &'a str,
        mut lexed: lexer::Lexed,
        limits: ParseLimits,
        entry: Entry,
        header: Option<crate::revision::Header>,
        at_source_end: bool,
    ) -> (Arc<GreenNode>, Vec<Diagnostic>) {
        let end = source.len() as u32;
        let eof = lexed.truncation.unwrap_or(end);
        lexed.tokens.pop();
        if eof < end {
            lexed.tokens.pop();
        }
        let balanced = balanced_openers(&lexed.tokens);
        let mut p = Self {
            source,
            tokens: lexed.tokens.into(),
            children: Vec::new(),
            diagnostics: lexed.diagnostics,
            limits,
            mode: NlMode::Hard,
            depth: 0,
            loop_depth: 0,
            previous: 0,
            balanced,
            eof,
            at_source_end,
            errors: 0,
        };
        match entry {
            Entry::Module => p.module(header.map_or(0, |header| header.end)),
            Entry::TokenTree => p.with_mode(NlMode::Soft, |p| p.index_trees(K::Eof)),
            Entry::Expr => p.expr(),
            Entry::Selector => p.selector(false),
            Entry::Path => p.path(),
            Entry::Type => p.type_expr(),
            Entry::Body => p.body_item(),
            Entry::Top => p.top(),
            Entry::SkinProp => p.property(),
            Entry::Interpolation => p.with_mode(NlMode::Soft, |p| {
                p.interpolation(p.kind() == K::InterpOpen);
            }),
            Entry::Directive(owner, standalone) => p.directive_fragment(owner, standalone),
        }
        p.newlines();
        if p.kind() != K::Eof {
            let mark = p.mark();
            p.error(D::UnexpectedToken, "unexpected trailing input");
            while p.kind() != K::Eof {
                p.bump();
            }
            if p.children.len() != mark {
                p.finish(mark, K::ErrorNode);
            }
        }
        p.mark();
        let tail = p.tokens.front().map_or(p.eof, |token| token.range.start);
        if tail < end {
            let mark = p.children.len();
            p.push(LexToken {
                kind: K::ErrorToken,
                range: TextRange::new(tail, end),
            });
            p.finish(mark, K::ErrorNode);
        }
        p.push(LexToken {
            kind: K::Eof,
            range: TextRange::new(end, end),
        });
        (GreenNode::new(entry.root_kind(), p.children), p.diagnostics)
    }

    fn text(&self, token: LexToken) -> &'a str {
        &self.source[token.range.start as usize..token.range.end as usize]
    }

    fn hard_nl(&self, token: LexToken) -> bool {
        token.kind == K::Newline || token.kind == K::BlockComment && self.text(token).contains('\n')
    }

    fn visible(&self, token: LexToken) -> bool {
        !token.kind.is_trivia() || (self.mode == NlMode::Hard && self.hard_nl(token))
    }

    fn exhausted(&self) -> bool {
        self.errors >= self.limits.max_errors.max(1)
    }

    fn peek(&self, index: usize) -> LexToken {
        let offset = if self.exhausted() {
            self.tokens
                .front()
                .map_or(self.eof, |token| token.range.start)
        } else if let Some(token) = self
            .tokens
            .iter()
            .copied()
            .filter(|&t| self.visible(t))
            .nth(index)
        {
            return token;
        } else {
            self.eof
        };
        LexToken {
            kind: K::Eof,
            range: TextRange::new(offset, offset),
        }
    }

    fn kind(&self) -> K {
        let token = self.peek(0);
        if self.hard_nl(token) {
            K::Newline
        } else {
            token.kind
        }
    }

    fn word(&self) -> &'a str {
        self.text(self.peek(0))
    }

    fn at(&self, word: &str) -> bool {
        self.kind() == K::Ident && self.word() == word
    }

    fn adjacent(&self) -> bool {
        self.previous == self.peek(0).range.start
    }

    fn push(&mut self, token: LexToken) {
        self.children.push(GreenElement::Token(GreenToken {
            kind: token.kind,
            width: token.range.len(),
        }));
    }

    fn bump(&mut self) -> LexToken {
        let target = self.peek(0);
        if target.kind != K::Eof {
            while let Some(token) = self.tokens.pop_front() {
                self.push(token);
                if token == target {
                    break;
                }
            }
            self.previous = target.range.end;
        }
        target
    }

    fn eat(&mut self, kind: K) -> bool {
        let matched = self.kind() == kind;
        if matched {
            self.bump();
        }
        matched
    }

    fn eat_word(&mut self, word: &str) -> bool {
        let matched = self.at(word);
        if matched {
            self.bump();
        }
        matched
    }

    fn expect(&mut self, kind: K) -> bool {
        if self.eat(kind) {
            return true;
        }
        let code = if kind == K::Colon {
            D::MissingColon
        } else {
            D::UnexpectedToken
        };
        self.missing(code, &format!("expected {kind:?}"));
        false
    }

    fn expect_word(&mut self, word: &str) -> bool {
        if self.eat_word(word) {
            return true;
        }
        self.missing(D::UnexpectedToken, &format!("expected {word}"));
        false
    }

    fn missing(&mut self, code: D, message: &str) {
        self.error(code, message);
        self.missing_token();
    }

    fn missing_token(&mut self) {
        self.children.push(GreenElement::Token(GreenToken {
            kind: K::Missing,
            width: 0,
        }));
    }

    fn inferred_closer(&mut self, closer: K) {
        let previous = self.previous;
        let before = self.diagnostics.len();
        self.error_at(
            D::UnexpectedToken,
            TextRange::new(previous, previous),
            &format!("expected {closer:?}"),
        );
        if let Some(diagnostic) = self.diagnostics.get_mut(before) {
            diagnostic.inferred = true;
        }
        self.missing_token();
    }

    fn error(&mut self, code: D, message: &str) {
        self.error_at(code, self.peek(0).range, message);
    }

    fn error_at(&mut self, code: D, range: TextRange, message: &str) {
        if !self.exhausted() {
            self.errors += 1;
            if self.diagnostics.len() < self.limits.max_errors.max(1) {
                self.diagnostics.push(Diagnostic::new(code, range, message));
            }
        }
    }

    fn mark(&mut self) -> usize {
        while !self.exhausted()
            && self
                .tokens
                .front()
                .is_some_and(|&token| !self.visible(token))
        {
            if let Some(token) = self.tokens.pop_front() {
                self.push(token);
            }
        }
        self.children.len()
    }

    fn finish(&mut self, mark: usize, kind: K) {
        let children = self.children.split_off(mark);
        // Bound the green height independently of recursion. Pratt chains can
        // otherwise create arbitrarily deep left spines without recursing.
        let node = if children.iter().any(|element| {
            matches!(element,
                GreenElement::Node(node) if node.height() as usize >= self.limits.depth().max(1)
            )
        }) {
            self.error(D::DepthLimitExceeded, "CST depth limit exceeded");
            let mut tokens = Vec::new();
            let mut pending: Vec<_> = children.into_iter().rev().collect();
            while let Some(element) = pending.pop() {
                match element {
                    GreenElement::Node(node) => {
                        pending.extend(node.children().iter().rev().cloned())
                    }
                    GreenElement::Token(_) => tokens.push(element),
                }
            }
            GreenNode::new(K::ErrorNode, tokens)
        } else {
            GreenNode::new(kind, children)
        };
        self.children.push(GreenElement::Node(node));
    }

    fn node(&mut self, kind: K, parse: impl FnOnce(&mut Self)) {
        let mark = self.mark();
        self.node_from(mark, kind, parse);
    }

    fn node_from(&mut self, mark: usize, kind: K, parse: impl FnOnce(&mut Self)) {
        if self.depth >= self.limits.depth() {
            self.missing(D::DepthLimitExceeded, "syntax depth limit exceeded");
            if !matches!(self.kind(), K::Eof | K::Newline) && !self.kind().is_closer() {
                self.skip_recovery_token();
            }
            self.finish(mark, K::ErrorNode);
            return;
        }
        self.depth += 1;
        parse(self);
        self.depth -= 1;
        self.finish(mark, kind);
    }

    // Each production restores its enclosing newline mode on return. In
    // particular, a Hard block nested in a Soft list still has item endings.
    fn with_mode(&mut self, mode: NlMode, parse: impl FnOnce(&mut Self)) {
        let enclosing = self.mode;
        self.mode = mode;
        parse(self);
        self.mode = enclosing;
    }

    fn newlines(&mut self) {
        while self.eat(K::Newline) {}
    }

    fn head_after_newlines(&self) -> Option<LexToken> {
        (!self.exhausted())
            .then(|| self.tokens.iter().copied().find(|t| !t.kind.is_trivia()))
            .flatten()
    }

    fn lines_before(&mut self, kind: K) {
        if self.kind() == K::Newline
            && self
                .head_after_newlines()
                .is_some_and(|token| token.kind == kind)
        {
            self.newlines();
        }
    }

    fn lines_before_word(&mut self, words: &[&str]) {
        if self.kind() == K::Newline
            && self
                .head_after_newlines()
                .is_some_and(|token| token.kind == K::Ident && words.contains(&self.text(token)))
        {
            self.newlines();
        }
    }

    fn eat_cont(&mut self, operator: K) -> bool {
        if !self.eat(operator) {
            return false;
        }
        self.newlines();
        true
    }

    fn expect_cont(&mut self, operator: K) -> bool {
        if !self.expect(operator) {
            return false;
        }
        self.newlines();
        true
    }

    // Once a continuation is required, a new line can begin an operand.
    // Keep a recognizable declaration when its opening tokens cannot be an
    // operand together. This is only a recovery boundary in Hard mode.
    fn declaration_after_line(&self) -> bool {
        let mut hard_line = false;
        let mut tokens = self.tokens.iter().copied();
        let Some(head) = tokens.find(|&token| {
            hard_line |= self.hard_nl(token);
            !token.kind.is_trivia()
        }) else {
            return false;
        };
        if !hard_line {
            return false;
        }
        let next = tokens.find(|&token| !token.kind.is_trivia() || self.hard_nl(token));
        let next_kind = next.map(|token| token.kind);
        matches!(
            (head.kind, self.text(head), next_kind),
            (K::At, _, _)
                | (K::Ident, "import", Some(K::String | K::Raw | K::LBrace))
                | (K::Ident, "keymap", Some(K::LBrace | K::Ident))
                | (K::Ident, "export", Some(K::LParen | K::LBrace | K::Ident))
                | (
                    K::Ident,
                    "enum"
                        | "struct"
                        | "type"
                        | "tokens"
                        | "theme"
                        | "skin"
                        | "component"
                        | "keyframes"
                        | "const"
                        | "context"
                        | "fn"
                        | "extern"
                        | "action"
                        | "state"
                        | "computed"
                        | "out"
                        | "event"
                        | "choreography"
                        | "let",
                    Some(K::Ident),
                )
        )
    }

    fn leaf_end(&mut self) {
        let implicit = self.kind() == K::RBrace || self.kind() == K::Eof && self.at_source_end;
        if !implicit && !self.eat(K::Semicolon) && !self.eat(K::Newline) {
            self.missing(D::UnexpectedToken, "expected item terminator");
            self.recover_line();
        }
    }

    fn block_end(&mut self) {
        self.eat(K::Semicolon);
    }

    fn recover_line(&mut self) {
        let mark = self.mark();
        while !matches!(self.kind(), K::Newline | K::Semicolon | K::Eof) && !self.kind().is_closer()
        {
            self.skip_recovery_token();
        }
        if self.children.len() > mark {
            self.finish(mark, K::ErrorNode);
        }
        if !self.eat(K::Semicolon) {
            self.eat(K::Newline);
        }
    }

    // An internal newline or semicolon in a paired group cannot terminate
    // the enclosing item during recovery.
    fn skip_recovery_token(&mut self) {
        let token = self.bump();
        if let Some(&end) = self.balanced.get(&token.range.start) {
            while self.kind() != K::Eof && self.peek(0).range.start < end {
                self.bump();
            }
        }
    }

    fn progress(&mut self, before: usize) {
        if self.tokens.len() == before && self.kind() != K::Eof {
            let mark = self.mark();
            self.bump();
            self.finish(mark, K::ErrorNode);
        }
    }

    fn list(&mut self, close: K, optional: bool, mut parse: impl FnMut(&mut Self)) {
        if optional && self.kind() == close {
            return;
        }
        loop {
            parse(self);
            if !self.eat(K::Comma) || matches!(self.kind(), K::Eof) || self.kind() == close {
                break;
            }
        }
    }

    fn angle_list(&mut self, mut item: impl FnMut(&mut Self)) {
        if !self.expect(K::Lt) {
            return;
        }
        self.with_mode(NlMode::Soft, |p| {
            loop {
                if p.declaration_after_line() {
                    p.inferred_closer(K::Gt);
                    return;
                }
                item(p);
                if p.declaration_after_line() {
                    p.inferred_closer(K::Gt);
                    return;
                }
                if !p.eat(K::Comma)
                    || matches!(p.kind(), K::Gt | K::Ge | K::GtGt | K::GtGtEq | K::Eof)
                {
                    break;
                }
            }
            let tail = match p.kind() {
                K::Ge => Some(K::Eq),
                K::GtGt => Some(K::Gt),
                K::GtGtEq => Some(K::Ge),
                _ => None,
            };
            if let Some(kind) = tail {
                p.split_token(&[(K::Gt, 1)], kind);
            }
            p.expect(K::Gt);
        });
    }

    // Replace a lexical candidate by source-aligned pieces. The final piece
    // retains the rest of the original range and no text is synthesized.
    fn split_token(&mut self, prefixes: &[(K, u32)], tail: K) {
        let current = self.peek(0);
        self.mark();
        if self.tokens.front() != Some(&current) {
            return;
        }
        self.tokens.pop_front();
        let mut start = current.range.end;
        let width: u32 = prefixes.iter().map(|&(_, width)| width).sum();
        let tail_start = current.range.start + width;
        self.tokens.push_front(LexToken {
            kind: tail,
            range: TextRange::new(tail_start, start),
        });
        start = tail_start;
        for &(kind, width) in prefixes.iter().rev() {
            let end = start;
            start -= width;
            self.tokens.push_front(LexToken {
                kind,
                range: TextRange::new(start, end),
            });
        }
    }

    fn delimited(&mut self, open: K, close: K, parse: impl FnOnce(&mut Self)) {
        let offset = self.peek(0).range.start;
        if self.expect(open) {
            let paired = self.balanced.contains_key(&offset);
            // Incomplete lists synchronize at the first hard boundary.
            let mode = if paired { NlMode::Soft } else { self.mode };
            self.with_mode(mode, |p| {
                parse(p);
                if paired {
                    p.expect(close);
                } else if !p.eat(close) {
                    p.inferred_closer(close);
                }
            });
        }
    }

    fn args(&mut self, open: K, close: K, optional: bool, parse: impl FnMut(&mut Self)) {
        self.delimited(open, close, |p| p.list(close, optional, parse));
    }

    fn block(&mut self, mut parse: impl FnMut(&mut Self)) {
        self.lines_before(K::LBrace);
        if !self.expect(K::LBrace) {
            return;
        }
        self.with_mode(NlMode::Hard, |p| {
            p.newlines();
            while !matches!(p.kind(), K::RBrace | K::Eof) {
                let before = p.tokens.len();
                parse(p);
                p.progress(before);
                p.newlines();
            }
            p.expect(K::RBrace);
        });
    }

    fn ident(&mut self, valid: fn(&str) -> bool) -> Option<LexToken> {
        let token = self.peek(0);
        if token.kind == K::Ident && valid(self.text(token)) {
            return Some(self.bump());
        }
        self.missing(D::InvalidIdentifier, "expected identifier");
        if token.kind == K::Ident {
            self.bump();
        }
        None
    }

    fn key(&mut self) -> Option<LexToken> {
        let mut key = None;
        self.node(K::SurfaceKey, |p| key = p.ident(value));
        key
    }

    fn symbol(&mut self, valid: fn(&str) -> bool) -> Option<LexToken> {
        let mut name = None;
        self.node(K::Name, |p| name = p.ident(valid));
        name
    }

    fn name(&mut self) {
        self.node(K::Name, |p| {
            p.ident(id);
            p.name_tail();
        });
    }

    fn name_tail(&mut self) {
        while self.eat(K::ColonColon) {
            self.ident(id);
        }
    }

    fn path_ref(&mut self) {
        self.node(K::Name, |p| {
            p.ident(id);
            while p.kind() == K::ColonColon {
                let mark = p.mark();
                p.bump();
                if p.kind() == K::Lt {
                    p.node_from(mark, K::Turbofish, |p| p.type_args());
                } else {
                    p.ident(id);
                }
            }
        });
    }

    fn string(&mut self) {
        if matches!(self.kind(), K::String | K::Raw) {
            self.bump();
        } else {
            self.missing(D::UnexpectedToken, "expected string");
        }
    }

    fn reference(&mut self) {
        self.node(K::Ref, |p| {
            p.expect(K::Amp);
            p.require_adjacency("expected a handle name immediately after '&'");
            p.ident(bindable);
        });
    }

    fn require_adjacency(&mut self, message: &str) {
        if !self.adjacent() {
            self.error(D::InvalidIdentifier, message);
        }
    }

    fn path(&mut self) {
        self.node(K::TokenPath, |p| {
            let mut segment = p.ident(id);
            while p.eat(K::ColonColon) {
                if let Some(segment) = segment.filter(|&token| !bindable(p.text(token))) {
                    p.error_at(
                        D::InvalidIdentifier,
                        segment.range,
                        "token path namespace must be a value name",
                    );
                }
                segment = p.ident(id);
            }
            loop {
                if p.eat(K::Dot) {
                    p.key();
                } else if p.kind() == K::LBracket && matches!(p.peek(1).kind, K::String | K::Raw) {
                    p.delimited(K::LBracket, K::RBracket, Self::string);
                } else {
                    break;
                }
            }
        });
    }
}

const BINDINGS: &[K] = &[K::Colon, K::Bind, K::BindForward];

/// Checks the `V` spelling used by property keys, field names and token keys.
pub fn value(text: &str) -> bool {
    if scalar_word(text) {
        return false;
    }
    let (head, leading_underscore) = text
        .strip_prefix('_')
        .map_or((text, false), |rest| (rest, true));
    let mut segments = head.split('_');
    segments.next().is_some_and(|first| {
        segment(first)
            && (leading_underscore || first.as_bytes().first().is_some_and(u8::is_ascii_lowercase))
    }) && segments.all(segment)
}

fn bindable(text: &str) -> bool {
    value(text)
        && !matches!(
            text,
            "let"
                | "if"
                | "else"
                | "match"
                | "for"
                | "in"
                | "when"
                | "as"
                | "part"
                | "export"
                | "override"
                | "slot"
                | "fill"
                | "on"
                | "set"
                | "emit"
                | "provide"
                | "consume"
                | "command_context"
        )
}

fn local_bind(text: &str) -> bool {
    text == "_" || bindable(text)
}

fn type_name(text: &str) -> bool {
    text.as_bytes().first().is_some_and(u8::is_ascii_uppercase)
        && text.bytes().all(|byte| byte.is_ascii_alphanumeric())
}

fn id(text: &str) -> bool {
    bindable(text) || type_name(text)
}

fn member(text: &str) -> bool {
    value(text) || type_name(text)
}

fn scalar_word(text: &str) -> bool {
    matches!(text, "true" | "false" | "null")
}

fn segment(text: &str) -> bool {
    !text.is_empty()
        && text
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit())
}

fn tuple_index(text: &str) -> bool {
    !text.is_empty()
        && (text == "0" || !text.starts_with('0'))
        && text.bytes().all(|byte| byte.is_ascii_digit())
}

// The lexer bounds the physical delimiter stack. This pass identifies which
// groups can be skipped as a unit when recovering from a syntax error.
fn balanced_openers(tokens: &[LexToken]) -> HashMap<u32, u32> {
    let mut stack = Vec::new();
    let mut balanced = HashMap::new();
    for token in tokens {
        if let Some(close) = token.kind.closer() {
            stack.push((close, token.range.start));
        } else if token.kind.is_closer() {
            while let Some((close, offset)) = stack.pop() {
                if close == token.kind {
                    balanced.insert(offset, token.range.end);
                    break;
                }
            }
        }
    }
    balanced
}
