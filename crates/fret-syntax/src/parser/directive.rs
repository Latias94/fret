use super::*;
use crate::DirectiveOwner;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Form {
    Attachment,
    Leaf,
    Block,
}

fn directive_rule(key: &str) -> Option<(&'static [DirectiveOwner], &'static [Form])> {
    use DirectiveOwner::*;
    use Form::*;
    const ATTACHMENT: &[Form] = &[Attachment];
    const STANDALONE_BLOCK: &[Form] = &[Block];
    const MOTION: &[Form] = &[Attachment, Leaf];
    Some(match key {
        "anchor" => (
            &[
                Theme, Template, Node, Style, Param, Extern, State, Action, Consume, Slot, Pack,
                Arm, For, VirtualFor, Recipe, RecipeCase, Keyframes, Keymap,
            ],
            ATTACHMENT,
        ),
        "branch" => (&[Arm, For, VirtualFor, Slot, RecipeCase], ATTACHMENT),
        "host-path" | "read-only" => (&[Extern], ATTACHMENT),
        "host-action" => (&[Action], ATTACHMENT),
        "secret" | "codec" => (&[Extern, Action], ATTACHMENT),
        "inout" => (&[Param, Consume], ATTACHMENT),
        "forward" | "part" | "export-part" | "visual-from" | "class" | "anchor-to"
        | "container" => (&[Node], ATTACHMENT),
        "theme" => (&[Theme, Node], ATTACHMENT),
        "virtual" => (&[Node, VirtualFor], ATTACHMENT),
        "input-seat" => (&[Template], ATTACHMENT),
        "a11y" | "focus" | "when" => (&[Node, Style], STANDALONE_BLOCK),
        "tokens" => (
            &[Module, Theme, Template, Node, Style, Body],
            STANDALONE_BLOCK,
        ),
        "story" => (&[Module], &[Leaf]),
        "shortcut" => (&[Keymap], &[Leaf]),
        "animation" | "transition" | "cue" | "material" => (&[Node, Style], MOTION),
        _ => return None,
    })
}

impl Parser<'_> {
    pub(super) fn attachments(&mut self, owner: &str) -> usize {
        let mut virtuals = 0;
        while self.kind() == K::At {
            if self.directive(owner, false) == "virtual" {
                virtuals += 1;
            }
        }
        virtuals
    }
    pub(super) fn directive(&mut self, owner: &str, standalone: bool) -> &str {
        self.directive_in(owner, standalone, None)
    }
    pub(super) fn typed_directive(&mut self, owner: DirectiveOwner, standalone: bool) {
        self.directive_in(owner.as_str(), standalone, Some(owner));
    }
    fn directive_in(
        &mut self,
        owner: &str,
        standalone: bool,
        typed: Option<DirectiveOwner>,
    ) -> &str {
        let m = self.mark();
        if !self.expect(K::At) {
            return "";
        }
        let start = self.peek(0).range.start;
        let key = self.key();
        let key_range = TextRange::new(start, self.previous.max(start));
        let args = self.kind() == K::LParen;
        if args {
            self.delimited(K::LParen, K::RParen, |p| {
                p.node(K::DirectivePayload, |p| {
                    if !p.payload(key, owner) {
                        p.node(K::OpaqueTree, |p| p.opaque_contents(K::RParen));
                    }
                });
            });
        }
        let block = standalone && self.kind() == K::LBrace;
        let form = if block {
            Form::Block
        } else if standalone {
            Form::Leaf
        } else {
            Form::Attachment
        };
        let rule = directive_rule(key);
        if let (Some(owner), Some((owners, forms))) = (typed, rule)
            && (!owners.contains(&owner) || !forms.contains(&form))
        {
            self.error_at(
                D::InvalidDirective,
                key_range,
                "directive is not allowed on this owner or in this form",
            );
        }
        let block_only = rule.is_some_and(|(_, forms)| forms == [Form::Block]);
        if block {
            match key {
                "tokens" if !args => self.block(|p| {
                    p.node(K::Property, |p| {
                        p.path();
                        p.expect(K::Colon);
                        p.expr(1);
                        p.leaf_end();
                    })
                }),
                "a11y" | "focus" if !args => self.block(Self::style_item),
                "when" if args && matches!(owner, "style" | "node") => {
                    if owner == "style" {
                        self.block(Self::style_item);
                    } else {
                        self.block(|p| p.body_item("body"));
                    }
                }
                _ => {
                    if rule.is_some() {
                        self.error(D::InvalidDirective, "invalid block directive payload");
                    }
                    self.node(K::OpaqueTree, |p| {
                        let open = p.bump();
                        let recover = !p.balanced.contains(&open.range.start);
                        if p.opaque_contents_until(K::RBrace, recover) {
                            p.inferred_closer(K::RBrace);
                        } else {
                            p.expect(K::RBrace);
                        }
                    });
                }
            }
            self.block_end();
        } else {
            if !args || block_only {
                self.error(
                    D::InvalidDirective,
                    "directive requires its declared payload",
                );
            }
            if standalone {
                self.leaf_end();
            }
        }
        self.finish(
            m,
            if block {
                K::StandaloneBlock
            } else if standalone {
                K::StandaloneLeaf
            } else {
                K::DirectiveAttachment
            },
        );
        key
    }
    fn opaque_contents(&mut self, close: K) {
        self.opaque_contents_until(close, false);
    }
    fn opaque_contents_until(&mut self, close: K, recover: bool) -> bool {
        while !matches!(self.kind(), K::Eof) && self.kind() != close {
            let k = self.kind();
            if recover && k == K::Newline {
                if self.declaration_boundary() {
                    return true;
                }
                self.newlines();
                continue;
            }
            if self.inferred && !self.soft && k == K::Newline {
                break;
            }
            if let Some(end) = k.closer() {
                let recover_nested = recover && !self.balanced.contains(&self.peek(0).range.start);
                let mut at_boundary = false;
                self.node(K::OpaqueTree, |p| {
                    p.bump();
                    at_boundary = p.opaque_contents_until(end, recover_nested);
                    if at_boundary {
                        p.inferred_closer(end);
                    } else {
                        p.expect(end);
                    }
                });
                if at_boundary {
                    return true;
                }
            } else if matches!(
                k,
                K::RParen | K::RBracket | K::RBrace | K::InterpClose | K::FmtClose
            ) {
                self.error(D::UnexpectedToken, "unbalanced opaque tree");
                break;
            } else {
                self.bump();
            }
        }
        false
    }
    fn field<R>(&mut self, key: &str, parse: impl FnOnce(&mut Self) -> R) -> R {
        let mark = self.mark();
        self.expect_word(key);
        self.expect(K::Colon);
        let result = parse(self);
        self.finish(mark, K::DirectiveField);
        result
    }
    fn comma(&mut self) {
        self.expect(K::Comma);
    }
    fn closed(&mut self, values: &[&str]) -> String {
        let s = self.string();
        let v = decode(s);
        if !values.contains(&v.as_str()) {
            self.error(D::InvalidDirective, "invalid directive option");
        }
        v
    }
    fn payload(&mut self, key: &str, owner: &str) -> bool {
        match key {
            "anchor" | "branch" | "host-path" | "host-action" | "codec" | "story" => {
                self.string();
            }
            "read-only" | "secret" => {}
            "inout" => {
                if self.kind() != K::RParen {
                    self.field("required", Self::boolean);
                }
            }
            "forward" => {
                self.key();
                self.comma();
                self.ident(value);
                if self.eat(K::Comma) {
                    if self.at("omitted") {
                        self.field("omitted", |p| p.closed(&["absent", "default"]));
                        if !self.eat(K::Comma) {
                            return true;
                        }
                    }
                    self.field("using", |p| p.choice(&["change", "blur", "enter"]));
                }
            }
            "part" => {
                if self.at("name") && self.next() == K::Colon {
                    self.field("name", |p| p.expr(1));
                } else {
                    self.key();
                }
            }
            "export-part" => {
                self.key();
                if self.eat(K::Eq) {
                    self.key();
                }
                self.comma();
                self.field("cardinality", |p| p.choice(&["one", "optional"]));
            }
            "visual-from" => {
                self.reference();
                self.comma();
                self.list(K::RParen, false, |p| {
                    p.key();
                });
            }
            "class" => {
                self.key();
                self.comma();
                self.expr(1);
            }
            "shortcut" => {
                self.string();
                self.comma();
                self.expr(1);
                if self.eat(K::Comma) {
                    if self.at("route") {
                        self.field("route", Self::string);
                        if !self.eat(K::Comma) {
                            return true;
                        }
                    }
                    self.field("allow_in_text_input", Self::boolean);
                }
            }
            "anchor-to" | "when" => self.expr(1),
            "material" => {
                self.expr(1);
                if self.eat(K::Comma) {
                    self.field("params", |p| {
                        p.node(K::RecordExpr, |p| {
                            p.args(K::LBrace, K::RBrace, true, Self::record_field)
                        })
                    });
                }
            }
            "theme" => {
                if owner == "theme" {
                    if self.at("palette") {
                        self.field("palette", Self::string);
                    } else {
                        self.field("contrast", Self::boolean);
                    }
                } else if owner == "node" {
                    self.field("apply", |p| p.expr(1));
                } else {
                    self.error(D::InvalidDirective, "invalid theme owner");
                }
            }
            "transition" => {
                self.key();
                self.comma();
                self.numeric(Num::Unit);
                self.comma();
                self.string();
            }
            "cue" => {
                self.key();
                self.comma();
                self.expr(1);
                if self.eat(K::Comma) {
                    if self.at("haptic") {
                        self.field("haptic", Self::string);
                        if !self.eat(K::Comma) {
                            return true;
                        }
                    }
                    self.field("param", |p| p.expr(1));
                }
            }
            "virtual" => {
                self.field("adapter", Self::string);
                if owner == "virtual_for" {
                    self.comma();
                    let capacity = self
                        .field("capacity", |p| p.numeric(Num::Uint))
                        .parse::<u64>()
                        .unwrap_or(0);
                    self.comma();
                    let overscan = self
                        .field("overscan", |p| p.numeric(Num::Uint))
                        .parse::<u64>()
                        .unwrap_or(u64::MAX);
                    if overscan >= capacity {
                        self.error(D::InvalidDirective, "invalid virtual capacity or overscan");
                    }
                } else if owner == "node" {
                    if self.eat(K::Comma) {
                        self.field("when", |p| p.expr(1));
                    }
                } else {
                    self.error(D::InvalidDirective, "invalid virtual owner");
                }
            }
            "animation" => {
                if !matches!(owner, "node" | "style") {
                    self.error(D::InvalidDirective, "invalid animation owner");
                }
                self.field("track", Self::string);
                self.comma();
                self.field("frames", Self::string);
                self.comma();
                self.field("duration", |p| p.expr(1));
                self.comma();
                self.field("curve", Self::string);
                let mut previous = 0;
                let mut infinite = false;
                let mut paint = true;
                while self.eat(K::Comma) {
                    let option = self.word();
                    let rank = match option {
                        "delay" => 1,
                        "iterations" => 2,
                        "direction" => 3,
                        "fill" => 4,
                        "phase" => 5,
                        _ => 0,
                    };
                    if rank <= previous {
                        self.error(
                            D::InvalidDirective,
                            "unexpected or out-of-order animation option",
                        );
                        break;
                    }
                    previous = rank;
                    self.field(option, |p| match rank {
                        1 => p.expr(1),
                        2 => {
                            if matches!(p.kind(), K::String | K::Raw) {
                                infinite = p.closed(&["infinite"]) == "infinite";
                            } else if p.numeric(Num::Uint).parse::<u64>().unwrap_or(0) == 0 {
                                p.error(
                                    D::InvalidDirective,
                                    "positive animation iterations required",
                                );
                            }
                        }
                        3 => {
                            p.closed(&["normal", "reverse", "alternate", "alternate-reverse"]);
                        }
                        4 => {
                            p.closed(&["none", "forwards", "backwards", "both"]);
                        }
                        5 => {
                            paint = p.closed(&["paint", "exit", "layout"]) == "paint";
                        }
                        _ => {}
                    });
                }
                if infinite && !paint {
                    self.error(
                        D::InvalidDirective,
                        "infinite animation requires paint phase",
                    );
                }
            }
            "container" => {
                self.field("axis", Self::key);
            }
            "input-seat" => {
                self.ident(value);
            }
            _ => return false,
        }
        true
    }
}
fn decode(s: &str) -> String {
    if let Some(raw) = s.strip_prefix('r') {
        let hashes = raw.bytes().take_while(|&b| b == b'#').count();
        return raw
            .get(hashes + 1..raw.len().saturating_sub(hashes + 1))
            .unwrap_or("")
            .to_owned();
    }
    let mut out = String::new();
    let mut chars = s
        .strip_prefix('"')
        .and_then(|s| s.strip_suffix('"'))
        .unwrap_or("")
        .chars();
    while let Some(c) = chars.next() {
        if c != '\\' {
            out.push(c);
            continue;
        }
        match chars.next() {
            Some('n') => out.push('\n'),
            Some('r') => out.push('\r'),
            Some('t') => out.push('\t'),
            Some('u') => {
                if chars.next() == Some('{') {
                    let digits: String = chars.by_ref().take_while(|&c| c != '}').collect();
                    if let Some(c) = u32::from_str_radix(digits.trim_start_matches('0'), 16)
                        .ok()
                        .and_then(char::from_u32)
                    {
                        out.push(c);
                    }
                }
            }
            Some(c) => out.push(c),
            None => {}
        }
    }
    out
}
