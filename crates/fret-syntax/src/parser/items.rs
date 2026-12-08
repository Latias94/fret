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
        let exported = self.visibility();
        let kind = match self.word() {
            "import" => K::Import,
            "enum" => K::Enum,
            "struct" => K::Struct,
            "type" => K::TypeAlias,
            "template" => K::Template,
            "theme" => K::Theme,
            "style" => K::SharedStyle,
            "keyframes" => K::Keyframes,
            "const" => K::ConstDecl,
            "context" => K::ContextDecl,
            "fn" => K::FnDecl,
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
            "let" => K::Let,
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
            K::TypeAlias => p.type_alias(),
            K::FnDecl => p.fn_decl(),
            K::Template => {
                p.bump();
                p.type_decl_name();
                p.type_params();
                p.attachments(Owner::Template);
                p.block(|p| {
                    p.body_item(Owner::Template);
                });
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
            K::Let => p.pure_alias(),
            _ => p.value_declaration(kind),
        });
    }

    fn import(&mut self) {
        self.bump();
        if self.kind() == K::LBrace {
            self.node(K::ImportList, |p| {
                p.args(K::LBrace, K::RBrace, false, |p| {
                    p.node(K::ImportItem, |p| {
                        let validate = if type_name(p.word()) {
                            type_name
                        } else {
                            bindable
                        };
                        p.ident(validate);
                        if p.eat_word("as") {
                            p.ident(validate);
                        }
                    });
                });
            });
            self.expect_word("from");
            self.string();
        } else {
            self.string();
            if self.eat_word("as") {
                self.ident(bindable);
            }
        }
        self.leaf_end();
    }

    fn visibility(&mut self) -> bool {
        if !self.eat_word("export") {
            return false;
        }
        if self.kind() == K::LParen {
            self.node(K::PackageVisibility, |p| {
                p.bump();
                p.expect_word("package");
                p.expect(K::RParen);
            });
        }
        true
    }

    fn type_decl_name(&mut self) {
        self.node(K::Name, |p| {
            p.ident(type_name);
        });
    }

    fn type_params(&mut self) {
        if self.kind() == K::Lt {
            self.node(K::TypeParams, |p| {
                p.type_arguments(|p| {
                    p.ident(type_name);
                });
            });
        }
    }

    fn enum_decl(&mut self) {
        self.bump();
        self.type_decl_name();
        self.type_params();
        self.attachments(Owner::Declaration);
        self.args(K::LBrace, K::RBrace, false, |p| {
            p.node(K::EnumCase, |p| {
                p.ident(type_name);
                if p.kind() == K::LParen {
                    p.delimited(K::LParen, K::RParen, Self::payload_decl);
                }
                p.attachments(Owner::Declaration);
            });
        });
        self.block_end();
    }

    fn struct_decl(&mut self) {
        self.bump();
        self.type_decl_name();
        self.type_params();
        self.attachments(Owner::Declaration);
        self.block(|p| {
            p.node(K::Field, |p| {
                p.ident(value);
                p.expect_cont(K::Colon);
                p.type_expr();
                if p.eat_cont(K::Eq) {
                    p.expr(1);
                }
                p.attachments(Owner::Declaration);
                if !p.eat(K::Comma) {
                    p.leaf_end();
                }
            });
        });
        self.block_end();
    }

    fn type_alias(&mut self) {
        self.bump();
        self.type_decl_name();
        self.type_params();
        self.expect_cont(K::Eq);
        self.type_expr();
        self.attachments(Owner::Declaration);
        self.leaf_end();
    }

    fn fn_decl(&mut self) {
        self.bump();
        self.ident(bindable);
        self.type_params();
        self.node(K::FnParams, |p| {
            p.args(K::LParen, K::RParen, true, |p| {
                p.node(K::FnParam, |p| {
                    p.ident(local_bind);
                    p.expect(K::Colon);
                    p.type_expr();
                });
            });
        });
        self.expect_cont(K::ThinArrow);
        self.type_expr();
        self.attachments(Owner::Declaration);
        self.value_body(K::FnDecl);
    }

    fn theme_item(&mut self) {
        match self.word() {
            "import" => self.node(K::Import, Self::import),
            "layer" => self.node(K::LayerBlock, Self::layer),
            _ if self.kind() == K::At => {
                self.directive(Owner::Theme, true);
            }
            _ => self.visible_sheet_item(true),
        }
    }

    fn sheet_item(&mut self) {
        self.visible_sheet_item(false);
    }

    fn visible_sheet_item(&mut self, allow_import: bool) {
        let mark = self.mark();
        self.visibility();
        if self.at("style") {
            self.node_from(mark, K::SharedStyle, |p| p.style(true));
        } else if allow_import && self.at("import") {
            self.node_from(mark, K::Import, Self::import);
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
            K::Ident if self.at("let") && !self.property_head() => {
                self.node(K::Let, Self::pure_alias);
            }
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

    fn pure_alias(&mut self) {
        self.bump();
        self.ident(bindable);
        if self.eat_cont(K::Colon) {
            self.type_expr();
        }
        self.value_body(K::Let);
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
                while p.eat_cont(K::Pipe) {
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
        self.ident(if kind == K::Let { local_bind } else { bindable });
        if kind != K::Let || self.kind() == K::Colon {
            if kind == K::Extern {
                self.expect(K::Colon);
            } else {
                self.expect_cont(K::Colon);
            }
            self.type_expr();
        }
        match kind {
            K::Extern => {
                if self.eat(K::Eq) {
                    self.string();
                }
                self.attachments(Owner::Extern);
            }
            K::Param | K::ContextDecl => {
                if self.eat(K::Eq) {
                    if !self.initializer_continues() {
                        return;
                    }
                    self.expr(1);
                }
                self.attachments(if kind == K::Param {
                    Owner::Param
                } else {
                    Owner::Declaration
                });
            }
            _ => return self.value_body(kind),
        }
        self.leaf_end();
    }

    fn value_body(&mut self, kind: K) {
        if matches!(kind, K::Computed | K::Out | K::FnDecl) && self.kind() == K::LBrace {
            self.node(K::PureBlock, |p| {
                let open = p.bump();
                p.mode(false, |p| {
                    p.newlines();
                    while p.at("let") {
                        p.node(K::Let, |p| p.value_declaration(K::Let));
                        p.newlines();
                    }
                    p.expr(1);
                    p.newlines();
                    if p.kind() != K::RBrace
                        && let Some(&end) = p.balanced.get(&open.range.start)
                        && p.peek(0).range.end < end
                    {
                        p.error(D::UnexpectedToken, "expected `}` after the tail expression");
                        p.node(K::ErrorNode, |p| {
                            while p.kind() != K::Eof && p.peek(0).range.end < end {
                                p.bump();
                            }
                        });
                    }
                    p.expect(K::RBrace);
                });
            });
            self.block_end();
        } else {
            if self.expect(K::Eq) && !self.initializer_continues() {
                return;
            }
            self.expr(1);
            match kind {
                K::State => {
                    self.attachments(Owner::State);
                }
                K::ConstDecl | K::FnDecl => {
                    self.attachments(Owner::Declaration);
                }
                _ => {}
            }
            self.leaf_end();
        }
    }

    fn initializer_continues(&mut self) -> bool {
        if self.kind() != K::Newline {
            return true;
        }
        let declaration = self.declaration_boundary();
        self.newlines();
        if declaration || self.kind() == K::Ident && self.next() == K::LBrace {
            self.missing(D::MissingExpression, "expected an initializer after `=`");
            return false;
        }
        true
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
                p.payload_decl();
            }
        });
    }

    fn payload_decl(&mut self) {
        if self.named(&[K::Colon]) {
            self.list(K::RParen, false, |p| {
                p.node(K::PayloadField, |p| {
                    p.ident(value);
                    p.expect(K::Colon);
                    p.type_expr();
                });
            });
        } else {
            self.type_expr();
        }
    }

    fn event(&mut self) {
        self.bump();
        self.ident(bindable);
        self.optional_payload_type();
        self.attachments(Owner::Declaration);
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

    fn self_modifier_head(&self) -> bool {
        self.at("export") && self.next() == K::At
            || self.kind() == K::Ellipsis
                && self.next() == K::Ident
                && self.text(self.peek(1)) == "root"
    }

    fn check_block_head(&mut self, seen_child: bool) {
        if seen_child && (self.kind() == K::At || self.self_modifier_head()) {
            self.error(
                D::UnexpectedToken,
                "self-modifier or directive must appear before child nodes; add `{ ... }` to the preceding child node to attach it there",
            );
        }
    }

    fn body_block(&mut self, owner: Owner) -> usize {
        let mut seen_child = false;
        let mut virtuals = 0;
        self.block(|p| {
            p.check_block_head(seen_child);
            if p.kind() == K::At {
                virtuals += usize::from(p.directive(owner, true) == "virtual");
            } else {
                seen_child |= p.body_item(owner);
            }
        });
        virtuals
    }

    /// Read a body item and report whether it starts the block's child area.
    pub(super) fn body_item(&mut self, owner: Owner) -> bool {
        if self.kind() == K::At {
            self.directive(owner, true);
            return false;
        }
        if self.self_modifier_head() {
            if owner != Owner::Node {
                self.error(D::UnexpectedToken, "self-modifier requires a node body");
            }
            self.node(K::NodeSelfMod, |p| {
                if p.kind() == K::Ellipsis {
                    p.root_spread();
                } else {
                    p.export_part(true);
                }
                p.leaf_end();
            });
            return false;
        }
        if self.kind() != K::Ident {
            self.error(D::UnexpectedToken, "expected body item");
            self.recover_line();
            return false;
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
            return false;
        }
        if owner == Owner::Node && self.at("root") && self.next() == K::LBrace {
            self.node(K::RootBlock, |p| {
                p.bump();
                p.block(Self::property);
                p.block_end();
            });
            return false;
        }
        if self.next() == K::ColonColon {
            self.retained_node();
            return true;
        }
        let head = self.word();
        if matches!(
            (head, self.next()),
            ("import", K::String | K::Raw | K::LBrace)
                | ("theme" | "extern" | "action" | "export", K::Ident)
                | ("export", K::LParen)
        ) {
            self.error(
                D::UnexpectedToken,
                &format!("top-level declaration '{head}' cannot appear inside a template body"),
            );
            self.recover_line();
            return false;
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
                return true;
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
                return false;
            }
            _ => {
                self.retained_node();
                return true;
            }
        };
        self.node(kind, |p| match kind {
            K::Event => p.event(),
            K::Forward => p.forward(),
            K::Choreo => p.choreo(),
            K::MatchNode => p.match_node(),
            K::ForNode => p.for_node(),
            K::Slot => p.slot(),
            K::Provide => {
                p.bump();
                p.name();
                if p.eat_cont(K::Colon) {
                    p.expr(1);
                } else if p.expect_cont(K::Bind) {
                    p.writable();
                }
                p.leaf_end();
            }
            K::Consume => {
                p.bump();
                p.mode_modifier();
                p.name();
                p.expect_word("as");
                p.ident(bindable);
                if p.eat_cont(K::Colon) {
                    p.type_expr();
                }
                if p.eat_cont(K::Eq) {
                    p.expr(1);
                }
                p.leaf_end();
            }
            K::InlineStyle => p.style(false),
            K::On => p.on(),
            _ => p.value_declaration(kind),
        });
        matches!(kind, K::MatchNode | K::ForNode | K::Slot)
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
            p.path_ref(false);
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
                    K::Ellipsis => p.root_spread(),
                    K::Ident if p.at("export") => p.export_part(false),
                    _ => break,
                }
            }
            if p.kind() == K::LBrace {
                p.body_block(Owner::Node);
                p.block_end();
            } else {
                p.leaf_end();
            }
        });
    }

    fn root_spread(&mut self) {
        self.node(K::RootSpread, |p| {
            p.bump();
            p.expect_word("root");
        });
    }

    fn export_part(&mut self, standalone: bool) {
        let mut following = Vec::new();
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
            while p.kind() == K::At {
                let end = p.children.len();
                let range = p.peek(0).range;
                let key = p.directive_with_owner(false, |key| match key {
                    "deprecated" => Owner::Declaration,
                    _ => Owner::Node,
                });
                if key != "deprecated" {
                    // The next node directive owns its prefix and leading trivia.
                    following = p.children.split_off(end);
                    if standalone {
                        p.error_at(D::UnexpectedToken, range, "expected leaf end");
                    }
                    break;
                }
            }
        });
        self.children.extend(following);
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
        self.body_block(Owner::Arm);
    }

    fn match_node(&mut self) {
        self.bump();
        let arity = self.scrutinees();
        self.attachments(Owner::Arm);
        let mut seen_arm = false;
        self.block(|p| {
            p.check_block_head(seen_arm);
            if p.kind() == K::At || p.self_modifier_head() {
                p.body_item(Owner::Arm);
            } else {
                seen_arm = true;
                p.node(K::NodeArm, |p| {
                    p.mode(true, |p| {
                        p.arm_pattern(arity);
                        p.expect(K::Arrow);
                    });
                    p.newlines();
                    p.arm();
                    p.block_end();
                });
            }
        });
        self.block_end();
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
        let item = self.ident(local_bind);
        if self.eat(K::Comma) {
            let range = self.peek(0).range;
            if self.ident(local_bind) == item && item != "_" {
                self.error_at(D::InvalidIdentifier, range, "duplicate loop binder");
            }
        }
        let owner = if self.eat_word("in") {
            self.condition();
            self.expect_word("key");
            self.condition();
            Owner::For
        } else {
            Owner::VirtualFor
        };
        let header_virtuals = self.attachments(owner);
        let block = self.peek(0).range;
        let body_virtuals = self.body_block(owner);
        if owner == Owner::VirtualFor && header_virtuals + body_virtuals != 1 {
            self.error_at(
                D::InvalidDirective,
                block,
                "adapter-owned for requires one @virtual",
            );
        }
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
            self.body_block(Owner::Slot);
            self.block_end();
        } else {
            self.leaf_end();
        }
    }

    fn on(&mut self) {
        self.bump();
        self.node(K::EventKey, |p| {
            let start = p.peek(0).range.start;
            p.ident(value);
            if p.kind() == K::Minus && p.peek(0).range.start == p.previous {
                while p.kind() == K::Minus
                    && p.peek(0).range.start == p.previous
                    && p.next() == K::Ident
                    && p.adjacent_next()
                {
                    p.bump();
                    p.ident(value);
                }
                if p.previous > start {
                    p.error_at(
                        D::InvalidIdentifier,
                        TextRange::new(start, p.previous),
                        "event names use snake_case; replace hyphens with underscores",
                    );
                }
            }
        });
        if self.kind() == K::LParen {
            self.args(K::LParen, K::RParen, false, Self::bind_field);
        }
        self.expect_cont(K::Arrow);
        self.handler_arm_body();
    }

    fn bind_field(&mut self) {
        self.node(K::BindField, |p| {
            if p.eat_word("_") {
                return;
            }
            if p.named(&[K::Colon]) {
                p.ident(value);
                p.expect(K::Colon);
                p.ident(local_bind);
            } else {
                p.ident(bindable);
            }
        });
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
        self.node(K::Handler, |p| {
            p.block(|p| {
                if p.at("if") {
                    p.if_node(true);
                } else if p.at("let") {
                    p.node(K::Let, |p| p.value_declaration(K::Let));
                } else if p.at("match") {
                    p.node(K::MatchHandler, Self::match_handler);
                } else {
                    p.operation();
                    p.leaf_end();
                }
            })
        });
    }

    fn match_handler(&mut self) {
        self.bump();
        let arity = self.scrutinees();
        self.block(|p| {
            p.node(K::HandlerArm, |p| {
                p.arm_pattern(arity);
                p.expect_cont(K::Arrow);
                p.handler_arm_body();
            });
        });
        self.block_end();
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
                    p.args(K::LParen, K::RParen, true, Self::arg);
                }
            });
        } else {
            self.node(K::SetOp, |p| {
                p.expect_word("set");
                p.writable();
                p.expect_cont(K::Eq);
                p.expr(1);
            });
        }
    }
}
