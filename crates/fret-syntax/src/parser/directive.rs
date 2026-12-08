use super::*;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Form {
    Attachment,
    Leaf,
    Block,
}

fn directive_rule(key: &str) -> Option<(&'static [Owner], &'static [Form])> {
    use Form::*;
    use Owner::*;
    Some(match key {
        "anchor" | "key" => (
            &[
                Theme, Template, Node, Style, Extern, State, Action, Slot, Arm, For, VirtualFor,
                Keyframes, Keymap,
            ],
            &[Attachment],
        ),
        "codec" => (&[Extern, Action], &[Attachment]),
        "deprecated" => (
            &[Declaration, Theme, Template, Param, Action, Slot, Keyframes],
            &[Attachment],
        ),
        "layer" | "story" => (&[Module], &[Leaf]),
        "theme" => (&[Theme, Node], &[Attachment]),
        "tokens" => (
            &[
                Module, Theme, Template, Node, Style, Body, Arm, For, VirtualFor, Slot,
            ],
            &[Block],
        ),
        "style-facts" => (&[Module], &[Block]),
        "part" | "attach-to" | "anchor-to" | "portal-host" | "portal" | "visual-from" | "class"
        | "fact" | "container" => (&[Node], &[Attachment]),
        "focus" => (&[Node], &[Block]),
        "shortcut" => (&[Keymap], &[Leaf]),
        "animation" => (&[Node, Style], &[Attachment, Leaf]),
        "transition" | "cue" => (&[Node, Style, Frame], &[Attachment, Leaf]),
        "material" => (&[Node, Style], &[Attachment, Leaf]),
        "virtual" => (&[Node, VirtualFor], &[Attachment]),
        "bounded" => (&[For], &[Attachment]),
        "branch" => (&[Arm, For, VirtualFor, Slot], &[Attachment]),
        "input-seat" => (&[Node, Template], &[Attachment, Leaf]),
        _ => return None,
    })
}

#[derive(Clone, Copy)]
enum Read {
    Expr,
    String,
    Bool,
    Key,
    Ref,
    Record,
    MotionName,
    ThemeApplication,
    Uint,
    StaticCount,
    Positive,
    Iterations,
    FocusTarget,
    Symbol(&'static [&'static str]),
    StringOption(&'static [&'static str]),
}

type Fields<'a> = HashMap<&'a str, &'a str>;

impl<'a> Parser<'a> {
    pub(super) fn attachments(&mut self, owner: Owner) -> usize {
        let mut virtuals = 0;
        while self.kind() == K::At {
            if self.directive(owner, false) == "virtual" {
                virtuals += 1;
            }
        }
        virtuals
    }

    pub(super) fn directive(&mut self, owner: Owner, standalone: bool) -> &'a str {
        self.directive_with_owner(standalone, |_| owner)
    }

    pub(super) fn directive_with_owner(
        &mut self,
        standalone: bool,
        owner: impl FnOnce(&str) -> Owner,
    ) -> &'a str {
        let mark = self.mark();
        if !self.expect(K::At) {
            return "";
        }
        let start = self.peek(0).range.start;
        let key = self.key();
        let owner = owner(key);
        let range = TextRange::new(start, self.previous.max(start));
        let rule = directive_rule(key);
        let block_only = rule.is_some_and(|(_, forms)| forms == [Form::Block]);
        if matches!(owner, Owner::Declaration | Owner::Param) && key != "deprecated" {
            self.error_at(
                D::InvalidDirective,
                range,
                "expected @deprecated on this declaration",
            );
        }
        if matches!(key, "when" | "a11y" | "forward") {
            self.error_at(D::InvalidDirective, range, "removed directive");
        }
        let args = self.kind() == K::LParen;
        if args {
            self.delimited(K::LParen, K::RParen, |p| {
                p.node(K::DirectivePayload, |p| {
                    if p.kind() == K::RParen {
                        p.error(D::InvalidDirective, "empty directive parentheses");
                    } else if rule.is_none() || block_only {
                        p.node(K::OpaqueTree, |p| {
                            p.trees(K::RParen, false);
                        });
                    } else {
                        p.payload(key, owner);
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
        if let Some((owners, forms)) = rule
            && (!owners.contains(&owner)
                || !form_allowed(owner, form, forms)
                || key == "deprecated" && standalone
                || args == block_only)
        {
            self.error_at(
                D::InvalidDirective,
                range,
                "directive is not allowed on this owner or in this form",
            );
        }
        if block {
            match key {
                "tokens" if !args => self.block(Self::token_entry),
                "style-facts" if !args => self.style_facts(),
                "focus" if !args => self.focus(),
                _ => self.node(K::OpaqueTree, |p| {
                    let open = p.bump();
                    let recover = !p.balanced.contains_key(&open.range.start);
                    p.mode(!recover, |p| {
                        if p.trees(K::RBrace, recover) {
                            p.inferred_closer(K::RBrace);
                        } else {
                            p.expect(K::RBrace);
                        }
                    });
                }),
            }
            self.block_end();
        } else if standalone {
            self.leaf_end();
        }
        self.finish(
            mark,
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

    fn token_entry(&mut self) {
        let is_keyword = |next| !matches!(next, K::Dot | K::LBracket | K::Colon);
        let kind = if self.at("export") && is_keyword(self.next()) {
            K::TokenExport
        } else if self.at("override") && is_keyword(self.next()) {
            K::TokenOverride
        } else {
            K::TokenDefinition
        };
        self.node(kind, |p| {
            if kind == K::TokenOverride {
                p.bump();
                p.ident(value);
                p.expect(K::ColonColon);
                while p.kind() == K::Ident && value(p.word()) && p.next() == K::ColonColon {
                    p.ident(value);
                    p.bump();
                }
            } else if kind == K::TokenExport {
                p.bump();
            }
            p.path();
            p.expect(K::Colon);
            if kind == K::TokenExport {
                p.type_expr();
                p.expect(K::Eq);
            }
            p.expr(1);
            p.leaf_end();
        });
    }

    fn style_facts(&mut self) {
        let mut seen = HashSet::new();
        self.block(|p| {
            p.node(K::StyleFact, |p| {
                let start = p.peek(0).range.start;
                let key = p.key();
                if !seen.insert(key) {
                    p.error_at(
                        D::InvalidDirective,
                        TextRange::new(start, p.previous.max(start)),
                        "duplicate style fact",
                    );
                }
                p.expect(K::Colon);
                p.type_expr();
                p.leaf_end();
            })
        });
    }

    fn focus(&mut self) {
        use Read::*;
        let mut fields = Fields::new();
        self.block(|p| {
            p.read_field(
                K::FocusEntry,
                &[
                    ("up", FocusTarget),
                    ("down", FocusTarget),
                    ("left", FocusTarget),
                    ("right", FocusTarget),
                    ("unavailable", Symbol(&["auto", "block"])),
                    ("scope", String),
                    ("request", Expr),
                ],
                &mut fields,
            );
            p.leaf_end();
        });
    }

    fn read_field(&mut self, kind: K, specs: &[(&str, Read)], fields: &mut Fields<'a>) {
        self.node(kind, |p| {
            let start = p.peek(0).range.start;
            let key = p.key();
            let range = TextRange::new(start, p.previous.max(start));
            let reader = specs
                .iter()
                .find_map(|(name, reader)| (*name == key).then_some(*reader));
            if reader.is_none() {
                p.error_at(D::InvalidDirective, range, "unknown directive field");
            }
            if fields.contains_key(key) {
                p.error_at(D::InvalidDirective, range, "duplicate directive field");
            }
            p.expect(K::Colon);
            let start = p.peek(0).range.start;
            p.read_value(reader.unwrap_or(Read::Expr));
            let text = &p.source[start as usize..p.previous.max(start) as usize];
            fields.entry(key).or_insert(text);
        });
    }

    fn fields(&mut self, specs: &[(&str, Read)], required: &[&str]) -> Fields<'a> {
        let mut fields = Fields::new();
        self.list(K::RParen, true, |p| {
            p.read_field(K::DirectiveField, specs, &mut fields)
        });
        for name in required {
            if !fields.contains_key(name) {
                self.error(
                    D::InvalidDirective,
                    &format!("missing directive field {name}"),
                );
            }
        }
        fields
    }

    fn optional_fields(&mut self, specs: &[(&str, Read)]) {
        if self.eat(K::Comma) {
            self.fields(specs, &[]);
        }
    }

    fn read_value(&mut self, reader: Read) {
        match reader {
            Read::Expr => self.expr(1),
            Read::String => {
                self.string();
            }
            Read::Bool => {
                self.choice(&["true", "false"]);
            }
            Read::Key => {
                self.key();
            }
            Read::Ref => self.reference(),
            Read::Record => self.record_expr(),
            Read::MotionName => self.motion_reference(|p| {
                p.string();
            }),
            Read::ThemeApplication if self.kind() == K::LBracket => self.list_expr(),
            Read::ThemeApplication => {
                self.motion_reference(|p| p.node(K::LiteralExpr, Self::literal))
            }
            Read::StaticCount if self.kind() == K::Ident => self.name(),
            Read::StaticCount => {
                self.numeric(Num::Uint);
            }
            Read::Uint => {
                let start = self.peek(0).range.start;
                let text = self.numeric(Num::Uint);
                if lexer::uint_value(text).is_none()
                    && lexer::number_kind(text) == Some(lexer::NumberKind::Uint)
                {
                    self.error_at(
                        D::InvalidDirective,
                        TextRange::new(start, self.previous),
                        "unsigned integer exceeds u64",
                    );
                }
            }
            Read::Positive => {
                let range = self.peek(0).range;
                if lexer::uint_value(self.numeric(Num::Uint)) == Some(0) {
                    self.error_at(D::InvalidDirective, range, "expected positive integer");
                }
            }
            Read::Iterations => {
                if matches!(self.kind(), K::String | K::Raw) {
                    self.read_value(Read::StringOption(&["infinite"]));
                } else {
                    self.read_value(Read::Positive);
                }
            }
            Read::FocusTarget => {
                if self.kind() == K::Amp {
                    self.reference();
                } else {
                    self.choice(&["auto", "block"]);
                }
            }
            Read::Symbol(options) => {
                self.choice(options);
            }
            Read::StringOption(options) => {
                let range = self.peek(0).range;
                if !options.contains(&decode(self.string()).as_str()) {
                    self.error_at(D::InvalidDirective, range, "invalid directive option");
                }
            }
        }
    }

    pub(super) fn cue_payload(&mut self, marker: bool) {
        if marker {
            self.key();
            self.expect(K::Comma);
        }
        self.expr(1);
        self.optional_fields(&[("haptic", Read::String), ("param", Read::Expr)]);
    }

    fn payload(&mut self, key: &str, owner: Owner) {
        use Read::*;
        match key {
            "anchor" | "key" | "branch" => {
                let range = self.peek(0).range;
                if decode(self.string()).is_empty() {
                    self.error_at(D::InvalidDirective, range, "expected nonempty static ID");
                }
            }
            "codec" | "story" => {
                self.string();
            }
            "deprecated" => {
                self.fields(&[("note", String), ("since", String)], &["note"]);
                return;
            }
            "layer" => {
                self.choice(LAYERS);
            }
            "part" if self.at("name") && self.next() == K::Colon => {
                self.fields(&[("name", Expr)], &["name"]);
                return;
            }
            "part" => {
                self.key();
            }
            "attach-to" => {
                self.reference();
                self.optional_fields(&[("route", Key)]);
                return;
            }
            "anchor-to" => self.expr(1),
            "portal-host" => {
                self.fields(
                    &[
                        ("space", Symbol(&["local"])),
                        ("clip", Symbol(&["panel", "surface"])),
                        ("modal", Symbol(&["local", "surface"])),
                    ],
                    &["space", "clip", "modal"],
                );
                return;
            }
            "portal" => {
                self.fields(&[("to", Ref)], &["to"]);
                return;
            }
            "visual-from" => {
                self.reference();
                self.expect(K::Comma);
                self.list(K::RParen, false, |p| {
                    p.key();
                });
                return;
            }
            "class" | "fact" => {
                self.key();
                self.expect(K::Comma);
                self.expr(1);
            }
            "shortcut" => {
                self.string();
                self.expect(K::Comma);
                self.expr(1);
                self.optional_fields(&[("route", String), ("allow-in-text-input", Bool)]);
                return;
            }
            "material" => {
                self.expr(1);
                self.optional_fields(&[("params", Record)]);
                return;
            }
            "theme" => {
                if owner == Owner::Theme {
                    let fields = self.fields(&[("palette", String), ("contrast", Bool)], &[]);
                    if fields.len() != 1 {
                        self.error(D::InvalidDirective, "expected one theme classification");
                    }
                } else {
                    self.fields(&[("apply", ThemeApplication)], &["apply"]);
                }
                return;
            }
            "transition" => {
                self.key();
                self.expect(K::Comma);
                self.numeric(Num::Unit);
                self.expect(K::Comma);
                self.string();
            }
            "cue" => {
                self.cue_payload(true);
                return;
            }
            "virtual" => {
                self.virtual_payload(owner);
                return;
            }
            "animation" => {
                let fields = self.fields(
                    &[
                        ("track", String),
                        ("frames", MotionName),
                        ("duration", Expr),
                        ("curve", String),
                        ("delay", Expr),
                        ("restart", Expr),
                        ("iterations", Iterations),
                        (
                            "direction",
                            StringOption(&["normal", "reverse", "alternate", "alternate-reverse"]),
                        ),
                        (
                            "fill",
                            StringOption(&["none", "forwards", "backwards", "both"]),
                        ),
                        ("phase", StringOption(&["paint", "layout", "exit"])),
                    ],
                    &["track", "frames", "duration", "curve"],
                );
                if fields
                    .get("iterations")
                    .is_some_and(|value| decode(value) == "infinite")
                    && fields
                        .get("phase")
                        .is_some_and(|value| decode(value) != "paint")
                {
                    self.error(
                        D::InvalidDirective,
                        "infinite animation requires paint phase",
                    );
                }
                return;
            }
            "bounded" => {
                self.fields(&[("max", StaticCount)], &["max"]);
                return;
            }
            "container" => {
                self.fields(&[("axis", Symbol(&["inline", "block"]))], &["axis"]);
                return;
            }
            "input-seat" => {
                self.ident(value);
            }
            _ => return,
        }
        self.eat(K::Comma);
    }

    fn virtual_payload(&mut self, owner: Owner) {
        use Read::*;
        if owner != Owner::VirtualFor {
            self.fields(
                &[
                    ("adapter", String),
                    ("when", Expr),
                    ("frozen-rows", Uint),
                    ("frozen-cols", Uint),
                ],
                &["adapter"],
            );
            return;
        }
        let fields = self.fields(
            &[
                ("adapter", String),
                ("capacity", StaticCount),
                ("rows", StaticCount),
                ("cols", StaticCount),
                ("overscan", Uint),
            ],
            &["adapter"],
        );
        let overscan = match fields.get("overscan") {
            Some(text) => {
                let Some(value) = lexer::uint_value(text) else {
                    // The unsigned field reader has already diagnosed the value.
                    return;
                };
                value
            }
            None => 0,
        };
        let capacity = |text: &str| {
            if text.as_bytes().first().is_some_and(u8::is_ascii_alphabetic) {
                // Check symbolic bounds after linking the constant.
                return Ok(None);
            }
            lexer::uint_value(text)
                .filter(|&size| overscan < size)
                .map(Some)
                .ok_or(())
        };
        let valid = match (
            fields.get("capacity"),
            fields.get("rows"),
            fields.get("cols"),
        ) {
            (Some(cap), None, None) => capacity(cap).is_ok(),
            (None, Some(rows), Some(cols)) => match (capacity(rows), capacity(cols)) {
                (Ok(Some(rows)), Ok(Some(cols))) => rows.checked_mul(cols).is_some(),
                (Ok(_), Ok(_)) => true,
                _ => false,
            },
            _ => false,
        };
        if !valid {
            self.error(D::InvalidDirective, "invalid virtual capacity or overscan");
        }
    }
}

fn form_allowed(owner: Owner, form: Form, forms: &[Form]) -> bool {
    forms.contains(&form)
        || form == Form::Leaf
            && matches!(
                owner,
                Owner::Node | Owner::Arm | Owner::For | Owner::VirtualFor | Owner::Slot
            )
            && forms.contains(&Form::Attachment)
}

pub(super) fn decode(s: &str) -> String {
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
                    if let Some(c) = u32::from_str_radix(&digits, 16)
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
