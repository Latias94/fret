//! Rich text construction and span styling.

use fret_loader::schema::rich_span_fields::*;

use super::*;

const STYLE_TYPES: [Ty; CANONICAL_LEN] = {
    let mut types = [0; CANONICAL_LEN];
    types[COLOR] = nullable(TY_COLOR_ID);
    types[FONT_FAMILY] = nullable(TY_STRING_ID);
    types[FONT_NUMERIC] = nullable(TY_U64_ID);
    types[FONT_SIZE] = nullable(TY_LENGTH_ID);
    types[FONT_STYLE] = nullable(TY_U64_ID);
    types[FONT_WEIGHT] = nullable(TY_INT_ID);
    types[LANG] = nullable(TY_STRING_ID);
    types[LETTER_SPACING] = nullable(TY_LENGTH_ID);
    types
};

impl Checker<'_> {
    pub(super) fn span_call(
        &mut self,
        site: Site,
        env: &Env,
        syntax: &SyntaxNode,
        args: Vec<ast::Arg>,
    ) -> Option<Expr> {
        let mut text = None;
        let mut style: [Option<Expr>; CANONICAL_LEN] = std::array::from_fn(|_| None);
        for (index, arg) in args.into_iter().enumerate() {
            let authored = arg.key().map(|field| key(&field));
            let name = authored
                .as_deref()
                .unwrap_or(if index == 0 { "text" } else { "" });
            let (slot, hint) = if name == "text" {
                (&mut text, None)
            } else if let Some(index) = STYLE_KEYS.iter().position(|&field| field == name) {
                (&mut style[index], Some(STYLE_TYPES[index]))
            } else {
                self.error(
                    site,
                    arg.syntax(),
                    "E205",
                    format!("unknown span field `{name}`"),
                );
                return None;
            };
            if slot.is_some() {
                self.error(
                    site,
                    arg.syntax(),
                    "E_DUPLICATE_PROP",
                    format!("duplicate span field `{name}`"),
                );
                return None;
            }
            let value = arg.value()?;
            *slot = Some(if name == "text" {
                self.expr(site, env, value, None)?
            } else {
                self.property_expr(site, env, name, value, hint, true)?
            });
        }
        let Some(text) = text.filter(|value| {
            !self.is_any_nullable(value.ty)
                && self
                    .checked
                    .types
                    .secret_inner(value.ty)
                    .unwrap_or(value.ty)
                    == TY_STRING_ID
        }) else {
            self.error(site, syntax, "E205", "span requires non-null String text");
            return None;
        };
        let ty = if self.checked.types.taint(text.ty) == Taint::Public {
            TY_RICH_SPAN_ID
        } else {
            let result = self.checked.types.secret(TY_RICH_SPAN_ID);
            self.type_result(result, site, syntax)?
        };
        let style_ty = self.checked.types.tuple(STYLE_TYPES);
        let style_ty = self.type_result(style_ty, site, syntax)?;
        let style = style
            .into_iter()
            .map(|value| value.unwrap_or_else(|| constant(TY_NULL_LITERAL, 0)))
            .collect();
        let style = self.slotted(site, syntax, style_ty, style)?;
        Some(apply(ty, OP_RICH_SPAN, 0, vec![text, style]))
    }

    pub(super) fn rich_call(
        &mut self,
        site: Site,
        env: &Env,
        syntax: &SyntaxNode,
        args: &[ast::Arg],
    ) -> Option<Expr> {
        let arg = args.first()?.value()?;
        if let ast::Expr::List(list) = arg.clone() {
            let mut values = Vec::new();
            for item in list.items() {
                let ast::ListItem::Value(ast) = item else {
                    return self.rich_list(site, env, syntax, arg);
                };
                let value = self.expr(site, env, ast, None)?;
                if self.is_any_nullable(value.ty)
                    || self
                        .checked
                        .types
                        .secret_inner(value.ty)
                        .unwrap_or(value.ty)
                        != TY_RICH_SPAN_ID
                {
                    self.error(
                        site,
                        syntax,
                        "E205",
                        "rich requires a list of non-null RichSpan",
                    );
                    return None;
                }
                values.push(value);
            }
            let secret = values
                .iter()
                .any(|v| self.checked.types.taint(v.ty) == Taint::OuterSecret);
            let ty = if secret {
                let result = self.checked.types.secret(TY_RICH_TEXT_ID);
                self.type_result(result, site, syntax)?
            } else {
                TY_RICH_TEXT_ID
            };
            if values.is_empty() {
                return self.rich_list(site, env, syntax, arg);
            }
            return Some(Expr {
                ty,
                kind: ExprKind::Rich(values),
            });
        }
        self.rich_list(site, env, syntax, arg)
    }

    fn rich_list(
        &mut self,
        site: Site,
        env: &Env,
        syntax: &SyntaxNode,
        expr: ast::Expr,
    ) -> Option<Expr> {
        let value = if matches!(&expr, ast::Expr::List(l) if l.items().next().is_none()) {
            let list = self.checked.types.list(TY_RICH_SPAN_ID);
            let ty = self.type_result(list, site, syntax)?;
            self.expr(site, env, expr, Some(ty))?
        } else {
            self.expr(site, env, expr, None)?
        };
        let list_ty = self
            .checked
            .types
            .secret_inner(value.ty)
            .unwrap_or(value.ty);
        let elem = self.checked.types.list_elem(list_ty);
        if optional(list_ty)
            || optional(value.ty)
            || elem.is_none_or(|ty| {
                optional(ty) || self.checked.types.secret_inner(ty).unwrap_or(ty) != TY_RICH_SPAN_ID
            })
        {
            self.error(
                site,
                syntax,
                "E205",
                "rich requires a list of non-null RichSpan",
            );
            return None;
        }
        let ty = if self.checked.types.taint(value.ty) == Taint::Public {
            TY_RICH_TEXT_ID
        } else {
            let result = self.checked.types.secret(TY_RICH_TEXT_ID);
            self.type_result(result, site, syntax)?
        };
        Some(Expr {
            ty,
            kind: ExprKind::RichList(Box::new(value)),
        })
    }
}
