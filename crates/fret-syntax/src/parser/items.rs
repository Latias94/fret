use super::{expr::Binders, *};

#[derive(Clone, Copy, PartialEq, Eq)]
enum Visibility {
    Private,
    Package,
    Public,
}

impl Parser<'_> {
    pub(super) fn module(&mut self, header_end: u32) {
        self.newlines();
        self.node(K::FretHeader, |p| {
            while p
                .tokens
                .front()
                .is_some_and(|token| token.range.end <= header_end)
            {
                if let Some(token) = p.tokens.pop_front() {
                    p.previous = token.range.end;
                    p.push(token);
                }
            }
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
        if self.kind() == K::At {
            // Top: `@ mod` starts a declaration, all other names are directives.
            let name = self.peek(1);
            if name.kind == K::Ident && self.text(name) == "mod" {
                self.node(K::ModOverride, Self::mod_override);
            } else if name.kind == K::Ident && self.text(name) == "fret" {
                // The revision envelope has already diagnosed the header.
                self.node(K::ErrorNode, Self::recover_line);
            } else {
                self.standalone_directive(Owner::Module);
            }
            return;
        }
        let mark = self.mark();
        let visibility = self.visibility();
        let public = visibility == Visibility::Public;
        let kind = match self.word() {
            "enum" => K::Enum,
            "struct" => K::Struct,
            "type" => K::TypeAlias,
            "tokens" => K::Tokens,
            "theme" => K::Theme,
            "component" => K::Component,
            "skin" => K::Skin,
            "keyframes" => K::Keyframes,
            "import" => K::Import,
            "const" => K::ConstDecl,
            "context" => K::ContextDecl,
            "fn" => K::FnDecl,
            "extern" => K::Extern,
            "action" => K::Action,
            "state" if visibility == Visibility::Private => K::State,
            "computed" if visibility == Visibility::Private => K::Computed,
            "let" if visibility == Visibility::Private => K::PureAlias,
            "keymap" if visibility == Visibility::Private => K::Keymap,
            "{" if visibility != Visibility::Private => K::Reexport,
            _ => {
                self.error(D::UnexpectedToken, "expected a top-level declaration");
                self.recover_line();
                self.finish(mark, K::ErrorNode);
                return;
            }
        };
        if public && matches!(kind, K::Extern | K::Action) {
            self.error(
                D::PublicExportHostBinding,
                "host bindings require export(package)",
            );
        }
        self.node_from(mark, kind, |p| match kind {
            K::Enum => p.enum_decl(),
            K::Struct => p.struct_decl(),
            K::TypeAlias => p.type_alias(),
            K::Tokens => p.tokens_decl(public),
            K::Theme => p.theme(public),
            K::Component => p.component(),
            K::Skin => p.skin(),
            K::Keyframes => p.keyframes(public),
            K::Import => p.import(public),
            K::Reexport => p.import_selection(public),
            K::ConstDecl | K::ContextDecl | K::Extern | K::State | K::Computed => {
                p.value_decl(kind, public)
            }
            K::Action => p.action(),
            K::FnDecl => p.fn_decl(public),
            K::PureAlias => p.let_declaration(),
            K::Keymap => p.keymap(),
            _ => {}
        });
    }

    fn visibility(&mut self) -> Visibility {
        if !self.at("export") {
            return Visibility::Private;
        }
        let mut visibility = Visibility::Public;
        self.node(K::PackageVisibility, |p| {
            p.bump();
            if p.kind() == K::LParen {
                visibility = Visibility::Package;
                p.delimited(K::LParen, K::RParen, |p| {
                    p.expect_word("package");
                });
            }
        });
        visibility
    }

    fn import(&mut self, public: bool) {
        self.bump();
        if self.kind() == K::LBrace {
            self.import_selection(public);
        } else {
            self.string();
            if self.eat_word("as") {
                self.decl_value_name(public);
            }
            self.leaf_end();
        }
    }

    fn import_selection(&mut self, public: bool) {
        self.node(K::ImportList, |p| {
            p.args(K::LBrace, K::RBrace, true, |p| {
                p.node(K::ImportItem, |p| {
                    let spelling = if type_name(p.word()) {
                        type_name
                    } else {
                        bindable
                    };
                    let mut exported = p.symbol(spelling);
                    if p.eat_word("as") {
                        exported = p.symbol(spelling);
                    }
                    if public {
                        p.no_leading_underscore(exported);
                    }
                });
            });
        });
        self.expect_word("from");
        self.string();
        self.leaf_end();
    }

    pub(super) fn type_head(&mut self) {
        self.symbol(type_name);
        self.type_params();
    }

    fn type_params(&mut self) {
        if self.kind() == K::Lt {
            self.node(K::TypeParams, |p| {
                p.angle_list(|p| {
                    p.ident(type_name);
                })
            });
        }
    }

    pub(super) fn type_args(&mut self) {
        self.node(K::TypeArgs, |p| p.angle_list(Self::type_expr));
    }

    pub(super) fn type_expr(&mut self) {
        self.typed_expr(true);
    }

    fn typed_expr(&mut self, composite: bool) {
        self.node(K::TypeExpr, |p| {
            if composite && p.kind() == K::LParen {
                p.tuple_type();
            } else {
                p.name();
                if composite && p.kind() == K::Lt {
                    p.type_args();
                }
            }
            p.eat(K::Question);
        });
    }

    fn tuple_type(&mut self) {
        let mark = self.mark();
        let mut tuple = false;
        self.delimited(K::LParen, K::RParen, |p| {
            p.type_expr();
            tuple = p.eat(K::Comma);
            if tuple {
                p.list(K::RParen, false, Self::type_expr);
            }
        });
        // §1.3 also spells nullable types as `(T?)?` and `(Secret<U?>)?`.
        let kind = if tuple {
            K::TupleType
        } else {
            if self.kind() != K::Question {
                self.missing(D::UnexpectedToken, "tuple type requires at least two items");
            }
            K::ParenType
        };
        self.finish(mark, kind);
    }

    fn enum_decl(&mut self) {
        self.bump();
        self.type_head();
        self.decl_suffixes();
        self.lines_before(K::LBrace);
        self.args(K::LBrace, K::RBrace, true, |p| {
            p.node(K::EnumCase, |p| {
                p.symbol(type_name);
                if p.kind() == K::LParen {
                    p.delimited(K::LParen, K::RParen, Self::payload_decl);
                }
                p.decl_suffixes();
            });
        });
        self.block_end();
    }

    fn struct_decl(&mut self) {
        self.bump();
        self.type_head();
        self.decl_suffixes();
        self.block(|p| {
            p.node(K::Field, |p| {
                p.contract_key();
                p.expect_cont(K::Colon);
                p.type_expr();
                p.default_value();
                p.decl_suffixes();
                if !p.eat(K::Comma) {
                    p.leaf_end();
                }
            });
        });
        self.block_end();
    }

    fn type_alias(&mut self) {
        self.bump();
        self.type_head();
        self.expect_cont(K::Eq);
        self.type_expr();
        self.decl_suffixes();
        self.leaf_end();
    }

    fn fn_decl(&mut self, public: bool) {
        self.bump();
        self.decl_value_name(public);
        self.type_params();
        let mut binders = Binders::new();
        self.node(K::FnParams, |p| {
            p.args(K::LParen, K::RParen, true, |p| {
                p.node(K::FnParam, |p| {
                    let binder = p.binder(&mut binders);
                    p.no_leading_underscore(binder.filter(|&tok| p.text(tok) != "_"));
                    p.expect_cont(K::Colon);
                    p.type_expr();
                });
            });
        });
        self.expect(K::ThinArrow);
        self.type_expr();
        self.decl_suffixes();
        self.value_body();
    }

    fn tokens_decl(&mut self, public: bool) {
        self.bump();
        self.symbol(type_name);
        if self.eat_word("as") {
            self.decl_value_name(public);
        }
        self.decl_suffixes();
        self.block(|p| p.token_field(false));
        self.block_end();
    }

    fn theme(&mut self, public: bool) {
        self.bump();
        self.decl_value_name(public);
        self.expect_word("for");
        self.path_ref();
        if self.eat_word("extends") {
            self.path_ref();
        }
        self.decl_suffixes();
        self.block(|p| p.token_field(true));
        self.block_end();
    }

    fn token_field(&mut self, theme: bool) {
        let mark = self.mark();
        self.node(K::TokenKey, |p| {
            if matches!(p.kind(), K::String | K::Raw) {
                p.bump();
            } else {
                p.ident(value);
            }
        });
        self.lines_before(K::LBrace);
        let kind = match (theme, self.kind() == K::LBrace) {
            (false, false) => K::TokenField,
            (false, true) => K::TokenGroup,
            (true, false) => K::ThemeField,
            (true, true) => K::ThemeGroup,
        };
        self.node_from(mark, kind, |p| {
            if matches!(kind, K::TokenGroup | K::ThemeGroup) {
                p.block(|p| p.token_field(theme));
                p.block_end();
            } else {
                if !theme {
                    p.expect_cont(K::Colon);
                    p.type_expr();
                }
                p.required_initializer();
                if !theme {
                    p.decl_suffixes();
                }
                p.leaf_end();
            }
        });
    }

    pub(super) fn value_decl(&mut self, kind: K, public: bool) {
        self.bump();
        if kind != K::Extern || !self.extern_name_or_modifier() {
            self.decl_value_name(public);
        }
        self.expect_cont(K::Colon);
        self.type_expr();
        match kind {
            K::State | K::ConstDecl => self.required_initializer(),
            K::ContextDecl => self.default_value(),
            K::Extern if self.eat_cont(K::Eq) => self.string(),
            _ => {}
        }
        self.decl_suffixes();
        if matches!(kind, K::Computed | K::Out) {
            self.value_body();
        } else {
            self.leaf_end();
        }
    }

    fn extern_name_or_modifier(&mut self) -> bool {
        for word in ["readonly", "secret"] {
            let mark = self.mark();
            if self.eat_word(word) && self.kind() == K::Colon {
                self.finish(mark, K::Name);
                return true;
            }
        }
        false
    }

    fn value_body(&mut self) {
        if self.eat(K::Eq) {
            self.initializer();
            self.leaf_end();
        } else {
            self.lines_before(K::LBrace);
            self.node(K::PureBlock, |p| {
                if p.expect(K::LBrace) {
                    p.with_mode(NlMode::Hard, |p| {
                        p.newlines();
                        while p.at("let") {
                            p.node(K::Let, Self::let_declaration);
                            p.newlines();
                        }
                        p.expr();
                        p.newlines();
                        if !p.expect(K::RBrace) {
                            p.recover_pure_block();
                        }
                    });
                }
            });
            self.block_end();
        }
    }

    fn recover_pure_block(&mut self) {
        let mark = self.mark();
        while !matches!(self.kind(), K::RBrace | K::Eof) {
            self.skip_recovery_token();
        }
        if self.children.len() != mark {
            self.finish(mark, K::ErrorNode);
        }
        self.eat(K::RBrace);
    }

    pub(super) fn let_declaration(&mut self) {
        self.expect_word("let");
        self.let_tail();
    }

    fn let_tail(&mut self) {
        self.let_pattern(&mut Binders::new());
        if self.eat_cont(K::Colon) {
            self.type_expr();
        }
        self.required_initializer();
        self.leaf_end();
    }

    pub(super) fn default_value(&mut self) {
        if self.eat(K::Eq) {
            self.initializer();
        }
    }

    fn required_initializer(&mut self) {
        if self.expect(K::Eq) {
            self.initializer();
        } else {
            self.expr();
        }
    }

    fn initializer(&mut self) {
        if self.kind() == K::Newline && self.declaration_after_line() {
            let offset = self.previous;
            self.error_at(
                D::MissingExpression,
                TextRange::new(offset, offset),
                "expected initializer before declaration",
            );
            self.missing_token();
        } else {
            self.newlines();
            self.expr();
        }
    }

    fn action(&mut self) {
        self.bump();
        self.dispatch_name();
        self.optional_payload();
        if self.eat_cont(K::Eq) {
            self.string();
        }
        self.decl_suffixes();
        self.leaf_end();
    }

    pub(super) fn event(&mut self) {
        self.bump();
        self.dispatch_name();
        self.optional_payload();
        self.decl_suffixes();
        self.leaf_end();
    }

    fn dispatch_name(&mut self) {
        self.symbol(|text| bindable(text) && text != "write_intent");
    }

    fn optional_payload(&mut self) {
        self.delimited(K::LParen, K::RParen, |p| {
            if p.kind() != K::RParen {
                p.payload_decl();
            }
        });
    }

    fn payload_decl(&mut self) {
        self.node(K::PayloadDecl, |p| {
            // PayloadDecl: a leading `V :` selects fields, otherwise one type.
            if p.named(&[K::Colon]) {
                p.list(K::RParen, false, |p| {
                    p.node(K::PayloadField, |p| {
                        p.contract_key();
                        p.expect_cont(K::Colon);
                        p.type_expr();
                    });
                });
            } else {
                p.type_expr();
            }
        });
    }

    fn skin(&mut self) {
        self.bump();
        self.symbol(type_name);
        if self.kind() == K::LParen {
            self.args(K::LParen, K::RParen, true, |p| {
                p.node(K::SkinParam, |p| {
                    p.decl_value_name(true);
                    p.expect_cont(K::Colon);
                    p.typed_expr(false);
                    p.default_value();
                    p.decl_suffixes();
                });
            });
        }
        self.decl_suffixes();
        self.lines_before(K::LBrace);
        self.node(K::SkinBody, |p| p.block(Self::skin_item));
        self.block_end();
    }

    fn skin_item(&mut self) {
        if self.kind() == K::Ellipsis {
            self.node(K::SkinSpread, |p| {
                p.bump();
                p.path_ref();
                if p.kind() == K::LParen {
                    p.arguments();
                }
                p.leaf_end();
            });
        } else if self.at("part") {
            self.property_or(K::PartSkin, |p| {
                p.key();
                p.skin_leaf_body();
                p.block_end();
            });
        } else {
            self.skin_leaf_item(Owner::Skin);
        }
    }

    pub(super) fn skin_leaf_body(&mut self) {
        self.lines_before(K::LBrace);
        self.node(K::SkinLeafBody, |p| {
            p.block(|p| p.skin_leaf_item(Owner::Skin))
        });
    }

    pub(super) fn skin_leaf_item(&mut self, owner: Owner) {
        match self.word() {
            "when" => self.property_or(K::WhenBlock, |p| p.when_tail(owner)),
            "let" if owner != Owner::Mod => self.property_or(K::Let, Self::let_tail),
            _ if self.kind() == K::At => self.standalone_directive(owner),
            _ => self.property(),
        }
    }

    pub(super) fn property(&mut self) {
        self.node(K::Property, |p| {
            p.key();
            p.property_value();
        });
    }

    // In a property block, a structural word is also a valid V key.
    // Consume the shared word first and dispatch on the following colon.
    pub(super) fn property_or(&mut self, kind: K, tail: impl FnOnce(&mut Self)) {
        let mark = self.mark();
        self.bump();
        if self.kind() == K::Colon {
            self.finish(mark, K::SurfaceKey);
            self.node_from(mark, K::Property, Self::property_value);
        } else {
            self.node_from(mark, kind, tail);
        }
    }

    fn property_value(&mut self) {
        self.expect_cont(K::Colon);
        self.expr();
        self.leaf_end();
    }

    pub(super) fn when_block(&mut self, owner: Owner) {
        self.node(K::WhenBlock, |p| {
            p.bump();
            p.when_tail(owner);
        });
    }

    fn when_tail(&mut self, owner: Owner) {
        self.expr_no_record();
        self.block(|p| p.skin_leaf_item(owner));
        self.block_end();
    }

    fn mod_override(&mut self) {
        self.expect(K::At);
        self.expect_word("mod");
        self.expect_word("override");
        self.path_ref();
        self.lines_before(K::LBrace);
        self.node(K::ModBody, |p| {
            p.block(|p| {
                p.node(K::ModPart, |p| {
                    p.expect_word("part");
                    p.key();
                    p.lines_before(K::LBrace);
                    p.node(K::ModPartBody, |p| {
                        p.block(|p| p.skin_leaf_item(Owner::Mod))
                    });
                    p.block_end();
                });
            });
        });
        self.block_end();
    }

    fn keymap(&mut self) {
        self.bump();
        if self.kind() == K::Ident && type_name(self.word()) {
            self.symbol(type_name);
        }
        self.decl_suffixes();
        self.block(|p| p.standalone_directive(Owner::Keymap));
        self.block_end();
    }

    pub(super) fn decl_value_name(&mut self, require_public_spelling: bool) {
        let token = self.symbol(bindable);
        if require_public_spelling {
            self.no_leading_underscore(token);
        }
    }

    fn contract_key(&mut self) {
        let token = self.key();
        self.no_leading_underscore(token);
    }

    pub(super) fn no_leading_underscore(&mut self, token: Option<LexToken>) {
        if let Some(token) = token.filter(|&token| self.text(token).starts_with('_')) {
            self.error_at(
                D::InvalidIdentifier,
                token.range,
                "public names and contract fields cannot start with '_'",
            );
        }
    }
}
