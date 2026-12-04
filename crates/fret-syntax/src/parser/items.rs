use super::*;
const LAYERS: &[&str] = &["reset", "base", "components", "overrides", "unlayered"];
impl Parser<'_> {
    pub(super) fn module(&mut self) {
        self.newlines();
        self.node(K::FretHeader, |p| {
            if p.kind() != K::At || p.next() != K::Ident || p.text(p.peek(1)) != "fret" {
                p.missing(D::MissingHeader, "expected @fret(1)");
                return;
            }
            p.bump();
            if !p.adjacent() {
                p.error(D::MissingHeader, "expected contiguous @fret");
            }
            p.expect_word("fret");
            p.delimited(K::LParen, K::RParen, |p| {
                if p.numeric(Num::Uint) != "1" {
                    p.error(D::MissingHeader, "unsupported grammar revision");
                }
            });
            p.leaf_end();
        });
        self.newlines();
        while self.kind() != K::Eof {
            let before = self.tokens.len();
            self.top();
            self.progress(before);
            self.newlines();
        }
    }
    pub(super) fn top(&mut self) {
        let m = self.mark();
        let exported = self.eat_word("export");
        let kind = match self.word() {
            "template" => K::Template,
            "theme" => K::Theme,
            "style" => K::SharedStyle,
            "recipe" => K::Recipe,
            "keyframes" => K::Keyframes,
            _ => K::ErrorNode,
        };
        if kind != K::ErrorNode {
            self.exportable(kind);
            if exported {
                // Keep export inside the declaration.
                let Some(GreenElement::Node(n)) = self.children.pop() else {
                    return;
                };
                self.children.extend_from_slice(n.children());
                self.finish(m, kind);
            }
            return;
        }
        if exported {
            self.missing(D::UnexpectedToken, "expected exportable declaration");
            self.recover_line();
            self.finish(m, K::ErrorNode);
            return;
        }
        match self.word() {
            "import" => self.import(),
            "extern" | "state" | "computed" => self.value_declaration(),
            "action" => self.action(),
            "layer" => self.layer(),
            "keymap" => self.keymap(),
            _ if self.kind() == K::At => {
                self.directive("module", true);
            }
            _ => {
                self.error(D::UnexpectedToken, "expected module item");
                self.recover_line();
            }
        }
    }
    fn exportable(&mut self, kind: K) {
        match kind {
            K::Template => self.node(kind, |p| {
                p.bump();
                p.name();
                p.attachments("template");
                p.block(|p| p.body_item("template"));
                p.block_end();
            }),
            K::Theme => self.node(kind, |p| {
                p.bump();
                p.ident(value);
                p.attachments("theme");
                p.block(Self::theme_item);
                p.block_end();
            }),
            K::SharedStyle => self.style(true),
            K::Recipe => self.recipe(),
            K::Keyframes => self.keyframes(),
            _ => {}
        }
    }
    fn import(&mut self) {
        self.node(K::Import, |p| {
            p.bump();
            p.string();
            if p.eat_word("as") {
                p.ident(value);
            }
            p.leaf_end();
        });
    }
    fn theme_item(&mut self) {
        match self.word() {
            "import" => self.import(),
            "layer" => self.layer(),
            _ if self.kind() == K::At => {
                self.directive("theme", true);
            }
            _ => self.style_or_recipe(),
        }
    }
    fn style_or_recipe(&mut self) {
        let m = self.mark();
        let export = self.eat_word("export");
        let kind = if self.at("style") {
            self.style(true);
            K::SharedStyle
        } else if self.at("recipe") {
            self.recipe();
            K::Recipe
        } else {
            self.error(D::UnexpectedToken, "expected style or recipe");
            self.recover_line();
            K::ErrorNode
        };
        if export
            && kind != K::ErrorNode
            && let Some(GreenElement::Node(n)) = self.children.pop()
        {
            self.children.extend_from_slice(n.children());
            self.finish(m, kind);
        }
    }
    fn layer(&mut self) {
        self.node(K::LayerBlock, |p| {
            p.bump();
            p.choice(LAYERS);
            p.block(Self::style_or_recipe);
            p.block_end();
        });
    }
    fn style(&mut self, shared: bool) {
        self.node(
            if shared {
                K::SharedStyle
            } else {
                K::InlineStyle
            },
            |p| {
                p.bump();
                if p.eat_word("layer") {
                    p.choice(LAYERS);
                }
                if shared || p.kind() == K::LParen {
                    p.args(K::LParen, K::RParen, false, |p| p.selector(false));
                }
                p.attachments("style");
                p.block(Self::style_item);
                p.block_end();
            },
        );
    }
    pub(super) fn style_item(&mut self) {
        if self.kind() == K::At {
            self.directive("style", true);
        } else {
            self.property();
        }
    }
    fn recipe(&mut self) {
        self.node(K::Recipe, |p| {
            p.bump();
            p.ident(type_name);
            if p.eat_word("layer") {
                p.choice(LAYERS);
            }
            p.args(K::LParen, K::RParen, false, |p| {
                p.node(K::RecipeAxis, |p| {
                    p.key();
                    p.expect(K::Colon);
                    p.args(K::LBracket, K::RBracket, false, |p| {
                        p.string();
                    });
                })
            });
            p.attachments("recipe");
            p.block(|p| {
                p.node(K::RecipeCase, |p| {
                    p.delimited(K::LParen, K::RParen, |p| {
                        if matches!(p.kind(), K::String | K::Raw) {
                            p.string();
                        } else {
                            p.list(K::RParen, true, |p| {
                                p.node(K::AxisTest, |p| {
                                    p.key();
                                    p.expect(K::Colon);
                                    p.string();
                                })
                            });
                        }
                    });
                    p.attachments("case");
                    p.block(|p| {
                        if p.at("style") {
                            p.style(true);
                        } else {
                            p.error(D::UnexpectedToken, "expected style");
                            p.recover_line();
                        }
                    });
                    p.block_end();
                })
            });
            p.block_end();
        });
    }
    fn keyframes(&mut self) {
        self.node(K::Keyframes, |p| {
            p.bump();
            p.ident(value);
            p.attachments("keyframes");
            p.block(|p| {
                p.node(K::Frame, |p| {
                    if !p.eat_word("from") && !p.eat_word("to") {
                        p.numeric(Num::Unit);
                    }
                    p.block(|p| {
                        if p.at("emit") && !p.property_head() {
                            p.operation();
                            p.leaf_end();
                        } else {
                            p.style_item();
                        }
                    });
                    p.block_end();
                })
            });
            p.block_end();
        });
    }
    fn keymap(&mut self) {
        self.node(K::Keymap, |p| {
            p.bump();
            if p.kind() == K::Ident && type_name(p.word()) {
                p.ident(type_name);
            }
            p.attachments("keymap");
            p.block(|p| {
                p.directive("keymap", true);
            });
            p.block_end();
        });
    }
    pub(super) fn type_expr(&mut self) {
        self.node(K::TypeExpr, |p| {
            p.name();
            if p.kind() == K::Lt {
                p.type_arguments(|p| {
                    if matches!(p.kind(), K::String | K::Raw) {
                        p.string();
                    } else {
                        p.type_expr();
                    }
                });
            }
            p.eat(K::Question);
        });
    }
    fn value_declaration(&mut self) {
        let head = self.word();
        let kind = match head {
            "param" => K::Param,
            "extern" => K::Extern,
            "state" => K::State,
            _ => K::Computed,
        };
        self.node(kind, |p| {
            p.bump();
            if head == "param" && p.eat(K::Ellipsis) {
                p.ident(value);
                p.expect(K::Colon);
                p.expect_word("Props");
            } else {
                p.ident(value);
                p.expect(K::Colon);
                p.type_expr();
                if matches!(head, "state" | "computed") {
                    p.expect(K::Eq);
                    p.expr(1);
                } else if head == "param" && p.eat(K::Eq) {
                    p.expr(1);
                }
                if head != "computed" {
                    p.attachments(head);
                }
            }
            p.leaf_end();
        });
    }
    fn action(&mut self) {
        self.node(K::Action, |p| {
            p.bump();
            p.ident(value);
            p.delimited(K::LParen, K::RParen, |p| {
                if p.kind() != K::RParen {
                    p.type_expr();
                }
            });
            p.attachments("action");
            p.leaf_end();
        });
    }
    fn property_head(&self) -> bool {
        matches!(self.next(), K::Colon | K::Bind)
            || (self.next() == K::Minus && self.adjacent_next())
    }
    pub(super) fn body_item(&mut self, owner: &str) {
        if self.kind() == K::At {
            self.directive(owner, true);
            return;
        }
        if self.kind() == K::Ellipsis {
            self.node(K::PackSpread, |p| {
                p.bump();
                p.ident(value);
                p.leaf_end();
            });
            return;
        }
        if self.kind() != K::Ident {
            self.error(D::UnexpectedToken, "expected body item");
            self.recover_line();
            return;
        }
        if self.property_head() {
            let m = self.mark();
            let key = self.key();
            if key == "command-context" && self.kind() == K::LBrace {
                if owner != "node" {
                    self.error(D::UnexpectedToken, "command-context requires node body");
                }
                self.block(Self::context_entry);
                self.block_end();
                self.finish(m, K::CommandContext);
            } else {
                self.binding();
                self.leaf_end();
                self.finish(m, K::Property);
            }
            return;
        }
        if owner == "template" && matches!(self.word(), "param" | "state" | "computed") {
            self.value_declaration();
            return;
        }
        match self.word() {
            "if" => self.if_node(false),
            "match" => self.node(K::MatchNode, |p| {
                p.bump();
                p.condition();
                p.block(|p| {
                    p.node(K::NodeArm, |p| {
                        p.pattern();
                        p.expect(K::Arrow);
                        p.arm();
                        p.block_end();
                    })
                });
                p.block_end();
            }),
            "for" => self.for_node(),
            "slot" => self.slot(),
            "provide" => self.node(K::Provide, |p| {
                p.bump();
                p.string();
                if p.eat(K::Colon) {
                    p.expr(1);
                } else if p.expect(K::Bind) {
                    p.writable();
                }
                p.leaf_end();
            }),
            "consume" => self.node(K::Consume, |p| {
                p.bump();
                p.string();
                p.expect_word("as");
                p.ident(value);
                p.expect(K::Colon);
                p.type_expr();
                if p.eat(K::Eq) {
                    p.expr(1);
                }
                p.attachments("consume");
                p.leaf_end();
            }),
            "style" => self.style(false),
            "on" => self.on(),
            "else" => {
                self.error(D::UnexpectedToken, "else without preceding if");
                self.recover_line();
            }
            _ => self.retained_node(),
        }
    }
    fn property(&mut self) {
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
                            if p.named(&[K::Colon, K::Bind]) {
                                p.ident(value);
                                p.binding();
                            } else {
                                p.expr(1);
                            }
                        })
                    })
                });
            }
            while matches!(p.kind(), K::At | K::Ellipsis) {
                if p.kind() == K::At {
                    p.directive("node", false);
                } else {
                    p.node(K::Pack, |p| {
                        p.bump();
                        if p.kind() == K::LBrace {
                            p.block(Self::pack_item);
                        } else {
                            p.ident(value);
                        }
                    });
                }
            }
            if p.kind() == K::LBrace {
                p.block(|p| p.body_item("node"));
                p.block_end();
            } else {
                p.leaf_end();
            }
        });
    }
    fn pack_item(&mut self) {
        if self.kind() == K::At {
            self.directive("pack", false);
            self.leaf_end();
        } else if self.at("on") && !self.property_head() {
            self.on();
        } else {
            self.property();
        }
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
        self.attachments("arm");
        self.block(|p| p.body_item("body"));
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
            if p.at("else") && !p.property_head() {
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
        self.node(K::ForNode, |p| {
            p.bump();
            p.ident(value);
            if p.eat_word("in") {
                p.condition();
                p.expect_word("key");
                p.condition();
                p.attachments("for");
            } else {
                let count = p.attachments("virtual_for");
                if count != 1 {
                    p.error(
                        D::InvalidDirective,
                        "adapter-owned for requires one @virtual",
                    );
                }
            }
            p.block(|p| p.body_item("body"));
            p.block_end();
        });
    }
    fn slot(&mut self) {
        self.node(K::Slot, |p| {
            p.bump();
            p.key();
            let mut names = HashSet::new();
            let mut count = 0;
            let mut merge = false;
            let mut anchor = false;
            let mut relay = false;
            let mut handle = false;
            if p.kind() == K::LParen {
                p.node(K::SlotArgs, |p| {
                    p.args(K::LParen, K::RParen, true, |p| {
                        p.node(K::SlotHeadArg, |p| {
                            let key = p.ident(value);
                            if !names.insert(key) {
                                p.error(D::UnexpectedToken, "duplicate slot argument");
                            }
                            count += 1;
                            match key {
                                "merge" | "anchor" | "relay" => {
                                    p.expect(K::Colon);
                                    let yes = p.boolean();
                                    match key {
                                        "merge" => merge = yes,
                                        "anchor" => anchor = yes,
                                        _ => relay = yes,
                                    }
                                }
                                "part" => {
                                    p.expect(K::Colon);
                                    p.key();
                                }
                                "handle" => {
                                    handle = true;
                                    p.expect(K::Colon);
                                    p.reference();
                                }
                                _ => {
                                    if p.eat(K::Colon) {
                                        p.expr(1);
                                    }
                                }
                            }
                        })
                    })
                });
            }
            if merge && anchor || handle && !anchor {
                p.error(D::UnexpectedToken, "invalid slot anchor or merge");
            }
            p.attachments("slot");
            if relay && (count != 1 || p.kind() == K::LBrace) {
                p.error(D::UnexpectedToken, "relay requires leaf slot");
            }
            if p.kind() == K::LBrace {
                p.block(|p| p.body_item("body"));
                p.block_end();
            } else {
                p.leaf_end();
            }
        });
    }
    fn on(&mut self) {
        self.node(K::On, |p| {
            p.bump();
            p.key();
            if p.kind() == K::LParen {
                p.delimited(K::LParen, K::RParen, |p| {
                    p.ident(value);
                });
            }
            p.expect(K::Arrow);
            if p.kind() == K::LBrace {
                p.handler();
                p.block_end();
            } else {
                p.operation();
                p.leaf_end();
            }
        });
    }
    fn handler(&mut self) {
        self.node(K::Handler, |p| {
            p.block(|p| {
                if p.at("if") {
                    p.if_node(true);
                } else {
                    p.operation();
                    p.leaf_end();
                }
            })
        });
    }
    fn operation(&mut self) {
        if self.at("emit") {
            self.node(K::EmitOp, |p| {
                p.bump();
                if p.kind() == K::LParen {
                    p.condition();
                } else {
                    p.name();
                }
                p.args(K::LParen, K::RParen, true, |p| p.expr(1));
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
    pub(super) fn boolean(&mut self) -> bool {
        self.choice(&["true", "false"]) == "true"
    }
}
