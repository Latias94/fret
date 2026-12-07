use super::*;

impl Parser<'_> {
    pub(super) fn module(&mut self, header_end: u32) {
        self.newlines();
        let mark = self.mark();
        while self
            .tokens
            .front()
            .is_some_and(|t| t.range.start < header_end)
        {
            let token = self.tokens.pop_front().unwrap();
            self.previous = token.range.end;
            self.push(token);
        }
        self.finish(mark, K::FretHeader);
        self.newlines();
        while self.kind() != K::Eof {
            let before = self.tokens.len();
            self.top();
            self.progress(before);
            self.newlines();
        }
    }

    pub(super) fn top(&mut self) {
        let mark = self.mark();
        let exported = self.eat_word("export");
        let kind = match self.word() {
            "import" => K::Import,
            "enum" => K::Enum,
            "struct" => K::Struct,
            "template" => K::Template,
            "theme" => K::Theme,
            "style" => K::SharedStyle,
            "keyframes" => K::Keyframes,
            _ if exported => {
                self.error(D::UnexpectedToken, "expected exportable declaration");
                self.recover_line();
                self.finish(mark, K::ErrorNode);
                return;
            }
            "extern" => K::Extern,
            "state" => K::State,
            "computed" => K::Computed,
            "action" => K::Action,
            "layer" => K::LayerBlock,
            "keymap" => K::Keymap,
            _ if self.kind() == K::At => {
                self.directive(Owner::Module, true);
                return;
            }
            _ => {
                self.error(D::UnexpectedToken, "expected module item");
                self.recover_line();
                return;
            }
        };
        self.node_from(mark, kind, |p| match kind {
            K::Import => p.import(),
            K::Enum => p.enum_decl(),
            K::Struct => p.struct_decl(),
            K::Template => {
                p.bump();
                p.type_decl_name();
                p.attachments(Owner::Template);
                p.block(|p| p.body_item(Owner::Template));
                p.block_end();
            }
            K::Theme => {
                p.bump();
                p.ident(value);
                p.attachments(Owner::Theme);
                p.block(Self::theme_item);
                p.block_end();
            }
            K::SharedStyle => p.style(true),
            K::Keyframes => p.keyframes(),
            K::LayerBlock => p.layer(),
            K::Keymap => p.keymap(),
            K::Action => p.action(),
            _ => p.value_declaration(kind),
        });
    }

    fn import(&mut self) {
        self.bump();
        self.string();
        if self.eat_word("as") {
            self.ident(bindable);
        }
        self.leaf_end();
    }

    fn type_decl_name(&mut self) {
        self.node(K::Name, |p| {
            p.ident(type_name);
        });
    }

    fn enum_decl(&mut self) {
        self.bump();
        self.type_decl_name();
        self.args(K::LBrace, K::RBrace, false, |p| {
            p.node(K::EnumCase, |p| {
                p.ident(id);
                if p.kind() == K::LParen {
                    p.delimited(K::LParen, K::RParen, Self::type_expr);
                }
            });
        });
        self.block_end();
    }

    fn struct_decl(&mut self) {
        self.bump();
        self.type_decl_name();
        self.block(|p| {
            p.node(K::Field, |p| {
                p.ident(value);
                p.expect(K::Colon);
                p.type_expr();
                if p.eat(K::Eq) {
                    p.expr(1);
                }
                if !p.eat(K::Comma) {
                    p.leaf_end();
                }
            });
        });
        self.block_end();
    }

    fn theme_item(&mut self) {
        match self.word() {
            "import" => self.node(K::Import, Self::import),
            "layer" => self.node(K::LayerBlock, Self::layer),
            _ if self.kind() == K::At => {
                self.directive(Owner::Theme, true);
            }
            _ => self.sheet_item(),
        }
    }

    fn sheet_item(&mut self) {
        let mark = self.mark();
        self.eat_word("export");
        if self.at("style") {
            self.node_from(mark, K::SharedStyle, |p| p.style(true));
        } else {
            self.error(D::UnexpectedToken, "expected style declaration");
            self.recover_line();
            self.finish(mark, K::ErrorNode);
        }
    }

    fn layer(&mut self) {
        self.bump();
        self.choice(LAYERS);
        self.block(Self::sheet_item);
        self.block_end();
    }

    fn style(&mut self, shared: bool) {
        self.bump();
        if self.eat_word("layer") {
            self.choice(LAYERS);
        }
        if shared || self.kind() == K::LParen {
            self.args(K::LParen, K::RParen, false, |p| p.selector(false));
        }
        self.attachments(Owner::Style);
        self.block(Self::style_item);
        self.block_end();
    }

    fn style_item(&mut self) {
        match self.kind() {
            K::At => {
                self.directive(Owner::Style, true);
            }
            K::Dot | K::Colon | K::LBracket => self.node(K::NestedStyle, |p| {
                p.node(K::PredRun, |p| p.predicates(false, true));
                p.block(Self::style_item);
                p.block_end();
            }),
            _ => self.property(),
        }
    }

    fn keymap(&mut self) {
        self.bump();
        if self.kind() == K::Ident && type_name(self.word()) {
            self.ident(type_name);
        }
        self.attachments(Owner::Keymap);
        self.block(|p| {
            p.directive(Owner::Keymap, true);
        });
        self.block_end();
    }

    pub(super) fn type_expr(&mut self) {
        self.node(K::TypeExpr, |p| {
            if matches!(p.kind(), K::String | K::Raw) {
                p.string();
                while p.eat(K::Pipe) {
                    p.string();
                }
            } else {
                p.name();
                if p.kind() == K::Lt {
                    p.type_arguments(Self::type_expr);
                }
            }
            p.eat(K::Question);
        });
    }

    fn mode_modifier(&mut self) {
        if self.eat_word("inout") {
            self.eat(K::Bang);
            while self.at("inout") {
                self.error(D::DuplicateModifier, "duplicate declaration modifier");
                self.bump();
                self.eat(K::Bang);
            }
        }
    }

    fn extern_modifiers(&mut self) {
        let mut seen = 0;
        while matches!(self.word(), "readonly" | "secret") {
            let flag = if self.at("readonly") { 1 } else { 2 };
            if seen & flag != 0 {
                self.error(D::DuplicateModifier, "duplicate declaration modifier");
            } else if flag == 1 && seen & 2 != 0 {
                self.error(D::UnexpectedToken, "readonly must precede secret");
            }
            seen |= flag;
            self.bump();
        }
    }

    fn value_declaration(&mut self, kind: K) {
        self.bump();
        match kind {
            K::Extern => self.extern_modifiers(),
            K::Param => self.mode_modifier(),
            _ => {}
        }
        self.ident(bindable);
        if kind != K::Let || self.kind() == K::Colon {
            self.expect(K::Colon);
            self.type_expr();
        }
        match kind {
            K::Extern => {
                if self.eat(K::Eq) {
                    self.string();
                }
                self.attachments(Owner::Extern);
            }
            K::Param => {
                if self.eat(K::Eq) {
                    self.expr(1);
                }
            }
            _ => {
                self.expect(K::Eq);
                self.expr(1);
                if kind == K::State {
                    self.attachments(Owner::State);
                }
            }
        }
        self.leaf_end();
    }

    fn action(&mut self) {
        self.bump();
        self.ident(bindable);
        self.optional_payload_type();
        if self.eat(K::Eq) {
            self.string();
        }
        self.attachments(Owner::Action);
        self.leaf_end();
    }

    fn optional_payload_type(&mut self) {
        self.delimited(K::LParen, K::RParen, |p| {
            if p.kind() != K::RParen {
                p.type_expr();
            }
        });
    }

    fn event(&mut self) {
        self.bump();
        self.ident(bindable);
        self.optional_payload_type();
        self.leaf_end();
    }

    fn forward(&mut self) {
        self.bump();
        self.expect_word("root");
        self.expect(K::Colon);
        self.expect_word("Props");
        if self.kind() == K::Lt {
            self.type_arguments(|p| {
                p.ident(type_name);
            });
        } else {
            self.expect(K::Lt);
        }
        self.leaf_end();
    }

    pub(super) fn property_head(&self) -> bool {
        self.kind() == K::Ident
            && (BINDINGS.contains(&self.next()) || self.next() == K::Minus && self.adjacent_next())
    }

    pub(super) fn body_item(&mut self, owner: Owner) {
        if self.kind() == K::At {
            self.directive(owner, true);
            return;
        }
        if self.kind() != K::Ident {
            self.error(D::UnexpectedToken, "expected body item");
            self.recover_line();
            return;
        }
        if self.property_head() {
            let mark = self.mark();
            let key = self.key();
            if key == "command-context" && self.kind() == K::LBrace && owner == Owner::Node {
                self.block(Self::context_entry);
                self.block_end();
                self.finish(mark, K::CommandContext);
            } else {
                self.binding();
                self.leaf_end();
                self.finish(mark, K::Property);
            }
            return;
        }
        if owner == Owner::Node && self.at("root") && self.next() == K::LBrace {
            self.node(K::RootBlock, |p| {
                p.bump();
                p.block(Self::property);
                p.block_end();
            });
            return;
        }
        if self.next() == K::ColonColon {
            self.retained_node();
            return;
        }
        if self.at("export") && self.next() == K::At {
            self.error(
                D::UnexpectedToken,
                "`export @part` must attach on the preceding node's logical line",
            );
            self.recover_line();
            return;
        }
        let kind = match self.word() {
            "param" if owner == Owner::Template => K::Param,
            "event" if owner == Owner::Template => K::Event,
            "forward" if owner == Owner::Template => K::Forward,
            "out" if owner == Owner::Template => K::Out,
            "state" if owner == Owner::Template => K::State,
            "computed" if owner == Owner::Template => K::Computed,
            "choreography" if owner == Owner::Template => K::Choreo,
            "let" => K::Let,
            "if" => {
                self.if_node(false);
                return;
            }
            "match" => K::MatchNode,
            "for" => K::ForNode,
            "slot" => K::Slot,
            "provide" => K::Provide,
            "consume" => K::Consume,
            "style" => K::InlineStyle,
            "on" => K::On,
            "else" => {
                self.error(D::UnexpectedToken, "else without preceding if");
                self.recover_line();
                return;
            }
            _ => {
                self.retained_node();
                return;
            }
        };
        self.node(kind, |p| match kind {
            K::Event => p.event(),
            K::Forward => p.forward(),
            K::Choreo => p.choreo(),
            K::MatchNode => {
                p.bump();
                p.condition();
                p.attachments(Owner::Arm);
                p.block(|p| {
                    p.node(K::NodeArm, |p| {
                        p.mode(true, |p| {
                            p.pattern();
                            p.expect(K::Arrow);
                        });
                        p.arm();
                        p.block_end();
                    })
                });
                p.block_end();
            }
            K::ForNode => p.for_node(),
            K::Slot => p.slot(),
            K::Provide => {
                p.bump();
                p.string();
                if p.eat(K::Colon) {
                    p.expr(1);
                } else if p.expect(K::Bind) {
                    p.writable();
                }
                p.leaf_end();
            }
            K::Consume => {
                p.bump();
                p.mode_modifier();
                p.string();
                p.expect_word("as");
                p.ident(bindable);
                p.expect(K::Colon);
                p.type_expr();
                if p.eat(K::Eq) {
                    p.expr(1);
                }
                p.leaf_end();
            }
            K::InlineStyle => p.style(false),
            K::On => p.on(),
            _ => p.value_declaration(kind),
        });
    }

    pub(super) fn property(&mut self) {
        self.node(K::Property, |p| {
            p.key();
            p.binding();
            p.leaf_end();
        });
    }

    fn retained_node(&mut self) {
        self.node(K::Node, |p| {
            p.name();
            if p.kind() == K::Amp {
                p.reference();
            }
            if p.kind() == K::LParen {
                p.node(K::Actuals, |p| {
                    p.args(K::LParen, K::RParen, true, |p| {
                        p.node(K::Actual, |p| {
                            if p.named(BINDINGS) {
                                p.ident(value);
                                p.binding();
                            } else {
                                p.expr(1);
                            }
                        });
                    });
                });
                if p.kind() == K::Amp {
                    p.node(K::ErrorNode, |p| {
                        let start = p.bump().range.start;
                        if p.kind() == K::Ident {
                            p.bump();
                        }
                        p.error_at(
                            D::UnexpectedToken,
                            TextRange::new(start, p.previous),
                            "node handle `&name` must appear before `(...)`, e.g. `Tag &name(...)`",
                        );
                    });
                }
            }
            loop {
                match p.kind() {
                    K::At => {
                        p.directive(Owner::Node, false);
                    }
                    K::Ellipsis => p.node(K::RootSpread, |p| {
                        p.bump();
                        p.expect_word("root");
                    }),
                    K::Ident if p.at("export") => p.export_part(),
                    _ => break,
                }
            }
            if p.kind() == K::LBrace {
                p.block(|p| p.body_item(Owner::Node));
                p.block_end();
            } else {
                p.leaf_end();
            }
        });
    }

    fn export_part(&mut self) {
        self.node(K::ExportPart, |p| {
            p.bump();
            p.expect(K::At);
            p.expect_word("part");
            p.delimited(K::LParen, K::RParen, |p| {
                p.key();
                if p.eat(K::Eq) {
                    p.key();
                }
                if p.eat(K::Comma) && p.kind() != K::RParen {
                    p.node(K::DirectiveField, |p| {
                        p.expect_word("styles");
                        p.expect(K::Colon);
                        p.args(K::LBracket, K::RBracket, false, |p| {
                            p.key();
                        });
                    });
                    p.eat(K::Comma);
                }
            });
        });
    }

    fn context_entry(&mut self) {
        self.node(K::ContextEntry, |p| {
            if p.at("mask") && p.next() == K::Ident {
                p.bump();
                p.key();
            } else {
                p.key();
                p.expect(K::Colon);
                p.expr(1);
            }
            p.leaf_end();
        });
    }

    fn arm(&mut self) {
        self.attachments(Owner::Arm);
        self.block(|p| p.body_item(Owner::Body));
    }

    fn if_node(&mut self, handler: bool) {
        self.node(if handler { K::IfHandler } else { K::IfNode }, |p| {
            p.bump();
            p.condition();
            if handler {
                p.handler();
            } else {
                p.arm();
            }
            if p.eat(K::Semicolon) {
                return;
            }
            p.newlines();
            if p.at("else") && !p.property_head() && p.next() != K::ColonColon {
                p.bump();
                if p.at("if") {
                    p.if_node(handler);
                } else {
                    if handler {
                        p.handler();
                    } else {
                        p.arm();
                    }
                    p.block_end();
                }
            }
        });
    }

    fn for_node(&mut self) {
        self.bump();
        let item = self.ident(bindable);
        if self.eat(K::Comma) {
            let range = self.peek(0).range;
            if self.ident(bindable) == item {
                self.error_at(D::InvalidIdentifier, range, "duplicate loop binder");
            }
        }
        if self.eat_word("in") {
            self.condition();
            self.expect_word("key");
            self.condition();
            self.attachments(Owner::For);
        } else if self.attachments(Owner::VirtualFor) != 1 {
            self.error(
                D::InvalidDirective,
                "adapter-owned for requires one @virtual",
            );
        }
        self.block(|p| p.body_item(Owner::Body));
        self.block_end();
    }

    fn slot(&mut self) {
        self.bump();
        self.key();
        let mut names = HashSet::new();
        let mut count = 0;
        if self.kind() == K::LParen {
            self.node(K::SlotArgs, |p| {
                p.args(K::LParen, K::RParen, true, |p| {
                    p.node(K::SlotHeadArg, |p| {
                        let range = p.peek(0).range;
                        let key = p.ident(bindable);
                        if !names.insert(key) {
                            p.error_at(D::UnexpectedToken, range, "duplicate slot argument");
                        }
                        count += 1;
                        match key {
                            "relay" | "anchor" => {
                                p.expect(K::Colon);
                                p.expect_word("true");
                            }
                            "handle" => {
                                p.expect(K::Colon);
                                p.ident(bindable);
                            }
                            "part" => {
                                p.expect(K::Colon);
                                if matches!(p.kind(), K::String | K::Raw) {
                                    let range = p.peek(0).range;
                                    if !surface_key(&super::directive::decode(p.string())) {
                                        p.error_at(
                                            D::InvalidIdentifier,
                                            range,
                                            "expected static part key",
                                        );
                                    }
                                } else {
                                    p.ident(key_head);
                                }
                            }
                            _ => {
                                if p.eat(K::Colon) {
                                    p.expr(1);
                                }
                            }
                        }
                    });
                });
            });
        }
        if (names.contains("handle") || names.contains("part")) && !names.contains("anchor") {
            self.error(
                D::UnexpectedToken,
                "slot handle and part require anchor: true",
            );
        }
        self.attachments(Owner::Slot);
        if names.contains("relay") && (count != 1 || self.kind() == K::LBrace) {
            self.error(D::UnexpectedToken, "relay requires leaf slot");
        }
        if self.kind() == K::LBrace {
            self.block(|p| p.body_item(Owner::Body));
            self.block_end();
        } else {
            self.leaf_end();
        }
    }

    fn on(&mut self) {
        self.bump();
        self.node(K::EventKey, |p| {
            if p.next() == K::Minus && p.adjacent_next() {
                p.key();
            } else {
                p.ident(value);
            }
        });
        if self.kind() == K::LParen {
            self.delimited(K::LParen, K::RParen, |p| {
                p.ident(bindable);
            });
        }
        self.expect(K::Arrow);
        if self.kind() == K::LBrace {
            self.handler();
            self.block_end();
        } else {
            self.operation();
            self.leaf_end();
        }
    }

    fn handler(&mut self) {
        self.node(K::Handler, |p| {
            p.block(|p| {
                if p.at("if") {
                    p.if_node(true);
                } else if p.at("let") {
                    p.node(K::Let, |p| p.value_declaration(K::Let));
                } else {
                    p.operation();
                    p.leaf_end();
                }
            })
        });
    }

    pub(super) fn operation(&mut self) {
        if self.at("emit") {
            self.node(K::EmitOp, |p| {
                p.bump();
                if p.at("write_intent") && p.next() == K::LParen {
                    p.bump();
                    p.delimited(K::LParen, K::RParen, |p| {
                        p.writable();
                        p.expect(K::Comma);
                        p.expr(1);
                    });
                } else {
                    if p.kind() == K::LParen {
                        p.condition();
                    } else {
                        p.name();
                    }
                    p.delimited(K::LParen, K::RParen, |p| {
                        if p.kind() != K::RParen {
                            p.expr(1);
                            p.eat(K::Comma);
                        }
                    });
                }
            });
        } else {
            self.node(K::SetOp, |p| {
                p.expect_word("set");
                p.writable();
                p.expect(K::Eq);
                p.expr(1);
            });
        }
    }
}
