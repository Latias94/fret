//! Match checking, pattern bindings, and exhaustiveness.

use super::*;

impl Checker<'_> {
    pub(in crate::typecheck) fn check_match(
        &mut self,
        site: Site,
        node: &SyntaxNode,
        ty: Ty,
        pats: &[(ast::Pattern, Pattern)],
    ) {
        let mut rows = Vec::new();
        for (pat, typed) in pats {
            if (Coverage {
                checker: self,
                site,
            })
            .useful(&rows, &[typed], &[ty])
            .is_none()
            {
                self.lint(
                    site,
                    pat.syntax(),
                    "unreachable_match_arm",
                    "an earlier pattern already covers this arm",
                );
            }
            rows.push(vec![typed]);
        }
        let coverage = Coverage {
            checker: self,
            site,
        };
        if let Some(witness) = coverage.useful(&rows, &[&Pattern::Any], &[ty])
            && let Some(missing) = witness.first()
        {
            let missing = coverage.describe(missing, ty);
            self.error(
                site,
                node,
                "E213",
                format!("match does not cover `{missing}`"),
            );
        }
    }

    pub(super) fn match_expression(
        &mut self,
        site: Site,
        env: &Env,
        m: &ast::MatchExpr,
        hint: Option<ExprHint>,
    ) -> Option<Expr> {
        let scrutinee = self.expr(site, env, m.scrutinee()?, None)?;
        if !self.public(site, m.syntax(), &scrutinee, "a match scrutinee", false) {
            return None;
        }
        let mut patterns = Vec::new();
        let mut values = Vec::new();
        for arm in m.arms() {
            let mut inner = env.clone();
            let pattern = arm.pattern()?;
            let (condition, typed) = self.pattern(site, &mut inner, &pattern, &scrutinee)?;
            let value = self.contextual_expr(site, &inner, arm.value()?, hint)?;
            patterns.push((pattern, typed));
            values.push((condition, value));
        }
        self.check_match(site, m.syntax(), scrutinee.ty, &patterns);
        let (_, mut result) = values.pop()?;
        for (condition, value) in values.into_iter().rev() {
            result = self.merge_contextual(
                site,
                m.syntax(),
                condition,
                value,
                result,
                hint.map(ExprHint::ty),
            )?;
        }
        Some(result)
    }

    pub(in crate::typecheck) fn pattern(
        &mut self,
        site: Site,
        env: &mut Env,
        pat: &ast::Pattern,
        value: &Expr,
    ) -> Option<(Expr, Pattern)> {
        let mut result: Option<Expr> = None;
        let mut final_env = env.clone();
        let mut alternatives = Vec::new();
        for case in pat.cases() {
            let mut case_env = env.clone();
            let (next, coverage) = self.pattern_case(site, &mut case_env, &case, value)?;
            alternatives.push(coverage);
            result = Some(match result {
                None => {
                    final_env = case_env;
                    next
                }
                Some(prior) => {
                    for (n, local) in &mut final_env.locals {
                        let alternate = case_env.locals.get(n);
                        if let Some(alternate) = alternate
                            && local.value != alternate.value
                        {
                            local.value = self.merge(
                                site,
                                case.syntax(),
                                prior.clone(),
                                local.value.clone(),
                                alternate.value.clone(),
                            )?;
                        }
                    }
                    branch(TY_BOOL_ID, prior, constant(TY_BOOL_ID, 1), next)
                }
            });
        }
        *env = final_env;
        let coverage = if alternatives.len() == 1 {
            alternatives.pop()?
        } else {
            Pattern::Or(alternatives)
        };
        Some((result?, coverage))
    }

    fn pattern_case(
        &mut self,
        site: Site,
        env: &mut Env,
        case: &ast::Case,
        value: &Expr,
    ) -> Option<(Expr, Pattern)> {
        let syntax = case.syntax();
        if let Some(bind) = case.binder() {
            env.bind(bind.identifier()?.text().to_owned(), value.clone());
            return Some((constant(TY_BOOL_ID, 1), Pattern::Any));
        }
        if !self.public(site, syntax, value, "a refutable pattern", false) {
            return None;
        }
        if case
            .literal()
            .is_some_and(|literal| literal.text() == "null")
        {
            return Some(match value.ty {
                TY_NULL_LITERAL => (
                    constant(TY_BOOL_ID, 1),
                    Pattern::Case(Constructor::Null, Vec::new()),
                ),
                ty if optional(ty) => (
                    unary(TY_BOOL_ID, OP_IS_NULL, 0, value.clone()),
                    Pattern::Case(Constructor::Null, Vec::new()),
                ),
                _ => (constant(TY_BOOL_ID, 0), Pattern::Or(Vec::new())),
            });
        }
        if optional(value.ty) {
            let present = unary(base(value.ty), OP_UNWRAP_OPT, 0, value.clone());
            if !self.public(site, syntax, &present, "a refutable pattern", false) {
                return None;
            }
            let (test, coverage) = self.present_pattern_case(site, env, case, &present)?;
            return Some((
                branch(
                    TY_BOOL_ID,
                    unary(TY_BOOL_ID, OP_IS_NULL, 0, value.clone()),
                    constant(TY_BOOL_ID, 0),
                    test,
                ),
                Pattern::Case(Constructor::Present, vec![coverage]),
            ));
        }
        self.present_pattern_case(site, env, case, value)
    }

    fn present_pattern_case(
        &mut self,
        site: Site,
        env: &mut Env,
        case: &ast::Case,
        value: &Expr,
    ) -> Option<(Expr, Pattern)> {
        let syntax = case.syntax();
        if let Some(tuple) = case.tuple() {
            let num_fields = tuple.elements().count();
            if self
                .checked
                .types
                .get(value.ty)
                .is_none_or(|n| n.kind != NominalTypeKind::Tuple || n.members.len() != num_fields)
            {
                self.error(
                    site,
                    syntax,
                    "E205",
                    "tuple pattern does not match the scrutinee's tuple type",
                );
                return None;
            }
            let mut condition = constant(TY_BOOL_ID, 1);
            let mut fields = Vec::new();
            for (i, field) in tuple.elements().enumerate() {
                let v = self.project(site, syntax, value.clone(), &i.to_string(), false)?;
                let (next, coverage) = self.pattern(site, env, &field, &v)?;
                condition = branch(TY_BOOL_ID, condition, next, constant(TY_BOOL_ID, 0));
                fields.push(coverage);
            }
            return Some((condition, Pattern::Case(Constructor::Product, fields)));
        }
        if let Some(literal) = case.literal() {
            let negative = if case.is_negative() { "-" } else { "" };
            let parse = fret_syntax::parse_expr(&format!("{negative}{}", literal.text()));
            let candidate = ast::child::<ast::Expr>(&parse.root())
                .and_then(|a| self.expr(site, env, a, Some(value.ty)))?;
            let ExprKind::Constant(literal) = &candidate.kind else {
                self.error(
                    site,
                    syntax,
                    "E205",
                    "pattern requires a typed scalar literal",
                );
                return None;
            };
            let coverage = Pattern::Case(Constructor::Literal(literal.clone()), Vec::new());
            return Some((
                binary(TY_BOOL_ID, OP_EQ_NE_CMP, 0, value.clone(), candidate),
                coverage,
            ));
        }
        let variant = case_name(case)?;
        let Some((index, payload)) = self.checked.types.variant(value.ty, &variant) else {
            self.error(site, syntax, "E205", format!("unknown case `{variant}`"));
            return None;
        };
        let mut cond = unary(TY_BOOL_ID, OP_IS_VARIANT, index, value.clone());
        let mut args = case.dot_case().map_or_else(
            || case.arguments().collect::<Vec<_>>(),
            |dot| dot.arguments().collect(),
        );
        let fields = if let Some(ty) = payload {
            let extracted = Expr {
                ty,
                kind: ExprKind::VariantPayload {
                    value: Box::new(value.clone()),
                    variant: index,
                    index: 0,
                },
            };
            let payload =
                if args.iter().all(ast::PatArg::is_rest) {
                    Pattern::Any
                } else if let [arg] = args.as_slice()
                    && arg.key().is_none()
                    && !arg.is_rest()
                {
                    let (c, coverage) = self.pattern(site, env, &arg.pattern()?, &extracted)?;
                    cond = branch(TY_BOOL_ID, cond, c, constant(TY_BOOL_ID, 0));
                    coverage
                } else {
                    let Some(nominal) = self.checked.types.get(ty).filter(|n| {
                        matches!(n.kind, NominalTypeKind::Struct | NominalTypeKind::Tuple)
                    }) else {
                        self.error(
                            site,
                            syntax,
                            "E205",
                            "variant pattern does not match its payload type",
                        );
                        return None;
                    };
                    let mut fields = vec![Pattern::Any; nominal.members.len()];
                    let mut used = BTreeSet::new();
                    for (i, arg) in args.drain(..).enumerate().filter(|(_, arg)| !arg.is_rest()) {
                        let Some(field) = arg.key().map(|k| key(&k)).or_else(|| {
                            self.checked
                                .types
                                .get(ty)?
                                .members
                                .get(i)
                                .map(|m| m.0.clone())
                        }) else {
                            self.error(
                                site,
                                arg.syntax(),
                                "E205",
                                "too many variant payload patterns",
                            );
                            return None;
                        };
                        let field_value =
                            self.project(site, syntax, extracted.clone(), &field, false)?;
                        let (index, _) = self.checked.types.field(ty, &field)?;
                        if !used.insert(index) {
                            self.error(
                                site,
                                arg.syntax(),
                                "E207",
                                format!("duplicate pattern for `{field}`"),
                            );
                            return None;
                        }
                        let (next, coverage) =
                            self.pattern(site, env, &arg.pattern()?, &field_value)?;
                        cond = branch(TY_BOOL_ID, cond, next, constant(TY_BOOL_ID, 0));
                        *fields.get_mut(usize::from(index))? = coverage;
                    }
                    Pattern::Case(Constructor::Product, fields)
                };
            vec![payload]
        } else {
            if !args.is_empty() {
                self.error(
                    site,
                    syntax,
                    "E205",
                    "unit variant pattern cannot have a payload",
                );
                return None;
            }
            Vec::new()
        };
        Some((cond, Pattern::Case(Constructor::Variant(index), fields)))
    }
}

fn case_name(case: &ast::Case) -> Option<String> {
    if let Some(dot) = case.dot_case().and_then(|case| case.member()) {
        return Some(dot.text().to_owned());
    }
    Some(
        case.variant()?
            .syntax()
            .text()
            .trim()
            .rsplit("::")
            .next()?
            .to_owned(),
    )
}
