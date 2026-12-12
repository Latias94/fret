//! Node conditionals, loops, and virtual window bindings.

use super::*;

impl Checker<'_> {
    fn conditional_directives(&mut self, site: Site, env: &Env, node: &SyntaxNode) {
        for directive in node.children().filter_map(ast::DirectiveAttachment::cast) {
            self.directive(site, env, &directive);
        }
    }

    pub(super) fn if_body(&mut self, site: Site, env: &Env, node: &SyntaxNode) {
        self.conditional_directives(site, env, node);
        let Some(cond) = ast::child::<ast::IfCond>(node) else {
            return;
        };
        let (mut yes, mut no) = (env.clone(), env.clone());
        let value = if let Some(test) = cond.let_condition() {
            self.if_let(site, &mut yes, &test)
        } else if let Some(e) = cond.expression() {
            yes = narrowed(env, &e, true);
            no = narrowed(env, &e, false);
            self.condition(site, env, e)
        } else {
            None
        };
        if let Some(value) = value {
            self.emit_value(site, cond.syntax(), "if", value, None);
        }
        for child in node.children() {
            match child.kind() {
                K::Body | K::Handler => self.body(site, &mut yes, &child),
                K::ElseNode | K::ElseHandler => self.body(site, &mut no, &child),
                _ => {}
            }
        }
    }

    pub(super) fn if_let(&mut self, site: Site, env: &mut Env, test: &ast::IfLet) -> Option<Expr> {
        let scrutinee = self.expr(site, env, test.expression()?, None)?;
        if !self.public(
            site,
            test.syntax(),
            &scrutinee,
            "an if let scrutinee",
            false,
        ) {
            return None;
        }
        let pat = test.pattern()?;
        let cases: Vec<_> = pat.cases().collect();
        if let [case] = cases.as_slice()
            && let Some(bind) = case.binder()
        {
            let n = bind.identifier()?.text().to_owned();
            if n == "_" || !optional(scrutinee.ty) || scrutinee.ty == TY_NULL_LITERAL {
                self.error(
                    site,
                    test.syntax(),
                    "E206",
                    "if let binding requires a nullable value and a named binder",
                );
                return None;
            }
            env.bind(
                n,
                unary(base(scrutinee.ty), OP_UNWRAP_OPT, 0, scrutinee.clone()),
            );
            return Some(unary(
                TY_BOOL_ID,
                OP_PURE_ARITH,
                crate::emit::dag::ARITH_NOT,
                unary(TY_BOOL_ID, OP_IS_NULL, 0, scrutinee),
            ));
        }
        self.pattern(site, env, &pat, &scrutinee)
            .map(|(test, _)| test)
    }

    pub(super) fn match_body(&mut self, site: Site, env: &Env, node: &SyntaxNode) {
        self.conditional_directives(site, env, node);
        let Some(e) = ast::child::<ast::Expr>(node) else {
            return;
        };
        let Some(value) = self.expr(site, env, e, None) else {
            return;
        };
        if !self.public(site, node, &value, "a match scrutinee", false) {
            return;
        }
        let arms = node
            .children()
            .filter(|n| matches!(n.kind(), K::NodeArm | K::HandlerArm))
            .collect::<Vec<_>>();
        let value = if node.kind() == K::MatchHandler {
            let Some(slot) = self.alloc_slot(site, node, OP_LOAD_STATE) else {
                return;
            };
            let ty = value.ty;
            self.emit_value(site, node, "match", value, Some(slot));
            load(ty, OP_LOAD_STATE, slot, 0)
        } else {
            self.emit_value(site, node, "match", value.clone(), None);
            value
        };
        let mut patterns = Vec::new();
        let count = arms.len();
        for arm in arms {
            let mut env = env.clone();
            if let Some(pat) = ast::child::<ast::Pattern>(&arm)
                && let Some((cond, typed)) = self.pattern(site, &mut env, &pat, &value)
            {
                self.emit_value(site, &arm, "arm", cond, None);
                patterns.push((pat, typed));
            }
            self.body(site, &mut env, &arm);
        }
        if patterns.len() == count {
            self.check_match(site, node, value.ty, &patterns);
        }
    }

    pub(super) fn for_node(
        &mut self,
        site: Site,
        env: &Env,
        for_node: &ast::ForNode,
    ) -> Option<()> {
        for directive in for_node
            .directives()
            .filter(|directive| directive.builtin() != Some(fret_syntax::BuiltinDirective::Bounded))
        {
            self.directive(site, env, &directive);
        }
        let source = for_node.source()?;
        let virtualization = source.virtualization();
        let mut bounds = for_node.directives().filter(|directive| {
            directive.builtin() == Some(fret_syntax::BuiltinDirective::Bounded)
        });
        if let Some(bound) = bounds.next() {
            let limit = bound.payload().and_then(|payload| {
                let mut arguments = payload.arguments();
                let arg = arguments.next()?;
                (arguments.next().is_none() && arg.key().is_some_and(|name| key(&name) == "max"))
                    .then_some(arg)
            });
            let limit = limit.and_then(|arg| {
                let value = tokens::fold(self.expr(site, env, arg.value()?, Some(TY_INT_ID))?);
                (value.ty == TY_INT_ID && scalar(&value).is_some_and(|bits| (bits as i64) > 0))
                    .then_some((arg, value))
            });
            if let Some((arg, value)) = limit
                && bounds.next().is_none()
                && source.virtualization().is_none()
            {
                self.emit_value(site, arg.syntax(), "@bounded:max", value, None);
            } else {
                self.error(
                    site,
                    bound.syntax(),
                    "E205",
                    "@bounded requires one static positive Int maximum on an eager loop",
                );
            }
        }
        let grid = if let Some(virtualization) = &virtualization {
            self.virtual_grid(site, for_node, virtualization)?
        } else {
            false
        };
        let value = if let Some(virtualization) = &virtualization {
            self.directive(site, env, virtualization);
            self.expr(
                site,
                env,
                virtualization.payload()?.virtual_adapter()?,
                None,
            )?
        } else {
            self.expr(site, env, source.iterable()?, None)?
        };
        if !self.public(site, source.syntax(), &value, "iteration", false) {
            return None;
        }
        let Some(ty) = self.checked.types.list_elem(value.ty).filter(|_| {
            !optional(value.ty)
                && self
                    .checked
                    .types
                    .get(value.ty)
                    .is_some_and(|nominal| nominal.adapter == virtualization.is_some())
        }) else {
            self.error(
                site,
                source.syntax(),
                "E205",
                "iteration requires a list or a virtual adapter",
            );
            return None;
        };
        let (ty, index_ty) = if grid {
            let cell = self.checked.types.virtual_cell(ty);
            let cell = self.type_result(cell, site, source.syntax())?;
            let index = self.checked.types.tuple([TY_INT_ID, TY_INT_ID]);
            (cell, self.type_result(index, site, source.syntax())?)
        } else {
            (ty, TY_INT_ID)
        };
        self.emit_value(site, source.syntax(), "for", value, None);
        let mut env = env.clone();
        let mut slots = [None; 2];
        for ((slot, ty), pat) in slots
            .iter_mut()
            .zip([ty, index_ty])
            .zip(for_node.patterns())
        {
            let id = self.alloc_slot(site, pat.syntax(), OP_LOAD_PARAM)?;
            self.bind_pattern(site, &mut env, &pat, load(ty, OP_LOAD_PARAM, id, 0));
            if !pat
                .binder()
                .is_some_and(|binder| binder.identifier().is_none())
            {
                *slot = Some(id);
            }
        }
        self.checked
            .loop_slots
            .insert((site.owner, for_node.syntax().range().start), slots);
        if let Some(e) = source.key_expression()
            && let Some(key) = self.expr(site, &env, e, None)
            && self.public(site, source.syntax(), &key, "a retained list key", true)
        {
            let discrete = self.checked.types.get(key.ty).is_some_and(|n| {
                n.kind == NominalTypeKind::Enum && n.members.len() == n.units.len()
            });
            if optional(key.ty)
                || !discrete && !matches!(key.ty, TY_U64_ID | TY_INT_ID | TY_STRING_ID)
            {
                self.error(
                    site,
                    source.syntax(),
                    "E205",
                    "iteration key must be a non-null discrete key",
                );
            }
            self.emit_value(site, source.syntax(), "key", key, None);
        }
        if let Some(body) = for_node.body() {
            self.body(site, &mut env, body.syntax());
        }
        Some(())
    }

    fn virtual_grid(
        &mut self,
        site: Site,
        for_node: &ast::ForNode,
        directive: &ast::DirectiveAttachment,
    ) -> Option<bool> {
        let options: BTreeSet<_> = directive
            .payload()?
            .virtual_options()
            .filter_map(|option| option.key().map(|name| key(&name)))
            .collect();
        let has = |name: &str| options.contains(name);
        let grid_options = [
            "row_extent",
            "col_extent",
            "cols",
            "frozen_rows",
            "frozen_cols",
        ]
        .into_iter()
        .any(has);
        let viewport = for_node
            .syntax()
            .parent()
            .and_then(SyntaxNode::parent)
            .and_then(|node| ast::Node::cast(node.clone()));
        let grid = if let Some(viewport) =
            viewport.filter(|node| node.name().is_some_and(|tag| name(&tag) == "scroll_view"))
        {
            let axis = viewport
                .actuals()
                .into_iter()
                .flat_map(|actuals| actuals.arguments().collect::<Vec<_>>())
                .find(|arg| arg.key().is_some_and(|name| key(&name) == "axis"));
            match axis.and_then(|arg| arg.expression().or_else(|| arg.binding()?.expression())) {
                Some(ast::Expr::DotEnum(axis)) => {
                    axis.member().is_some_and(|name| name.text() == "both")
                }
                None => false,
                Some(_) => {
                    self.error(
                        site,
                        directive.syntax(),
                        "E307",
                        "a virtual scroll viewport requires a static axis",
                    );
                    return None;
                }
            }
        } else {
            grid_options
        };
        if (grid && (!has("row_extent") || !has("col_extent") || has("extent")))
            || (!grid && grid_options)
        {
            self.error(
                site,
                directive.syntax(),
                "E307",
                "virtual extent and frozen bands must match the viewport axes",
            );
            return None;
        }
        Some(grid)
    }
}
