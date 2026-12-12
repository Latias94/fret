//! Typed operators, scalar promotion, and value-branch joins.

use super::*;

impl Checker<'_> {
    pub(super) fn prefix(
        &mut self,
        site: Site,
        env: &Env,
        prefix: &ast::PrefixExpr,
        want: Option<Ty>,
    ) -> Option<Expr> {
        let op = prefix.operator()?.kind();
        let ast = prefix.operand()?;
        if op == K::Minus
            && want != Some(TY_NUMBER_ID)
            && let ast::Expr::Literal(literal) = &ast
            && let Some(token) = literal.value()
            && let Some((number, "")) = numeric(token.text())
            && number.replace('_', "").parse::<u64>() == Ok(i64::MIN.unsigned_abs())
        {
            return Some(constant(TY_INT_ID, i64::MIN as u64));
        }
        let value = self.expr(
            site,
            env,
            ast,
            want.filter(|&ty| op == K::Minus && (dimensional(ty) || ty == TY_NUMBER_ID)),
        )?;
        let ty = self
            .checked
            .types
            .secret_inner(value.ty)
            .unwrap_or(value.ty);
        if optional(value.ty)
            || optional(ty)
            || (op == K::Bang && ty != TY_BOOL_ID)
            || (op == K::Minus && !ordinary_numeric(ty) && !dimensional(ty))
        {
            self.error(site, prefix.syntax(), "E205", "invalid unary operand type");
            return None;
        }
        let out = if op == K::Minus && ty == TY_RATIO_ID {
            TY_NUMBER_ID
        } else {
            ty
        };
        if let Some(bits) = scalar(&value) {
            return Some(constant(
                out,
                match (op, ty) {
                    (K::Bang, _) => u64::from(bits == 0),
                    (_, TY_INT_ID) => (bits as i64).wrapping_neg() as u64,
                    (_, TY_LENGTH_ID) => {
                        let (tag, bits) = length_parts(bits);
                        length_bits(tag, -f32::from_bits(bits))
                    }
                    _ => (-f64::from_bits(bits)).to_bits(),
                },
            ));
        }
        let out = if value.ty != ty {
            let result = self.checked.types.lift(out);
            self.type_result(result, site, prefix.syntax())?
        } else {
            out
        };
        Some(unary(
            out,
            OP_PURE_ARITH,
            if op == K::Bang { ARITH_NOT } else { ARITH_NEG },
            value,
        ))
    }

    pub(super) fn binary_expr(
        &mut self,
        site: Site,
        env: &Env,
        bin: &ast::BinaryExpr,
        want: Option<Ty>,
    ) -> Option<Expr> {
        let mut operands = bin.operands();
        let ast_left = operands.next()?;
        let ast_right = operands.next()?;
        let op = bin.operator()?.kind();
        let syntax = bin.syntax();
        if matches!(op, K::And | K::Or) {
            let left = self.condition(site, env, ast_left.clone())?;
            let right = self.condition(site, &narrowed(env, &ast_left, op == K::And), ast_right)?;
            return Some(if op == K::And {
                branch(TY_BOOL_ID, left, right, constant(TY_BOOL_ID, 0))
            } else {
                branch(TY_BOOL_ID, left, constant(TY_BOOL_ID, 1), right)
            });
        }
        let hint = want
            .map(|ty| {
                if matches!(ty, TY_SIZE_SPEC_ID | TY_TRACK_SIZE_ID) {
                    TY_LENGTH_ID
                } else {
                    ty
                }
            })
            .filter(|&ty| dimensional(ty) && matches!(op, K::Plus | K::Minus));
        let left_hint = hint.or_else(|| {
            literal_percent(&ast_left)
                .then_some(TY_LENGTH_ID)
                .filter(|_| literal_length(&ast_right))
        });
        let mut left = self.contextual_expr(site, env, ast_left, left_hint.map(ExprHint::Type))?;
        let left_inner = base(self.checked.types.secret_inner(left.ty).unwrap_or(left.ty));
        let right_hint = (left.ty != TY_NULL_LITERAL
            && !matches!(op, K::Star | K::Slash | K::Percent))
        .then_some(left_inner)
        .or(if op == K::Coalesce { want } else { None });
        let mut right =
            self.contextual_expr(site, env, ast_right, right_hint.map(ExprHint::Type))?;
        if op == K::Coalesce {
            return self.coalesce(site, syntax, left, right);
        }
        if matches!(op, K::EqEq | K::NotEq)
            && (left.ty == TY_NULL_LITERAL || right.ty == TY_NULL_LITERAL)
        {
            let value = if left.ty == TY_NULL_LITERAL {
                right
            } else {
                left
            };
            if !self.public(site, syntax, &value, "a null check", false) {
                return None;
            }
            let is_eq = op == K::EqEq;
            let cond = if !optional(value.ty) || value.ty == TY_NULL_LITERAL {
                constant(
                    TY_BOOL_ID,
                    u64::from((value.ty == TY_NULL_LITERAL) == is_eq),
                )
            } else {
                let check = unary(TY_BOOL_ID, OP_IS_NULL, 0, value);
                if is_eq {
                    check
                } else {
                    unary(TY_BOOL_ID, OP_PURE_ARITH, ARITH_NOT, check)
                }
            };
            return Some(cond);
        }
        let right_inner = base(
            self.checked
                .types
                .secret_inner(right.ty)
                .unwrap_or(right.ty),
        );
        let equality = matches!(op, K::EqEq | K::NotEq);
        let compare = matches!(op, K::Lt | K::Le | K::Gt | K::Ge);
        let any_percent = [&left, &right].into_iter().any(|value| {
            value.ty == TY_LENGTH_ID
                && scalar(value).is_some_and(|bits| length_parts(bits).0 == LENGTH_PERCENT)
        });
        if any_percent
            && (compare
                || equality
                || op == K::Slash && left_inner == TY_LENGTH_ID && right_inner == TY_LENGTH_ID)
        {
            self.error(
                site,
                syntax,
                "E205",
                "parent-relative lengths cannot be compared or divided by another length",
            );
            return None;
        }
        let secret = self.checked.types.taint(left.ty) != Taint::Public
            || self.checked.types.taint(right.ty) != Taint::Public;
        if equality {
            if left_inner != right_inner {
                if ordinary_numeric(left_inner) && ordinary_numeric(right_inner) && !secret {
                    left = self.assign(site, syntax, left, TY_NUMBER_ID)?;
                    right = self.assign(site, syntax, right, TY_NUMBER_ID)?;
                } else {
                    self.error(
                        site,
                        syntax,
                        "E205",
                        "equality operands must share a base type",
                    );
                    return None;
                }
            }
            let ty = if secret {
                let result = self.checked.types.secret(TY_BOOL_ID);
                self.type_result(result, site, syntax)?
            } else {
                TY_BOOL_ID
            };
            return Some(binary(
                ty,
                OP_EQ_NE_CMP,
                u16::from(op == K::NotEq),
                left,
                right,
            ));
        }
        if [left.ty, right.ty]
            .into_iter()
            .any(|ty| optional(ty) || self.checked.types.secret_inner(ty).is_some_and(optional))
        {
            self.error(
                site,
                syntax,
                "E205",
                "arithmetic on a nullable value requires a fallback",
            );
            return None;
        }
        let out = match (left_inner, right_inner, op) {
            (a, b, _) if ordinary_numeric(a) && ordinary_numeric(b) => {
                if compare {
                    TY_BOOL_ID
                } else if a == TY_INT_ID && b == TY_INT_ID && op != K::Slash {
                    TY_INT_ID
                } else {
                    TY_NUMBER_ID
                }
            }
            (TY_U64_ID, TY_U64_ID, _) => {
                if compare {
                    TY_BOOL_ID
                } else {
                    TY_U64_ID
                }
            }
            (a, b, K::Plus | K::Minus) if a == b && dimensional(a) => a,
            (a, b, K::Star | K::Slash) if dimensional(a) && ordinary_numeric(b) => a,
            (a, b, K::Star) if ordinary_numeric(a) && dimensional(b) => b,
            (a, b, K::Slash) if a == b && dimensional(a) => TY_NUMBER_ID,
            (a, b, _) if a == b && dimensional(a) && compare => TY_BOOL_ID,
            _ => {
                self.error(
                    site,
                    syntax,
                    "E205",
                    "incompatible types in arithmetic or comparison",
                );
                return None;
            }
        };
        let mode = arithmetic(op)?;
        let ty = if secret {
            let result = self.checked.types.secret(out);
            self.type_result(result, site, syntax)?
        } else {
            out
        };
        Some(binary(ty, OP_PURE_ARITH, mode, left, right))
    }

    fn coalesce(
        &mut self,
        site: Site,
        syntax: &SyntaxNode,
        left: Expr,
        mut right: Expr,
    ) -> Option<Expr> {
        if !self.public(site, syntax, &left, "the null check of ??", false) {
            return None;
        }
        if !optional(left.ty) {
            self.lint(
                site,
                syntax,
                "redundant_coalesce_or_opt_chain",
                "left operand cannot be null",
            );
            return Some(left);
        }
        if left.ty == TY_NULL_LITERAL {
            return Some(right);
        }
        let present = base(left.ty);
        // Outer opt-out is public. Only the chosen fallback is promoted.
        if self.checked.types.secret_inner(present).is_some()
            && right.ty != TY_NULL_LITERAL
            && !optional(right.ty)
        {
            right = self.assign(site, syntax, right, present)?;
        }
        let Some(ty) = merge_branch_types(present, right.ty) else {
            self.error(
                site,
                syntax,
                "E205",
                "null fallback must match the non-null type",
            );
            return None;
        };
        Some(Expr {
            ty,
            kind: ExprKind::Coalesce {
                left: Box::new(left),
                right: Box::new(right),
            },
        })
    }

    pub(in crate::typecheck) fn merge(
        &mut self,
        site: Site,
        syntax: &SyntaxNode,
        condition: Expr,
        mut yes: Expr,
        mut no: Expr,
    ) -> Option<Expr> {
        if merge_branch_types(yes.ty, no.ty).is_none() {
            if self.checked.types.taint(yes.ty) == Taint::OuterSecret && no.ty != TY_NULL_LITERAL {
                no = self.assign(site, syntax, no, yes.ty)?;
            } else if self.checked.types.taint(no.ty) == Taint::OuterSecret
                && yes.ty != TY_NULL_LITERAL
            {
                yes = self.assign(site, syntax, yes, no.ty)?;
            }
        }
        let Some(ty) = merge_branch_types(yes.ty, no.ty) else {
            self.error(site, syntax, "E205", "branch value types cannot be joined");
            return None;
        };
        Some(branch(ty, condition, yes, no))
    }

    pub(super) fn merge_contextual(
        &mut self,
        site: Site,
        syntax: &SyntaxNode,
        condition: Expr,
        mut yes: Expr,
        mut no: Expr,
        hint: Option<Ty>,
    ) -> Option<Expr> {
        if hint == Some(TY_SIZE_SPEC_ID) {
            match (yes.ty, no.ty) {
                (TY_LENGTH_ID, TY_SIZE_SPEC_ID) => yes = self.assign(site, syntax, yes, no.ty)?,
                (TY_SIZE_SPEC_ID, TY_LENGTH_ID) => no = self.assign(site, syntax, no, yes.ty)?,
                _ => {}
            }
        }
        self.merge(site, syntax, condition, yes, no)
    }
}
