use crate::{
    Diagnostic, DiagnosticCode as D, DirectiveOwner as Owner, GreenElement, GreenNode, GreenToken,
    ParseLimits, SyntaxKind as K, TextRange,
    lexer::{self, LexToken},
};
use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::Arc;
mod directive;
mod expr;
mod items;
mod motion;
mod tree;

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
    Interpolation,
    Directive(crate::DirectiveOwner, bool),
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
pub(crate) struct Parser<'a> {
    source: &'a str,
    tokens: VecDeque<LexToken>,
    children: Vec<GreenElement>,
    diagnostics: Vec<Diagnostic>,
    limits: ParseLimits,
    soft: bool,
    depth: usize,
    previous: u32,
    balanced: HashMap<u32, u32>,
    angles: HashSet<u32>,
    inferred: bool,
    eof: u32,
    frame_end: u32,
    at_source_end: bool,
    parser_errors: usize,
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
        let (balanced, angles) = balanced_openers(&lexed.tokens, limits.depth());
        let mut p = Self {
            source,
            tokens: lexed.tokens.into(),
            children: Vec::new(),
            diagnostics: lexed.diagnostics,
            limits,
            soft: false,
            depth: 0,
            previous: 0,
            balanced,
            angles,
            inferred: false,
            eof,
            frame_end: eof,
            at_source_end,
            parser_errors: 0,
        };
        match entry {
            Entry::Module => p.module(header.expect("selected grammar has a header").end),
            Entry::TokenTree => p.index_trees(),
            Entry::Expr => p.expr(1),
            Entry::Selector => p.selector(false),
            Entry::Path => p.path(),
            Entry::Type => p.type_expr(),
            Entry::Body => {
                p.body_item(Owner::Body);
            }
            Entry::Top => p.top(),
            Entry::Interpolation => p.mode(true, |p| {
                let braced = p.kind() == K::InterpOpen;
                p.interpolation(braced);
            }),
            Entry::Directive(owner, standalone) => {
                p.directive(owner, standalone);
            }
        }
        p.newlines();
        if p.kind() != K::Eof {
            p.error(D::UnexpectedToken, "unexpected trailing input");
        }
        if p.kind() != K::Eof {
            let m = p.mark();
            while p.kind() != K::Eof {
                p.bump();
            }
            p.finish(m, K::ErrorNode);
        }
        p.mark();
        let tail = p.tokens.front().map_or(p.eof, |t| t.range.start);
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
        let root = GreenNode::new(entry.root_kind(), p.children);
        (root, p.diagnostics)
    }
    fn text(&self, t: LexToken) -> &'a str {
        &self.source[t.range.start as usize..t.range.end as usize]
    }
    fn hard(&self, t: LexToken) -> bool {
        t.kind == K::Newline || (t.kind == K::BlockComment && self.text(t).contains('\n'))
    }
    fn visible(&self, t: LexToken) -> bool {
        !t.kind.is_trivia() || (!self.soft && self.hard(t))
    }
    fn exhausted(&self) -> bool {
        self.parser_errors >= self.limits.max_errors.max(1)
    }
    fn peek(&self, n: usize) -> LexToken {
        debug_assert!(n <= 1);
        let offset = if self.exhausted() {
            self.tokens
                .front()
                .map_or(self.frame_end, |t| t.range.start.min(self.frame_end))
        } else {
            if let Some(token) = self
                .tokens
                .iter()
                .copied()
                .take_while(|token| token.range.start < self.frame_end)
                .filter(|&t| self.visible(t))
                .nth(n)
            {
                return token;
            }
            self.frame_end
        };
        LexToken {
            kind: K::Eof,
            range: TextRange::new(offset, offset),
        }
    }
    fn kind(&self) -> K {
        let t = self.peek(0);
        if self.hard(t) && t.kind.is_trivia() {
            K::Newline
        } else {
            t.kind
        }
    }
    fn next(&self) -> K {
        let t = self.peek(1);
        if self.hard(t) && t.kind.is_trivia() {
            K::Newline
        } else {
            t.kind
        }
    }
    fn word(&self) -> &'a str {
        self.text(self.peek(0))
    }
    fn at(&self, w: &str) -> bool {
        self.kind() == K::Ident && self.word() == w
    }
    fn adjacent(&self) -> bool {
        self.previous == self.peek(0).range.start
    }
    fn adjacent_next(&self) -> bool {
        self.peek(0).range.end == self.peek(1).range.start
    }
    fn push(&mut self, t: LexToken) {
        self.children.push(GreenElement::Token(GreenToken {
            kind: t.kind,
            width: t.range.len(),
        }));
    }
    fn bump(&mut self) -> LexToken {
        let target = self.peek(0);
        if target.kind == K::Eof {
            return target;
        }
        while let Some(t) = self.tokens.pop_front() {
            self.push(t);
            if t == target {
                break;
            }
        }
        self.previous = target.range.end;
        target
    }
    fn eat(&mut self, k: K) -> bool {
        if self.kind() == k {
            self.bump();
            true
        } else {
            false
        }
    }
    fn eat_word(&mut self, w: &str) -> bool {
        if self.at(w) {
            self.bump();
            true
        } else {
            false
        }
    }
    fn missing(&mut self, code: D, msg: &str) {
        self.error(code, msg);
        self.missing_token();
    }
    fn missing_token(&mut self) {
        self.children.push(GreenElement::Token(GreenToken {
            kind: K::Missing,
            width: 0,
        }));
    }
    fn inferred_closer(&mut self, closer: K) {
        let offset = self.previous;
        let inferred = self.inferred;
        self.inferred = true;
        self.error_at(
            D::UnexpectedToken,
            TextRange::new(offset, offset),
            &format!("expected {closer:?}"),
        );
        self.inferred = inferred;
        self.missing_token();
    }
    fn expect(&mut self, k: K) -> bool {
        if self.eat(k) {
            true
        } else {
            self.missing(
                if k == K::Colon {
                    D::MissingColon
                } else {
                    D::UnexpectedToken
                },
                &format!("expected {k:?}"),
            );
            false
        }
    }
    fn expect_word(&mut self, w: &str) -> bool {
        if self.eat_word(w) {
            true
        } else {
            self.missing(D::UnexpectedToken, &format!("expected {w}"));
            false
        }
    }
    fn choice(&mut self, words: &[&str]) -> &'a str {
        let w = self.word();
        if self.kind() == K::Ident && words.contains(&w) {
            self.bump();
        } else {
            self.missing(D::UnexpectedToken, "unexpected contextual keyword");
        }
        w
    }
    fn error(&mut self, code: D, msg: &str) {
        self.error_at(code, self.peek(0).range, msg);
    }
    fn error_at(&mut self, code: D, range: TextRange, msg: &str) {
        if self.exhausted() {
            return;
        }
        self.parser_errors += 1;
        if self.diagnostics.len() < self.limits.max_errors.max(1) {
            let mut diagnostic = Diagnostic::new(code, range, msg);
            diagnostic.inferred = self.inferred;
            self.diagnostics.push(diagnostic);
        }
    }
    fn mark(&mut self) -> usize {
        while !self.exhausted()
            && self
                .tokens
                .front()
                .is_some_and(|&t| t.range.start < self.frame_end && !self.visible(t))
        {
            let t = self.tokens.pop_front().unwrap();
            self.push(t);
        }
        self.children.len()
    }
    fn finish(&mut self, mark: usize, kind: K) {
        let children = self.children.split_off(mark);
        // Pratt can construct a left spine without recursive calls. Bound the
        // actual green height too, so equality, destruction and red traversal
        // remain safe on adversarial chains of nested expressions.
        if children.iter().any(|element| matches!(element, GreenElement::Node(node) if node.height() as usize >= self.limits.depth().max(1))) {
            self.error(D::DepthLimitExceeded, "CST depth limit exceeded");
            let mut tokens = Vec::new();
            let mut pending: Vec<_> = children.into_iter().rev().collect();
            while let Some(element) = pending.pop() {
                match element {
                    GreenElement::Node(node) => pending.extend(node.children().iter().rev().cloned()),
                    GreenElement::Token(_) => tokens.push(element),
                }
            }
            self.children.push(GreenElement::Node(GreenNode::new(K::ErrorNode, tokens)));
        } else {
            self.children.push(GreenElement::Node(GreenNode::new(kind, children)));
        }
    }
    fn node(&mut self, kind: K, f: impl FnOnce(&mut Self)) {
        let m = self.mark();
        self.node_from(m, kind, f);
    }
    fn node_from(&mut self, m: usize, kind: K, f: impl FnOnce(&mut Self)) {
        if self.depth >= self.limits.depth() {
            self.missing(D::DepthLimitExceeded, "syntax depth limit exceeded");
            if !matches!(
                self.kind(),
                K::Eof | K::Newline | K::RBrace | K::RParen | K::RBracket
            ) {
                self.bump();
            }
            self.finish(m, K::ErrorNode);
            return;
        }
        self.depth += 1;
        f(self);
        self.depth -= 1;
        self.finish(m, kind);
    }
    fn mode(&mut self, soft: bool, f: impl FnOnce(&mut Self)) {
        let old = self.soft;
        self.soft = soft;
        f(self);
        self.soft = old;
    }
    fn newlines(&mut self) {
        while self.eat(K::Newline) {}
    }
    // Consume line trivia after an operator, then read the continuation in
    // the original mode so its first complete operand can still end the item.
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
    fn declaration_boundary(&self) -> bool {
        let mut tokens = self
            .tokens
            .iter()
            .copied()
            .take_while(|token| token.range.start < self.frame_end);
        let mut hard = false;
        let Some(head) = tokens.find(|&token| {
            hard |= self.hard(token);
            !token.kind.is_trivia()
        }) else {
            return false;
        };
        if !hard {
            return false;
        }
        let next = tokens.find(|&token| !token.kind.is_trivia() || self.hard(token));
        let next_kind = next.map(|token| token.kind);
        match (head.kind, self.text(head), next_kind) {
            (K::At, _, Some(K::Ident)) => true,
            (K::Ident, "style", Some(K::LParen | K::LBrace | K::Ident)) => true,
            (K::Ident, "import", Some(K::String | K::Raw | K::LBrace)) => true,
            (K::Ident, "keymap", Some(K::LBrace | K::Ident)) => true,
            (K::Ident, "export", Some(K::LParen)) => true,
            (K::Ident, "export", Some(K::Ident)) => next.is_some_and(|token| {
                matches!(
                    self.text(token),
                    "import"
                        | "enum"
                        | "struct"
                        | "template"
                        | "theme"
                        | "style"
                        | "keyframes"
                        | "type"
                        | "const"
                        | "context"
                        | "fn"
                )
            }),
            (
                K::Ident,
                "enum" | "struct" | "template" | "theme" | "keyframes" | "extern" | "param"
                | "state" | "computed" | "action" | "layer" | "event" | "forward" | "out" | "let"
                | "choreography" | "type" | "const" | "context" | "fn",
                Some(K::Ident),
            ) => true,
            _ => false,
        }
    }
    fn leaf_end(&mut self) {
        // A local reparse may end just before a sibling or its leading trivia.
        let implicit_end = self.kind() == K::RBrace || self.kind() == K::Eof && self.at_source_end;
        if !implicit_end && !self.eat(K::Semicolon) && !self.eat(K::Newline) {
            self.missing(D::UnexpectedToken, "expected leaf end");
            self.recover_line();
        }
    }
    fn block_end(&mut self) {
        self.eat(K::Semicolon);
    }
    fn recover_line(&mut self) {
        let m = self.mark();
        while !matches!(self.kind(), K::Newline | K::Semicolon | K::Eof) && !self.kind().is_closer()
        {
            self.skip_recovery_token();
        }
        if self.children.len() > m {
            self.finish(m, K::ErrorNode);
        }
        if !self.eat(K::Semicolon) {
            self.eat(K::Newline);
        }
    }
    // A paired group can be skipped as a unit during recovery. Its internal
    // newlines and semicolons cannot terminate the containing item.
    fn skip_recovery_token(&mut self) {
        let token = self.peek(0);
        let end = self.balanced.get(&token.range.start).copied();
        self.bump();
        if let Some(end) = end.filter(|&end| end <= self.frame_end) {
            while self.kind() != K::Eof && self.peek(0).range.start < end {
                self.bump();
            }
        }
    }
    fn progress(&mut self, before: usize) {
        if self.tokens.len() == before && self.kind() != K::Eof {
            let m = self.mark();
            self.bump();
            self.finish(m, K::ErrorNode);
        }
    }
    fn list(&mut self, close: K, optional: bool, mut f: impl FnMut(&mut Self)) {
        if optional && self.kind() == close {
            return;
        }
        loop {
            let before = self.tokens.len();
            f(self);
            if !self.eat(K::Comma) || self.kind() == close {
                break;
            }
            if self.tokens.len() == before || self.kind() == K::Eof {
                break;
            }
        }
    }
    fn type_arguments(&mut self, mut argument: impl FnMut(&mut Self)) {
        let offset = self.peek(0).range.start;
        self.bump();
        let recover = !self.angles.contains(&offset);
        self.mode(true, |p| {
            loop {
                if recover && p.declaration_boundary() {
                    p.inferred_closer(K::Gt);
                    return;
                }
                argument(p);
                if recover && p.declaration_boundary() {
                    p.inferred_closer(K::Gt);
                    return;
                }
                if !p.eat(K::Comma) || matches!(p.kind(), K::Gt | K::Ge | K::Eof) {
                    break;
                }
            }
            if p.kind() == K::Ge {
                p.mark();
                let token = p.tokens.pop_front().expect("visible generic closer");
                let middle = token.range.start + 1;
                p.tokens.push_front(LexToken {
                    kind: K::Eq,
                    range: TextRange::new(middle, token.range.end),
                });
                p.tokens.push_front(LexToken {
                    kind: K::Gt,
                    range: TextRange::new(token.range.start, middle),
                });
            }
            p.expect(K::Gt);
        });
    }
    fn delimited(&mut self, open: K, close: K, f: impl FnOnce(&mut Self)) {
        let offset = self.peek(0).range.start;
        if self.expect(open) {
            // An unclosed group can recover at a physical declaration boundary.
            // Closed groups retain their normal soft-line grammar.
            let inferred = self.inferred;
            let recover = !self.balanced.contains_key(&offset);
            self.inferred |= recover;
            self.mode(!recover, |p| {
                f(p);
                p.expect(close);
            });
            self.inferred = inferred;
        }
    }
    fn args(&mut self, open: K, close: K, optional: bool, f: impl FnMut(&mut Self)) {
        self.delimited(open, close, |p| p.list(close, optional, f));
    }
    fn block(&mut self, mut f: impl FnMut(&mut Self)) {
        if !self.expect(K::LBrace) {
            return;
        }
        if self.depth >= self.limits.depth() {
            self.error(D::DepthLimitExceeded, "block depth limit exceeded");
            let m = self.mark();
            let mut braces = 1usize;
            while !self.exhausted() && self.kind() != K::Eof && braces != 0 {
                match self.bump().kind {
                    K::LBrace => braces += 1,
                    K::RBrace => braces -= 1,
                    _ => {}
                }
            }
            self.finish(m, K::ErrorNode);
            return;
        }
        self.depth += 1;
        self.mode(false, |p| {
            p.newlines();
            while !matches!(p.kind(), K::RBrace | K::Eof) {
                let before = p.tokens.len();
                f(p);
                p.progress(before);
                p.newlines();
            }
            p.expect(K::RBrace);
        });
        self.depth -= 1;
    }
    fn ident(&mut self, valid: fn(&str) -> bool) -> &'a str {
        let t = self.peek(0);
        let s = self.text(t);
        if t.kind == K::Ident && valid(s) {
            self.bump();
        } else {
            self.missing(D::InvalidIdentifier, "expected identifier");
            if t.kind == K::Ident {
                self.bump();
            }
        }
        s
    }
    fn name(&mut self) {
        self.node(K::Name, |p| {
            p.ident(id);
            while p.eat(K::ColonColon) {
                p.ident(id);
            }
        });
    }
    fn path_ref(&mut self, expression: bool) {
        self.node(K::Name, |p| {
            let local = expression && p.word().starts_with('_');
            p.ident(if local { readable_local } else { id });
            if local {
                return;
            }
            let mut has_type_args = false;
            while p.kind() == K::ColonColon {
                let next = p.peek(1);
                if next.kind == K::Lt {
                    if has_type_args {
                        p.error(D::UnexpectedToken, "a path can have only one turbofish");
                    }
                    has_type_args = true;
                    p.node(K::Turbofish, |p| {
                        p.bump();
                        p.type_arguments(Self::type_expr);
                    });
                } else if next.kind == K::Ident && id(p.text(next)) {
                    p.bump();
                    p.ident(id);
                } else {
                    break;
                }
            }
        });
    }
    fn key(&mut self) -> &'a str {
        let start = self.peek(0).range.start;
        let m = self.mark();
        if self.kind() != K::Ident {
            self.missing(D::InvalidIdentifier, "expected surface key");
            self.finish(m, K::SurfaceKey);
            return "";
        }
        self.ident(key_head);
        while self.kind() == K::Minus && self.adjacent() {
            self.bump();
            let t = self.peek(0);
            if !self.adjacent() || !matches!(t.kind, K::Ident | K::NumCandidate) {
                self.missing(D::InvalidIdentifier, "expected adjacent key segment");
                break;
            }
            if t.kind == K::NumCandidate {
                self.split_key_candidate(t);
            }
            let t = self.bump();
            if !segment(self.text(t)) {
                self.error_at(D::InvalidIdentifier, t.range, "invalid surface key segment");
            }
        }
        let end = self.previous;
        self.finish(m, K::SurfaceKey);
        &self.source[start.min(end) as usize..end as usize]
    }
    fn split_key_candidate(&mut self, token: LexToken) {
        let text = self.text(token);
        let width = text
            .bytes()
            .take_while(|byte| byte.is_ascii_alphanumeric() || *byte == b'_')
            .count();
        if width == text.len() {
            return;
        }
        // The digit-led span is still raw at this point. Consume one key
        // segment, then restore ordinary tokenization of its unused suffix.
        let middle = token.range.start + width as u32;
        self.tokens.pop_front();
        let remainder = lexer::lex_candidate_tail(&text[width..], middle);
        for part in remainder.into_iter().rev() {
            self.tokens.push_front(part);
        }
        self.tokens.push_front(LexToken {
            kind: K::NumCandidate,
            range: TextRange::new(token.range.start, middle),
        });
    }
    fn string(&mut self) -> &'a str {
        if matches!(self.kind(), K::String | K::Raw) {
            let t = self.bump();
            self.text(t)
        } else {
            self.missing(D::UnexpectedToken, "expected string");
            ""
        }
    }
    fn motion_reference(&mut self, read_legacy: impl FnOnce(&mut Self)) {
        // TODO(wave-4-cutover): Require Name in play, @animation frames and @theme apply.
        if matches!(self.kind(), K::String | K::Raw) {
            read_legacy(self);
        } else {
            self.name();
        }
    }
    fn numeric(&mut self, mode: Num) -> &'a str {
        if self.kind() != K::NumCandidate {
            self.missing(D::InvalidNumberSuffix, "expected numeric candidate");
            return "";
        }
        let mut t = self.bump();
        if matches!(self.kind(), K::Plus | K::Minus)
            && self.adjacent()
            && self.next() == K::NumCandidate
            && self.adjacent_next()
            && lexer::separated_mantissa_with_exponent_marker(self.text(t))
        {
            // The frozen lexer splits this sign from a mantissa with
            // separators. The value reader owns all three contiguous spans.
            let first_leaf = self.children.len() - 1;
            self.bump();
            t.range.end = self.bump().range.end;
            self.children.truncate(first_leaf);
            self.push(t);
        }
        let s = self.text(t);
        let kind = lexer::number_kind(s);
        let valid = match mode {
            Num::Uint => kind == Some(lexer::NumberKind::Uint),
            Num::Unit => kind == Some(lexer::NumberKind::Unit),
            Num::Any => kind.is_some(),
        };
        if !valid {
            self.error_at(D::InvalidNumberSuffix, t.range, "invalid numeric spelling");
        }
        s
    }
    fn reference(&mut self) {
        self.node(K::Ref, |p| {
            p.expect(K::Amp);
            p.ident(bindable);
        });
    }
    fn path(&mut self) {
        self.node(K::TokenPath, |p| {
            p.key();
            p.path_tail();
        });
    }
    fn path_tail(&mut self) {
        loop {
            if self.eat(K::Dot) {
                self.key();
            } else if self.kind() == K::LBracket {
                self.delimited(K::LBracket, K::RBracket, |p| {
                    p.string();
                });
            } else {
                break;
            }
        }
    }
}
#[derive(Clone, Copy)]
enum Num {
    Any,
    Uint,
    Unit,
}
const BINDINGS: &[K] = &[K::Colon, K::Bind, K::BindForward];
const LAYERS: &[&str] = &["reset", "base", "components", "overrides"];
fn value(s: &str) -> bool {
    let mut parts = s.split('_');
    parts.next().is_some_and(key_head) && parts.all(segment)
}
fn bindable(s: &str) -> bool {
    value(s) && !matches!(s, "true" | "false" | "null" | "match" | "auto" | "let")
}
fn local_bind(s: &str) -> bool {
    s == "_" || s.strip_prefix('_').is_some_and(value) || bindable(s)
}
fn readable_local(s: &str) -> bool {
    s.strip_prefix('_').is_some_and(value)
}
fn type_name(s: &str) -> bool {
    s.as_bytes().first().is_some_and(u8::is_ascii_uppercase)
        && s.bytes().all(|b| b.is_ascii_alphanumeric())
}
fn id(s: &str) -> bool {
    value(s) || type_name(s)
}
fn key_head(s: &str) -> bool {
    s.as_bytes().first().is_some_and(u8::is_ascii_lowercase) && segment(s)
}
fn segment(s: &str) -> bool {
    !s.is_empty()
        && s.bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
}
fn surface_key(s: &str) -> bool {
    let mut parts = s.split('-');
    parts.next().is_some_and(key_head) && parts.all(segment)
}

// Delimiter pairing is a single forward pass. A mismatched closer abandons
// intervening frames, allowing an enclosing declaration block to recover.
fn balanced_openers(tokens: &[LexToken], depth: usize) -> (HashMap<u32, u32>, HashSet<u32>) {
    let mut stack = Vec::with_capacity(depth);
    let mut angle_stack = VecDeque::with_capacity(depth);
    let mut balanced = HashMap::new();
    let mut angles = HashSet::new();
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
        match token.kind {
            K::Lt if depth != 0 => {
                if angle_stack.len() == depth {
                    angle_stack.pop_front();
                }
                angle_stack.push_back(token.range.start);
            }
            K::Gt | K::Ge => {
                if let Some(offset) = angle_stack.pop_back() {
                    angles.insert(offset);
                }
            }
            K::Ident | K::String | K::Raw | K::Comma | K::ColonColon | K::Question | K::Pipe => {}
            kind if kind.is_trivia() => {}
            _ => angle_stack.clear(),
        }
    }
    (balanced, angles)
}
