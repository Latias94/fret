use super::{
    expr::{ArgumentStyle, Binders},
    *,
};

impl<'a> Parser<'a> {
    pub(super) fn component(&mut self) {
        self.bump();
        self.type_head();
        self.node(K::CompParams, |p| {
            p.args(K::LParen, K::RParen, true, Self::comp_param)
        });
        self.lines_before_word(&["wraps"]);
        if self.at("wraps") {
            self.node(K::WrapsClause, |p| {
                p.bump();
                p.path_ref();
            });
        }
        self.decl_suffixes();
        self.lines_before(K::LBrace);
        self.node(K::ComponentBody, |p| p.block(Self::comp_item));
        self.block_end();
    }

    fn comp_param(&mut self) {
        self.node(K::Param, |p| {
            if p.eat(K::Ellipsis) {
                p.symbol(|text| text == "root");
                p.expect_cont(K::Colon);
                p.capability_list("Props");
            } else {
                let mark = p.mark();
                let inout = p.eat_word("inout");
                let required = if inout && p.kind() == K::Colon {
                    p.finish(mark, K::Name);
                    false
                } else {
                    let required = inout && p.eat(K::Bang);
                    p.decl_value_name(true);
                    required
                };
                p.expect_cont(K::Colon);
                p.type_expr();
                if required && p.kind() == K::Eq {
                    p.error(D::DefaultOnRequiredInout, "inout! cannot declare a default");
                }
                p.default_value();
                p.decl_suffixes();
            }
        });
    }

    fn capability_list(&mut self, constructor: &str) {
        self.expect_word(constructor);
        self.node(K::TypeArgs, |p| {
            p.angle_list(|p| {
                p.symbol(type_name);
            });
        });
    }

    fn comp_item(&mut self) {
        // CompItem: a contextual declaration head followed by a BindableV
        // takes its declaration form. A node can use the same head as a tag.
        let declaration = match self.word() {
            "state" => Some(K::State),
            "computed" => Some(K::Computed),
            "out" => Some(K::Out),
            "event" => Some(K::Event),
            "choreography" => Some(K::Choreo),
            _ => None,
        };
        if let Some(kind) = declaration {
            let name = self.peek(1);
            if name.kind == K::Ident && bindable(self.text(name)) {
                self.node(kind, |p| match kind {
                    K::Event => p.event(),
                    K::Choreo => p.choreo(),
                    _ => p.value_decl(kind, false),
                });
                return;
            }
        }
        self.body_item();
    }

    pub(super) fn body_item(&mut self) {
        match self.word() {
            "let" => self.node(K::Let, Self::let_declaration),
            "if" => self.node(K::IfNode, |p| p.if_branch(false)),
            "match" => self.node(K::MatchNode, Self::match_node),
            "for" => self.node(K::ForNode, Self::for_node),
            "slot" => self.node(K::Slot, Self::slot),
            "provide" => self.node(K::Provide, Self::provide),
            "consume" => self.node(K::Consume, Self::consume),
            word if self.kind() == K::Ident && id(word) => self.node(K::Node, Self::retained_node),
            _ => self.node(K::ErrorNode, |p| {
                p.error(D::UnexpectedToken, "expected a body item");
                p.recover_line();
            }),
        }
    }

    fn retained_node(&mut self) {
        let start = self.peek(0).range.start;
        self.path_ref();
        let tag = &self.source[start as usize..self.previous.max(start) as usize];
        if self.kind() == K::Amp {
            self.reference();
        }
        if self.kind() == K::LParen {
            self.prop_list(matches!(
                tag,
                "text" | "rich_text" | "icon" | "image" | "spacer"
            ));
            if self.kind() == K::Amp {
                let start = self.peek(0).range.start;
                self.node(K::ErrorNode, |p| p.reference());
                self.error_at(
                    D::UnexpectedToken,
                    TextRange::new(start, self.previous.max(start)),
                    "node handle must precede the property list",
                );
            }
        }
        loop {
            if self.kind() == K::Newline
                && self.head_after_newlines().is_some_and(|token| {
                    matches!(token.kind, K::At | K::LBrace)
                        || token.kind == K::Ident && self.text(token) == "as"
                })
            {
                self.newlines();
            }
            if self.kind() == K::At {
                self.suffix(Owner::Node);
            } else if self.at("as") {
                self.node(K::PartSpec, Self::part_spec);
            } else {
                break;
            }
        }
        if self.kind() == K::LBrace {
            self.node(K::NodeBody, |p| {
                let mut seen_child = false;
                p.block(|p| p.node_item(&mut seen_child));
            });
            self.block_end();
        } else {
            self.leaf_end();
        }
    }

    fn prop_list(&mut self, positional_allowed: bool) {
        self.node(K::Actuals, |p| {
            let mut first = true;
            p.args(K::LParen, K::RParen, true, |p| {
                if p.kind() == K::Ellipsis {
                    p.node(K::RootSpread, |p| {
                        p.bump();
                        p.expect_word("root");
                    });
                } else {
                    p.node(K::Actual, |p| {
                        // PropList: a V followed by a binding operator is a
                        // property. Other heads take the positional form.
                        if p.named(BINDINGS) {
                            p.key();
                            p.binding();
                        } else {
                            if !first || !positional_allowed {
                                p.error(D::InvalidPositionalProperty, "positional property requires the first argument of a leaf primitive");
                            }
                            p.expr();
                        }
                    });
                }
                first = false;
            });
        });
    }

    fn part_spec(&mut self) {
        self.bump();
        let exported = self.eat_word("export");
        self.expect_word("part");
        let name = self.key();
        if exported {
            self.no_leading_underscore(name);
        }
        if self.eat_cont(K::Eq) {
            self.key();
        }
        self.part_capabilities();
        self.decl_suffixes();
    }

    fn part_capabilities(&mut self) {
        if self.eat_cont(K::Colon) {
            self.capability_list("Skin");
        }
    }

    fn node_item(&mut self, seen_child: &mut bool) {
        let owner = Owner::NodeHead;
        if self.kind() == K::At
            || matches!(
                self.word(),
                "on" | "when" | "override" | "export" | "fill" | "command_context"
            )
        {
            if *seen_child {
                self.error(
                    D::UnexpectedToken,
                    "node head items must precede structural children",
                );
            }
            match self.word() {
                "on" => self.node(K::On, Self::on),
                "when" => self.when_block(Owner::NodeWhen),
                "override" => self.node(K::OverridePart, |p| {
                    p.bump();
                    p.expect_word("part");
                    p.key();
                    p.skin_leaf_body();
                    p.block_end();
                }),
                "export" => self.node(K::ExportPart, |p| {
                    p.bump();
                    p.expect_word("part");
                    let name = p.key();
                    p.no_leading_underscore(name);
                    p.expect_cont(K::Eq);
                    p.key();
                    p.part_capabilities();
                    p.decl_suffixes();
                    p.leaf_end();
                }),
                "fill" => self.node(K::FillSlot, Self::fill_slot),
                "command_context" => self.node(K::CommandContext, |p| {
                    p.bump();
                    p.block(Self::context_item);
                    p.block_end();
                }),
                _ => self.standalone_directive(owner),
            }
        } else {
            *seen_child |= !matches!(self.word(), "let" | "provide" | "consume");
            self.body_item();
        }
    }

    fn context_item(&mut self) {
        // ContextItem: `mask :` is a value field, `mask V` is a mask.
        if self.named(&[K::Colon]) {
            self.node(K::ContextEntry, |p| {
                p.key();
                p.expect_cont(K::Colon);
                p.expr();
                p.leaf_end();
            });
        } else {
            self.node(K::ContextMask, |p| {
                p.expect_word("mask");
                p.key();
                p.leaf_end();
            });
        }
    }

    fn fill_slot(&mut self) {
        self.bump();
        self.optional_slot_name();
        if self.kind() == K::LParen {
            let mut style = ArgumentStyle::default();
            let mut binders = Binders::new();
            self.args(K::LParen, K::RParen, false, |p| {
                p.node(K::FillArg, |p| p.fill_arg(&mut style, &mut binders));
            });
        }
        self.finish_body();
    }

    fn fill_arg(&mut self, style: &mut ArgumentStyle, binders: &mut Binders<'a>) {
        let mark = self.mark();
        let Some(head) = self.ident(local_bind) else {
            return;
        };
        let name = self.text(head);
        let named = name != "_" && self.kind() == K::Colon;
        self.check_fill_style(style, named, head.range);
        if named {
            self.finish(mark, K::SurfaceKey);
            self.expect_cont(K::Colon);
            if !(name == "relay" && self.eat_word("true")) {
                self.binder(binders);
            }
        } else {
            self.finish(mark, K::LocalBind);
        }
    }

    fn check_fill_style(&mut self, style: &mut ArgumentStyle, named: bool, range: TextRange) {
        if matches!(style, ArgumentStyle::Named) && !named
            || matches!(style, ArgumentStyle::Positional) && named
        {
            self.error_at(
                D::UnexpectedToken,
                range,
                "cannot mix named and positional fill arguments",
            );
        }
        *style = if named {
            ArgumentStyle::Named
        } else {
            ArgumentStyle::Positional
        };
    }

    fn optional_slot_name(&mut self) {
        if self.kind() == K::Ident && value(self.word()) {
            self.key();
        }
    }

    fn finish_body(&mut self) {
        self.lines_before(K::LBrace);
        if self.kind() == K::LBrace {
            self.body();
            self.block_end();
        } else {
            self.leaf_end();
        }
    }

    fn body(&mut self) {
        self.lines_before(K::LBrace);
        self.node(K::Body, |p| p.block(Self::body_item));
    }

    fn slot(&mut self) {
        self.bump();
        self.optional_slot_name();
        if self.kind() == K::LParen {
            self.node(K::SlotArgs, |p| {
                p.args(K::LParen, K::RParen, false, |p| {
                    p.node(K::SlotHeadArg, Self::slot_head_arg)
                });
            });
        }
        self.decl_suffixes();
        self.finish_body();
    }

    fn slot_head_arg(&mut self) {
        match self.word() {
            "anchor" => {
                self.key();
                self.expect_cont(K::Colon);
                self.expect_word("true");
            }
            "handle" => {
                self.key();
                self.expect_cont(K::Colon);
                self.reference();
            }
            "part" => {
                self.key();
                self.expect_cont(K::Colon);
                self.key();
            }
            _ => {
                self.decl_value_name(true);
                self.expect_cont(K::Colon);
                self.expr();
            }
        }
    }

    fn if_cond(&mut self) {
        self.node(K::IfCond, |p| {
            if p.at("let") {
                p.node(K::IfLet, |p| {
                    p.bump();
                    if p.at("_") {
                        p.error(
                            D::WildcardLetPattern,
                            "if let requires a binding or refutable pattern",
                        );
                    }
                    p.arm_pattern();
                    p.expect_cont(K::Eq);
                    p.expr_no_record();
                });
            } else {
                p.expr_no_record();
            }
        });
    }

    fn if_branch(&mut self, handler: bool) {
        self.bump();
        self.if_cond();
        if handler {
            self.handler();
        } else {
            self.conditional_suffixes(Owner::Conditional);
            self.body();
        }
        self.lines_before_word(&["else"]);
        if self.at("else") {
            let else_kind = if handler { K::ElseHandler } else { K::ElseNode };
            let if_kind = if handler { K::IfHandler } else { K::IfNode };
            self.node(else_kind, |p| {
                p.bump();
                if p.at("if") {
                    p.node(if_kind, |p| p.if_branch(handler));
                } else {
                    if handler {
                        p.handler();
                    } else {
                        p.body();
                    }
                    p.block_end();
                }
            });
        }
        self.block_end();
    }

    fn match_node(&mut self) {
        self.bump();
        self.expr_no_record();
        self.conditional_suffixes(Owner::Conditional);
        self.block(|p| {
            p.node(K::NodeArm, |p| {
                p.arm_pattern();
                p.expect_cont(K::Arrow);
                p.conditional_suffixes(Owner::Arm);
                p.body();
                p.block_end();
            });
        });
        self.block_end();
    }

    fn for_node(&mut self) {
        self.bump();
        let mut binders = Binders::new();
        self.let_pattern(&mut binders);
        if self.eat(K::Comma) {
            self.let_pattern(&mut binders);
        }
        self.expect_word("in");
        let virtual_source = self.kind() == K::At;
        self.node(K::ForSource, |p| {
            if virtual_source {
                p.virtual_source();
            } else {
                p.expr_no_record();
                p.expect_word("key");
                p.expr_no_record();
            }
        });
        let suffix_owner = if !virtual_source && self.loop_depth > 0 {
            Owner::For
        } else {
            Owner::Conditional
        };
        self.conditional_suffixes(suffix_owner);
        self.loop_depth += 1;
        self.body();
        self.loop_depth -= 1;
        self.block_end();
    }

    fn conditional_suffixes(&mut self, owner: Owner) {
        loop {
            self.lines_before(K::At);
            if self.kind() != K::At {
                break;
            }
            self.suffix(owner);
        }
    }

    fn provide(&mut self) {
        self.bump();
        self.name();
        match self.kind() {
            K::Colon | K::BindForward => {
                self.bump();
                self.newlines();
                self.expr();
            }
            K::Bind => {
                self.eat_cont(K::Bind);
                self.writable();
            }
            _ => self.missing(D::UnexpectedToken, "expected a context binding"),
        }
        self.leaf_end();
    }

    fn consume(&mut self) {
        self.bump();
        let mark = self.mark();
        if self.eat_word("inout") && (self.kind() == K::ColonColon || self.at("as")) {
            self.name_tail();
            self.finish(mark, K::Name);
        } else {
            self.name();
        }
        self.expect_word("as");
        self.symbol(bindable);
        if self.eat_cont(K::Colon) {
            self.type_expr();
        }
        self.default_value();
        self.leaf_end();
    }

    fn on(&mut self) {
        self.bump();
        self.node(K::EventKey, |p| {
            p.ident(value);
        });
        if self.kind() == K::LParen {
            let mut style = ArgumentStyle::default();
            let mut binders = Binders::new();
            self.args(K::LParen, K::RParen, false, |p| {
                p.node(K::BindField, |p| {
                    // BindField: a field selector has the form `V : LocalBind`.
                    let named = p.named(&[K::Colon]);
                    if p.argument_style(&mut style, named) {
                        return;
                    }
                    if named {
                        p.key();
                        p.expect_cont(K::Colon);
                    }
                    p.binder(&mut binders);
                });
            });
        }
        self.expect_cont(K::Arrow);
        self.handler_arm_body();
    }

    fn handler_arm_body(&mut self) {
        if self.kind() == K::LBrace {
            self.handler();
            self.block_end();
        } else {
            self.operation();
            self.leaf_end();
        }
    }

    fn handler(&mut self) {
        self.lines_before(K::LBrace);
        self.node(K::Handler, |p| {
            p.block(|p| match p.word() {
                "let" => p.node(K::Let, Self::let_declaration),
                "if" => p.node(K::IfHandler, |p| p.if_branch(true)),
                "match" => p.node(K::MatchHandler, Self::match_handler),
                _ => {
                    p.operation();
                    p.leaf_end();
                }
            })
        });
    }

    fn match_handler(&mut self) {
        self.bump();
        self.expr_no_record();
        self.block(|p| {
            p.node(K::HandlerArm, |p| {
                p.arm_pattern();
                p.expect_cont(K::Arrow);
                p.handler_arm_body();
            });
        });
        self.block_end();
    }

    fn operation(&mut self) {
        if self.at("emit") {
            self.emit();
        } else if self.at("set") {
            self.node(K::SetOp, |p| {
                p.bump();
                p.writable();
                p.expect_cont(K::Eq);
                p.expr();
            });
        } else {
            self.missing(D::UnexpectedToken, "expected set or emit operation");
        }
    }

    fn emit(&mut self) {
        self.node(K::EmitOp, |p| {
            p.expect_word("emit");
            p.emit_tail();
        });
    }

    pub(super) fn emit_tail(&mut self) {
        if self.eat_word("write_intent") {
            self.delimited(K::LParen, K::RParen, |p| {
                p.node(K::ChannelTarget, |p| {
                    p.writable();
                    while p.eat_cont(K::Coalesce) {
                        p.writable();
                    }
                });
                p.expect(K::Comma);
                p.expr();
            });
        } else {
            self.name();
            self.arguments();
        }
    }
}
