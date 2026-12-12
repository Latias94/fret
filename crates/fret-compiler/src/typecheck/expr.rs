#![deny(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use super::{
    pattern::{Constructor, Coverage, Pattern},
    types::{base, nullable, optional},
    values::StaticValues,
    *,
};
use crate::emit::dag::{
    ARITH_ABS, ARITH_ADD, ARITH_ATAN2, ARITH_CEIL, ARITH_COS, ARITH_DIV, ARITH_FLOOR, ARITH_GE,
    ARITH_GT, ARITH_INVERSE_LERP, ARITH_LE, ARITH_LENGTH_TO_SIZE, ARITH_LENGTH_TO_TRACK,
    ARITH_LERP, ARITH_LT, ARITH_MAX, ARITH_MIN, ARITH_MUL, ARITH_NEG, ARITH_NOT, ARITH_NUMBER,
    ARITH_PCT, ARITH_RATIO, ARITH_REM, ARITH_REMAP, ARITH_ROUND, ARITH_SIN, ARITH_SUB,
    COLOR_LINEAR_RGBA, COLOR_MIX, COLOR_OKLCH, COLOR_SRGBA, COLOR_WITH_ALPHA, GRADIENT_CONIC,
    GRADIENT_LINEAR, GRADIENT_RADIAL, SIZE_FIT_CONTENT, SIZE_FLEX_FIT, SIZE_FR, SIZE_MINMAX,
    SIZE_REPEAT, SIZE_TRACK_FR,
};

mod composites;
mod operators;
mod patterns;
mod prelude;
mod projections;
mod properties;
mod rich;

pub(super) use properties::property_type;

pub(crate) const LENGTH_PERCENT: u32 = 6;
pub(super) const SIZE_TAG_FR: u32 = 2;
const MAX_GRID_TRACKS: usize = 64;

pub(crate) fn numeric(text: &str) -> Option<(&str, &str)> {
    let end = text
        .find(|c: char| !(c.is_ascii_digit() || matches!(c, '.' | '_')))
        .unwrap_or(text.len());
    Some((text.get(..end)?, text.get(end..)?))
}

pub(crate) fn length_bits(tag: u32, value: f32) -> u64 {
    (u64::from(tag) << 32) | u64::from(value.to_bits())
}

pub(crate) fn length_parts(bits: u64) -> (u32, u32) {
    ((bits >> 32) as u32, bits as u32)
}

pub(crate) fn scalar(expr: &Expr) -> Option<u64> {
    if let ExprKind::Constant(Constant::Bits(bits)) = &expr.kind {
        Some(*bits)
    } else {
        None
    }
}

pub(crate) fn text(expr: &Expr) -> Option<&str> {
    if let ExprKind::Constant(Constant::String(value)) = &expr.kind {
        Some(value)
    } else {
        None
    }
}

fn unpack_number(expr: &Expr) -> Option<f64> {
    let raw = scalar(expr)?;
    Some(match expr.ty {
        TY_INT_ID => raw as i64 as f64,
        TY_NUMBER_ID | TY_RATIO_ID | TY_RATIO_SCALE_ID | TY_ANGLE_ID | TY_DURATION_ID => {
            f64::from_bits(raw)
        }
        _ => return None,
    })
}

fn arithmetic(op: K) -> Option<u16> {
    Some(match op {
        K::Plus => ARITH_ADD,
        K::Minus => ARITH_SUB,
        K::Star => ARITH_MUL,
        K::Slash => ARITH_DIV,
        K::Percent => ARITH_REM,
        K::Lt => ARITH_LT,
        K::Le => ARITH_LE,
        K::Gt => ARITH_GT,
        K::Ge => ARITH_GE,
        _ => return None,
    })
}

pub(crate) const PSEUDO_STATES: [&str; 15] = [
    "hover",
    "pressed",
    "focused",
    "focus_visible",
    "disabled",
    "readonly",
    "rtl",
    "selected",
    "checked",
    "indeterminate",
    "open",
    "active",
    "dragging",
    "drop_target",
    "invalid",
];

fn apply(ty: Ty, opcode: u8, mode: u16, args: Vec<Expr>) -> Expr {
    Expr {
        ty,
        kind: ExprKind::Apply { opcode, mode, args },
    }
}

fn ordinary_numeric(ty: Ty) -> bool {
    matches!(ty, TY_NUMBER_ID | TY_RATIO_ID | TY_INT_ID)
}
fn dimensional(ty: Ty) -> bool {
    matches!(ty, TY_LENGTH_ID | TY_ANGLE_ID | TY_DURATION_ID)
}

#[derive(Clone, Copy)]
enum ExprHint {
    Type(Ty),
    ClampOperand,
    RatioScalar(Ty),
}

impl ExprHint {
    fn ty(self) -> Ty {
        match self {
            Self::Type(ty) => ty,
            Self::ClampOperand => TY_SIZE_SPEC_ID,
            Self::RatioScalar(ty) => ty,
        }
    }
}

impl Checker<'_> {
    pub(super) fn expr(
        &mut self,
        site: Site,
        env: &Env,
        ast: ast::Expr,
        expected: Option<Ty>,
    ) -> Option<Expr> {
        let syntax = ast.syntax().clone();
        let want = expected.map(|ty| base(self.checked.types.secret_inner(ty).unwrap_or(ty)));
        let value = match ast {
            ast::Expr::Literal(lit) => self.literal(site, &lit, want)?,
            ast::Expr::Name(ref n) => self.reference(site, env, n.name()?, &syntax)?,
            ast::Expr::Token(query) => self.token_query(site, &query)?,
            ast::Expr::DotEnum(dot) => self.dot(site, env, &dot, want)?,
            ast::Expr::Group(group) => return self.expr(site, env, group.expression()?, expected),
            ast::Expr::Field(field) => self.field_expr(site, env, &field)?,
            ast::Expr::Index(index) => self.index_expr(site, env, &index)?,
            ast::Expr::Prefix(prefix) => self.prefix(site, env, &prefix, want)?,
            ast::Expr::Binary(binary) => self.binary_expr(site, env, &binary, want)?,
            ast::Expr::Ternary(ternary) => {
                self.ternary_expr(site, env, &ternary, want.map(ExprHint::Type))?
            }
            ast::Expr::Format(format) => self.format(site, env, &format)?,
            ast::Expr::Record(record) => self.record(site, env, &record, want, false)?,
            ast::Expr::Tuple(tuple) => {
                let fields = want
                    .and_then(|ty| self.checked.types.get(ty))
                    .filter(|n| n.kind == NominalTypeKind::Tuple)
                    .map(|n| n.members.clone())
                    .unwrap_or_default();
                let items = tuple
                    .elements()
                    .enumerate()
                    .map(|(i, field)| self.expr(site, env, field, fields.get(i).map(|p| p.1)))
                    .collect::<Option<Vec<_>>>()?;
                self.composite(site, &syntax, NominalTypeKind::Tuple, items)?
            }
            ast::Expr::List(list) => self.list(site, env, &list, want)?,
            ast::Expr::Call(call) => self.call(site, env, &call, want)?,
            ast::Expr::Match(m) => {
                self.match_expression(site, env, &m, want.map(ExprHint::Type))?
            }
            ast::Expr::Handle(h) => {
                if self.role == PackageRole::Mod || !site.host_allowed() {
                    self.error(
                        site,
                        &syntax,
                        if self.role == PackageRole::Mod {
                            "E507"
                        } else {
                            "E416"
                        },
                        "a live node handle is forbidden here",
                    );
                }
                constant(TY_U64_ID, blake3_64(h.name()?.text().as_bytes()))
            }
        };
        if let Some(ty) = expected {
            self.assign(site, &syntax, value, ty)
        } else {
            Some(value)
        }
    }

    fn ternary_expr(
        &mut self,
        site: Site,
        env: &Env,
        ternary: &ast::TernaryExpr,
        hint: Option<ExprHint>,
    ) -> Option<Expr> {
        let mut args = ternary.operands();
        let condition_ast = args.next()?;
        let condition = self.condition(site, env, condition_ast.clone())?;
        let yes_env = narrowed(env, &condition_ast, true);
        let no_env = narrowed(env, &condition_ast, false);
        let yes = self.contextual_expr(site, &yes_env, args.next()?, hint)?;
        let no = self.contextual_expr(site, &no_env, args.next()?, hint)?;
        self.merge_contextual(
            site,
            ternary.syntax(),
            condition,
            yes,
            no,
            hint.map(ExprHint::ty),
        )
    }

    pub(super) fn skin_choice_expr(
        &mut self,
        site: Site,
        env: &Env,
        expr: ast::Expr,
    ) -> Option<Expr> {
        let ast::Expr::Ternary(ternary) = expr else {
            return match expr {
                ast::Expr::Group(group) => self.skin_choice_expr(site, env, group.expression()?),
                expr => self.expr(site, env, expr, None),
            };
        };
        let mut operands = ternary.operands();
        let test = operands.next()?;
        let condition = self.condition(site, env, test.clone())?;
        let yes = self.skin_choice_expr(site, &narrowed(env, &test, true), operands.next()?)?;
        let no = self.skin_choice_expr(site, &narrowed(env, &test, false), operands.next()?)?;
        if let Some(ty) = merge_branch_types(yes.ty, no.ty) {
            return Some(branch(ty, condition, yes, no));
        }
        // Each alternative keeps its own argument layout. Only the selected
        // arm is evaluated, and the unselected tuple field is null.
        let syntax = ternary.syntax();
        let ty = self
            .checked
            .types
            .tuple([nullable(yes.ty), nullable(no.ty)]);
        let ty = self.type_result(ty, site, syntax)?;
        let null = || constant(TY_NULL_LITERAL, 0);
        let yes = self.slotted(site, syntax, ty, vec![yes, null()])?;
        let no = self.slotted(site, syntax, ty, vec![null(), no])?;
        Some(branch(ty, condition, yes, no))
    }

    fn contextual_expr(
        &mut self,
        site: Site,
        env: &Env,
        expr: ast::Expr,
        hint: Option<ExprHint>,
    ) -> Option<Expr> {
        if let Some(ExprHint::RatioScalar(ty)) = hint {
            let node = expr.syntax().clone();
            let value = match expr {
                ast::Expr::Literal(lit) if literal_percent(&ast::Expr::Literal(lit.clone())) => {
                    self.literal(site, &lit, Some(TY_RATIO_ID))?
                }
                ast::Expr::Group(group) => {
                    return self.contextual_expr(site, env, group.expression()?, hint);
                }
                ast::Expr::Ternary(ternary) => return self.ternary_expr(site, env, &ternary, hint),
                ast::Expr::Match(m) => return self.match_expression(site, env, &m, hint),
                expr => self.contextual_expr(site, env, expr, Some(ExprHint::Type(base(ty))))?,
            };
            let value = if optional(ty) && value.ty == nullable(TY_RATIO_ID) {
                let is_null = unary(TY_BOOL_ID, OP_IS_NULL, 0, value.clone());
                let ratio = unary(TY_RATIO_ID, OP_UNWRAP_OPT, 0, value);
                let number = self.assign(site, &node, ratio, TY_NUMBER_ID)?;
                branch(ty, is_null, constant(TY_NULL_LITERAL, 0), number)
            } else {
                self.assign(site, &node, value, ty)?
            };
            return Some(value);
        }
        let ty = hint.map(ExprHint::ty);
        if ty == Some(TY_TRACK_SIZE_ID) {
            return self.expr(site, env, expr, ty);
        }
        // Keep Length operands available to the scalar clamp overload. Other
        // contexts (including the fallback of a Size coalesce) use their own type.
        let sizing_operand = matches!(hint, Some(ExprHint::ClampOperand));
        match expr {
            ast::Expr::Literal(lit) => self.literal(
                site,
                &lit,
                if sizing_operand {
                    Some(TY_LENGTH_ID)
                } else {
                    ty
                },
            ),
            ast::Expr::DotEnum(dot) => self.dot(site, env, &dot, ty),
            ast::Expr::Binary(binary) => self.binary_expr(site, env, &binary, ty),
            ast::Expr::Group(group) => self.contextual_expr(site, env, group.expression()?, hint),
            ast::Expr::Record(record) => self.record(site, env, &record, ty, false),
            ast::Expr::List(list) => self.list(site, env, &list, ty),
            ast::Expr::Ternary(ternary) => self.ternary_expr(site, env, &ternary, hint),
            ast::Expr::Match(m) => self.match_expression(site, env, &m, hint),
            ast::Expr::Call(call)
                if ty == Some(TY_SIZE_SPEC_ID)
                    && call.name().is_some_and(|callee| name(&callee) == "clamp") =>
            {
                self.call(
                    site,
                    env,
                    &call,
                    if sizing_operand {
                        Some(TY_LENGTH_ID)
                    } else {
                        ty
                    },
                )
            }
            expr => self.expr(site, env, expr, None),
        }
    }

    pub(super) fn assign(
        &mut self,
        site: Site,
        node: &SyntaxNode,
        value: Expr,
        slot: Ty,
    ) -> Option<Expr> {
        if type_assignable_to_slot(value.ty, slot) {
            return Some(value);
        }
        let source = value.ty;
        let destination = base(slot);
        if self.checked.types.secret_inner(destination).is_some()
            && self.checked.types.taint(source) != Taint::OuterSecret
            && source != TY_NULL_LITERAL
        {
            let lifted = self.checked.types.lift(source);
            if self.type_result(lifted, site, node)? == destination {
                return Some(Expr {
                    ty: destination,
                    kind: ExprKind::Wrap(Box::new(value)),
                });
            }
        }
        if !optional(source) {
            let inner = self.checked.types.secret_inner(source).unwrap_or(source);
            let target = self
                .checked
                .types
                .secret_inner(destination)
                .unwrap_or(destination);
            let (mode, can_convert) = match (inner, target) {
                (TY_INT_ID | TY_RATIO_ID, TY_NUMBER_ID) => (ARITH_NUMBER, true),
                (TY_LENGTH_ID, TY_SIZE_SPEC_ID) => (ARITH_LENGTH_TO_SIZE, true),
                (TY_LENGTH_ID, TY_TRACK_SIZE_ID) => (ARITH_LENGTH_TO_TRACK, true),
                _ => (0, false),
            };
            if can_convert && (source == inner || destination != target) {
                if source == inner && destination != target {
                    let value = unary(target, OP_PURE_ARITH, mode, value);
                    return Some(Expr {
                        ty: destination,
                        kind: ExprKind::Wrap(Box::new(value)),
                    });
                }
                if let Some(raw) = scalar(&value) {
                    let bits = if mode == ARITH_NUMBER {
                        unpack_number(&value)?.to_bits()
                    } else {
                        raw
                    };
                    return Some(constant(destination, bits));
                }
                return Some(unary(destination, OP_PURE_ARITH, mode, value));
            }
        }
        self.error(
            site,
            node,
            if self.checked.types.taint(source) != Taint::Public
                && self.checked.types.taint(slot) == Taint::Public
            {
                "E501"
            } else {
                "E205"
            },
            "expression type does not match its destination",
        );
        None
    }

    fn non_percent_length(&mut self, site: Site, node: &SyntaxNode, value: &Expr) -> Option<()> {
        if self.static_values().contains_percent_length(value) {
            self.error(
                site,
                node,
                "E205",
                "NonPercentLength excludes percent lengths",
            );
            None
        } else {
            Some(())
        }
    }

    pub(super) fn constrain_value(
        &mut self,
        site: Site,
        node: &SyntaxNode,
        module: usize,
        declared: Option<ast::TypeExpr>,
        value: Expr,
    ) -> Option<Expr> {
        if declared.is_some_and(|ty| self.non_percent_type(module, ty)) {
            self.non_percent_length(site, node, &value)?;
        }
        Some(value)
    }

    fn non_percent_type(&self, mut module: usize, mut ty: ast::TypeExpr) -> bool {
        for _ in 0..128 {
            if let Some(inner) = ty.grouping().and_then(|group| group.inner()) {
                ty = inner;
                continue;
            }
            let Some(name) = ty.name().map(|ident| name(&ident)) else {
                return false;
            };
            if name == "NonPercentLength" {
                return true;
            }
            let Some(symbol) = self.program.resolve(module, &name) else {
                return false;
            };
            let Some(alias) =
                ast::TypeAlias::cast(symbol.node.clone()).and_then(|alias| alias.type_expr())
            else {
                return false;
            };
            module = symbol.module;
            ty = alias;
        }
        false
    }

    pub(super) fn condition(&mut self, site: Site, env: &Env, ast: ast::Expr) -> Option<Expr> {
        let node = ast.syntax().clone();
        let cond = self.expr(site, env, ast, None)?;
        if !self.public(site, &node, &cond, "a control-flow condition", false) {
            return None;
        }
        self.assign(site, &node, cond, TY_BOOL_ID)
    }

    fn literal(&mut self, site: Site, lit: &ast::LiteralExpr, want: Option<Ty>) -> Option<Expr> {
        let token = lit.value()?;
        let raw = token.text();
        let result = match token.kind() {
            K::String | K::Raw => {
                let value = fret_syntax::decode_string_literal(raw)?;
                if let Some(
                    ty @ (TY_ASSET_ICON_ID | TY_ASSET_IMAGE_ID | TY_ASSET_CUE_ID | TY_ASSET_FONT_ID
                    | TY_ASSET_CURSOR_ID),
                ) = want
                {
                    let id = self.asset(site, lit.syntax(), &value, ty)?;
                    return Some(constant(ty, u64::from(id)));
                }
                Some(string_expr(value))
            }
            K::Color => color(raw).map(|color| Expr {
                ty: TY_COLOR_ID,
                kind: ExprKind::Constant(Constant::Color(color)),
            }),
            K::NumCandidate => self.number(site, lit.syntax(), raw, want),
            _ => match raw {
                "true" => Some(constant(TY_BOOL_ID, 1)),
                "false" => Some(constant(TY_BOOL_ID, 0)),
                "null" => Some(constant(TY_NULL_LITERAL, 0)),
                _ => None,
            },
        };
        if result.is_none() && token.kind() != K::NumCandidate {
            self.error(site, lit.syntax(), "E205", "invalid scalar literal");
        }
        result
    }

    fn number(
        &mut self,
        site: Site,
        node: &SyntaxNode,
        text: &str,
        want: Option<Ty>,
    ) -> Option<Expr> {
        let (number, suffix) = numeric(text)?;
        let magnitude = number.replace('_', "");
        let Some(v) = magnitude.parse::<f64>().ok().filter(|v| v.is_finite()) else {
            self.error(
                site,
                node,
                "E205",
                "scalar literal exceeds the finite ABI range",
            );
            return None;
        };
        let integer = |signed: bool| {
            if signed {
                magnitude.parse::<i64>().ok().map(|v| v as u64)
            } else {
                magnitude.parse::<u64>().ok()
            }
        };
        let length = |tag| {
            constant(
                want.filter(|&t| matches!(t, TY_SIZE_SPEC_ID | TY_TRACK_SIZE_ID))
                    .unwrap_or(TY_LENGTH_ID),
                length_bits(tag, v as f32),
            )
        };
        let value = match suffix {
            "" if want == Some(TY_RATIO_ID)
                && (number.contains('.') || v == 0.0)
                && (0.0..=1.0).contains(&v) =>
            {
                constant(TY_RATIO_ID, v.to_bits())
            }
            "" if want == Some(TY_U64_ID) => {
                constant(TY_U64_ID, self.integer_literal(site, node, integer(false))?)
            }
            "" if want == Some(TY_NUMBER_ID) || number.contains('.') => {
                constant(TY_NUMBER_ID, v.to_bits())
            }
            "" if v == 0.0
                && want.is_some_and(|ty| {
                    matches!(ty, TY_LENGTH_ID | TY_SIZE_SPEC_ID | TY_TRACK_SIZE_ID)
                }) =>
            {
                length(LEN_TAG_PX)
            }
            "" if v == 0.0 && want.is_some_and(|ty| matches!(ty, TY_DURATION_ID | TY_ANGLE_ID)) => {
                constant(want?, v.to_bits())
            }
            "" => constant(TY_INT_ID, self.integer_literal(site, node, integer(true))?),
            "u64" => constant(TY_U64_ID, self.integer_literal(site, node, integer(false))?),
            "x" => constant(TY_RATIO_SCALE_ID, v.to_bits()),
            "dp" => length(LEN_TAG_DP),
            "px" => length(LEN_TAG_PX),
            "rem" => length(LEN_TAG_REM),
            "vw" => length(LEN_TAG_VW),
            "vh" => length(LEN_TAG_VH),
            "vmin" => length(LEN_TAG_VMIN),
            "vmax" => length(LEN_TAG_VMAX),
            "%" if want == Some(TY_RATIO_ID) && v <= 100.0 => {
                constant(TY_RATIO_ID, (v / 100.0).to_bits())
            }
            "%" if want.is_some_and(|ty| {
                matches!(ty, TY_LENGTH_ID | TY_SIZE_SPEC_ID | TY_TRACK_SIZE_ID)
            }) =>
            {
                length(LENGTH_PERCENT)
            }
            "%" => {
                self.error(
                    site,
                    node,
                    "E214",
                    "percent literal requires a length or a ratio context",
                );
                return None;
            }
            "fr" => constant(
                if want == Some(TY_TRACK_SIZE_ID) {
                    TY_TRACK_SIZE_ID
                } else {
                    TY_SIZE_SPEC_ID
                },
                length_bits(SIZE_TAG_FR, v as f32),
            ),
            "ms" => constant(TY_DURATION_ID, v.to_bits()),
            "s" => constant(TY_DURATION_ID, (v * 1000.0).to_bits()),
            "rad" => constant(TY_ANGLE_ID, v.to_bits()),
            "deg" => constant(TY_ANGLE_ID, v.to_radians().to_bits()),
            "turn" => constant(TY_ANGLE_ID, (v * std::f64::consts::TAU).to_bits()),
            _ => {
                self.error(
                    site,
                    node,
                    "E104",
                    format!("unknown numeric unit `{suffix}`"),
                );
                return None;
            }
        };
        if self.role == PackageRole::Mod && matches!(suffix, "vw" | "vh" | "vmin" | "vmax") {
            self.error(site, node, "E613", "viewport units are forbidden in Mods");
        }
        if (matches!(value.ty, TY_LENGTH_ID | TY_SIZE_SPEC_ID | TY_TRACK_SIZE_ID)
            && !(v as f32).is_finite())
            || (matches!(value.ty, TY_DURATION_ID | TY_ANGLE_ID)
                && unpack_number(&value).is_some_and(|v| !v.is_finite()))
        {
            self.error(
                site,
                node,
                "E205",
                "unit conversion exceeds the finite ABI range",
            );
            return None;
        }
        Some(value)
    }

    fn integer_literal(
        &mut self,
        site: Site,
        node: &SyntaxNode,
        value: Option<u64>,
    ) -> Option<u64> {
        if value.is_none() {
            self.error(
                site,
                node,
                "E205",
                "integer literal exceeds its 64-bit range",
            );
        }
        value
    }

    fn reference(
        &mut self,
        site: Site,
        env: &Env,
        n: ast::Name,
        syntax: &SyntaxNode,
    ) -> Option<Expr> {
        let n = name(&n);
        if let Some(local) = env.locals.get(&n) {
            if local.unbacked && !env.provided.contains(&n) {
                self.error(
                    site,
                    syntax,
                    "E415",
                    format!(
                        "unbacked channel `{n}` must be narrowed with is_provided before reading it"
                    ),
                );
            }
            return Some(local.value.clone());
        }
        if let Some(symbol) = self.program.resolve(site.module, &n) {
            let (module, node) = (symbol.module, symbol.node.clone());
            self.warn_deprecated(site, syntax, &node);
            match node.kind() {
                K::Skin => {
                    let skin = ast::Skin::cast(node)?;
                    self.skin_arguments(site, env, syntax, (module, &skin), std::iter::empty())?;
                    let id = self.skin_id(site, syntax, module, skin.syntax())?;
                    return Some(constant(TY_U64_ID, u64::from(id)));
                }
                K::Tokens | K::Theme | K::Keyframes => {
                    return Some(constant(TY_U64_ID, blake3_64(decl_name(&node).as_bytes())));
                }
                K::ConstDecl | K::PureAlias => return self.global(site, module, &node),
                K::Extern | K::Computed | K::State | K::ContextDecl if site.host_allowed() => {
                    return self.global(site, module, &node);
                }
                K::Extern | K::Computed | K::State | K::ContextDecl => {
                    self.error(
                        site,
                        syntax,
                        self.static_error(site),
                        "a host or mutable binding is forbidden in this expression scope",
                    );
                    return None;
                }
                _ => {}
            }
        }
        if let Some((owner, member)) = n.rsplit_once("::")
            && let Ok(ty) =
                self.checked
                    .types
                    .named(self.program, site.module, owner, &[], &env.subst)
            && let Some((variant, None)) = self.checked.types.variant(ty, member)
        {
            return Some(Expr {
                ty,
                kind: ExprKind::Enum {
                    variant,
                    payload: None,
                },
            });
        }
        self.error(site, syntax, "E202", format!("unknown value `{n}`"));
        None
    }

    fn warn_deprecated(&mut self, site: Site, reference: &SyntaxNode, declaration: &SyntaxNode) {
        for note in declaration
            .children()
            .filter_map(ast::DeclSuffix::cast)
            .filter_map(|suffix| suffix.payload())
            .flat_map(|payload| payload.deprecation_fields().collect::<Vec<_>>())
            .filter(|field| field.key().is_some_and(|name| key(&name) == "note"))
            .filter_map(|field| field.value().and_then(string))
        {
            let warning = CompilerDiagnostic {
                code: "deprecated".to_owned(),
                severity: Severity::Warning,
                path: self.path(site.module).to_owned(),
                span: span(reference),
                message: note,
            };
            if !self.diagnostics.contains(&warning) {
                self.diagnostics.push(warning);
            }
        }
    }

    pub(super) fn static_error(&self, site: Site) -> &'static str {
        match site.scope {
            Scope::Keyframes => "E417",
            Scope::Token => "E413",
            Scope::Const if self.role == PackageRole::Mod => "E507",
            _ => "E416",
        }
    }

    fn dot(&mut self, site: Site, env: &Env, dot: &ast::DotEnum, want: Option<Ty>) -> Option<Expr> {
        let member = dot.member()?;
        let member = member.text();
        if let Some(ty) = want
            && self
                .checked
                .types
                .get(ty)
                .is_some_and(|n| n.kind == NominalTypeKind::Enum)
        {
            return self.enum_value(
                site,
                env,
                dot.syntax(),
                ty,
                member,
                dot.arguments().collect(),
            );
        }
        if let Some(index) = PSEUDO_STATES.iter().position(|&state| state == member)
            && (site.pseudo || want == Some(TY_BOOL_ID))
        {
            if !site.pseudo {
                self.error(
                    site,
                    dot.syntax(),
                    "E211",
                    "pseudo-state predicates require a when condition",
                );
            }
            return Some(load(TY_BOOL_ID, OP_LOAD_PSEUDO_STATE, 1 << index, 0));
        }
        if want == Some(TY_TRACK_SIZE_ID) {
            if member == "fit" && dot.arguments().next().is_none() {
                return Some(constant(TY_TRACK_SIZE_ID, length_bits(1, 0.0)));
            }
            self.error(
                site,
                dot.syntax(),
                "E205",
                "the only TrackSize keyword is `.fit`",
            );
            return None;
        }
        if let Some(ty @ TY_SIZE_SPEC_ID) = want {
            return Some(constant(
                ty,
                match member {
                    "fit" => length_bits(1, 0.0),
                    "fill" => length_bits(SIZE_TAG_FR, 1.0),
                    "auto" => 0,
                    "split_lead" => length_bits(7, 0.0),
                    "unbounded" => length_bits(8, 0.0),
                    _ => {
                        self.error(site, dot.syntax(), "E205", "unknown sizing keyword");
                        return None;
                    }
                },
            ));
        }
        let args = dot
            .arguments()
            .filter_map(|a| a.value())
            .map(|a| self.expr(site, env, a, None))
            .collect::<Option<Vec<_>>>()?;
        if args.is_empty() {
            Some(constant(TY_U64_ID, blake3_64(member.as_bytes())))
        } else {
            let mut values = vec![constant(TY_U64_ID, blake3_64(member.as_bytes()))];
            values.extend(args);
            self.composite(site, dot.syntax(), NominalTypeKind::Tuple, values)
        }
    }

    pub(super) fn is_any_nullable(&self, ty: Ty) -> bool {
        optional(ty) || self.checked.types.secret_inner(ty).is_some_and(optional)
    }

    fn format(&mut self, site: Site, env: &Env, format: &ast::FmtString) -> Option<Expr> {
        let mut parts = Vec::new();
        let mut secret = false;
        for part in format.parts() {
            let (value, precision) = match part {
                ast::FmtPart::Text(t) => (string_expr(t.text().to_owned()), None),
                ast::FmtPart::Escape(t) => (
                    string_expr(match t.text() {
                        "{{" => "{".to_owned(),
                        "}}" => "}".to_owned(),
                        text => fret_syntax::decode_cooked_string_body(text)?,
                    }),
                    None,
                ),
                ast::FmtPart::Interpolation(i) => {
                    let value = self.expr(site, env, i.expression()?, None)?;
                    let inner = self
                        .checked
                        .types
                        .secret_inner(value.ty)
                        .unwrap_or(value.ty);
                    let precision = i.precision();
                    if optional(value.ty)
                        || !matches!(
                            inner,
                            TY_STRING_ID
                                | TY_INT_ID
                                | TY_U64_ID
                                | TY_NUMBER_ID
                                | TY_RATIO_ID
                                | TY_BOOL_ID
                        )
                        || precision.is_some() && !matches!(inner, TY_NUMBER_ID | TY_RATIO_ID)
                    {
                        self.error(site, i.syntax(), "E210", "format requires a non-null scalar, with precision only on Number or Ratio");
                        return None;
                    }
                    (value, precision)
                }
            };
            secret |= self.checked.types.taint(value.ty) == Taint::OuterSecret;
            parts.push((value, precision));
        }
        if parts.is_empty() {
            return Some(string_expr(String::new()));
        }
        let ty = if secret {
            let result = self.checked.types.secret(TY_STRING_ID);
            self.type_result(result, site, format.syntax())?
        } else {
            TY_STRING_ID
        };
        Some(Expr {
            ty,
            kind: ExprKind::Format(parts),
        })
    }

    fn call(
        &mut self,
        site: Site,
        env: &Env,
        call: &ast::CallExpr,
        want: Option<Ty>,
    ) -> Option<Expr> {
        let name_syntax = call.name()?;
        let n = name(&name_syntax);
        let syntax = call.syntax();
        let args: Vec<_> = call.arguments().collect();
        if n == "is_provided" {
            let value = args.first()?.value()?;
            let channel = bare_name(&value)
                .and_then(|n| env.locals.get(&n))
                .and_then(|local| local.channel);
            let Some(id) = channel else {
                self.error(
                    site,
                    syntax,
                    "E407",
                    "is_provided requires an inout or consume channel",
                );
                return None;
            };
            return Some(load(TY_BOOL_ID, OP_IS_PROVIDED, id, 0));
        }
        if n == "secret" {
            let value = self.expr(site, env, args.first()?.value()?, None)?;
            if self.checked.types.taint(value.ty) == Taint::OuterSecret {
                self.lint(
                    site,
                    syntax,
                    "redundant_secret_wrap",
                    "the value is already outer-secret",
                );
                return Some(value);
            }
            let result = self.checked.types.lift(value.ty);
            let ty = self.type_result(result, site, syntax)?;
            return self.assign(site, syntax, value, ty);
        }
        if n == "t" {
            return self.localization(site, env, syntax, &args);
        }
        if n == "span" {
            return self.span_call(site, env, syntax, args);
        }
        if n == "rich" {
            return self.rich_call(site, env, syntax, &args);
        }
        if n == "input_prompt" {
            if !site.host_allowed() {
                self.error(
                    site,
                    syntax,
                    self.static_error(site),
                    "input_prompt reads host input state",
                );
                return None;
            }
            if !(1..=2).contains(&args.len()) {
                self.error(
                    site,
                    syntax,
                    "E205",
                    "input_prompt requires an action and optionally an input seat",
                );
                return None;
            }
            let action = args.first().and_then(ast::Arg::value)?;
            let key = if let ast::Expr::Name(reference) = action
                && let Some(action) = reference.name()
                && let Some(symbol) = self.program.resolve(site.module, &name(&action))
                && let Some(decl) = ast::Action::cast(symbol.node.clone())
            {
                decl.host_name()
                    .and_then(string)
                    .unwrap_or_else(|| decl_name(decl.syntax()))
            } else {
                self.error(
                    site,
                    syntax,
                    "E205",
                    "input_prompt requires a declared action",
                );
                return None;
            };
            let mut values = vec![Expr {
                ty: TY_STRING_ID,
                kind: ExprKind::Constant(Constant::String(key)),
            }];
            if let Some(seat) = args.get(1).and_then(ast::Arg::value) {
                let ast::Expr::DotEnum(role) = seat else {
                    self.error(
                        site,
                        seat.syntax(),
                        "E205",
                        "input_prompt requires a named seat role",
                    );
                    return None;
                };
                if role.arguments().next().is_some() {
                    self.error(
                        site,
                        role.syntax(),
                        "E205",
                        "input_prompt requires a named seat role",
                    );
                    return None;
                }
                values.push(string_expr(role.member()?.text().to_owned()));
            }
            let request = self.composite(site, syntax, NominalTypeKind::Tuple, values)?;
            return Some(apply(
                TY_RICH_TEXT_ID,
                OP_LOAD_I18N,
                resources::INPUT_PROMPT_ID,
                vec![request],
            ));
        }
        if n == "asset"
            && let Some(expr) = args.first().and_then(ast::Arg::value)
        {
            let ty = want.unwrap_or(TY_ASSET_IMAGE_ID);
            return self.expr(site, env, expr, Some(ty));
        }
        if let Some(symbol) = self.program.resolve(site.module, &n) {
            let (module, node) = (symbol.module, symbol.node.clone());
            if let Some(decl) = ast::FnDecl::cast(node.clone()) {
                return self.function(site, env, call, module, &decl);
            }
            if let Some(decl) = ast::Skin::cast(node) {
                let id = self.skin_id(site, syntax, module, decl.syntax())?;
                let arguments = self.skin_arguments(site, env, syntax, (module, &decl), args)?;
                let id = constant(TY_U64_ID, u64::from(id));
                if arguments.is_empty() {
                    return Some(id);
                }
                // Keep the declaration indices so omitted defaults and reordered names
                // select the same mixed-radix parameters in the skin LUT.
                let mut values = vec![id];
                let mut types = vec![TY_U64_ID];
                for (index, _, ty, value) in arguments {
                    values.extend([constant(TY_U64_ID, u64::from(index)), value]);
                    types.extend([TY_U64_ID, ty]);
                }
                let ty = self.checked.types.anonymous(
                    NominalTypeKind::Struct,
                    types
                        .into_iter()
                        .enumerate()
                        .map(|(i, ty)| (i.to_string(), ty))
                        .collect(),
                );
                let ty = self.type_result(ty, site, syntax)?;
                return self.slotted(site, syntax, ty, values);
            }
        }
        if let Some((owner, member)) = n.rsplit_once("::")
            && let Ok(ty) =
                self.checked
                    .types
                    .named(self.program, site.module, owner, &[], &env.subst)
            && self
                .checked
                .types
                .get(ty)
                .is_some_and(|t| t.kind == NominalTypeKind::Enum)
        {
            return self.enum_value(site, env, syntax, ty, member, args);
        }
        self.prelude(site, env, syntax, &n, args, want)
    }

    pub(super) fn skin_arguments(
        &mut self,
        site: Site,
        env: &Env,
        node: &SyntaxNode,
        (module, skin): (usize, &ast::Skin),
        args: impl IntoIterator<Item = ast::Arg>,
    ) -> Option<Vec<(u16, ast::Arg, Ty, Expr)>> {
        let parameters: Vec<_> = skin.parameters().collect();
        let mut bound = BTreeMap::new();
        for (position, arg) in args.into_iter().enumerate() {
            let index = if let Some(label) = arg.key().map(|k| key(&k)) {
                parameters.iter().position(|parameter| {
                    parameter
                        .name()
                        .is_some_and(|parameter| name(&parameter) == label)
                })
            } else {
                Some(position)
            };
            let Some((index, parameter)) =
                index.and_then(|index| Some((u16::try_from(index).ok()?, parameters.get(index)?)))
            else {
                self.error(site, arg.syntax(), "E416", "unknown skin parameter");
                return None;
            };
            if bound.contains_key(&index) {
                self.error(site, arg.syntax(), "E416", "duplicate skin argument");
                return None;
            }
            let ty = self.ty(
                Site { module, ..site },
                &parameter.type_expr()?,
                &Env::default(),
            )?;
            let value =
                self.contextual_expr(site, env, arg.value()?, Some(ExprHint::Type(base(ty))))?;
            if !self.public(site, arg.syntax(), &value, "a skin selector", true) {
                return None;
            }
            let value = self.skin_argument(site, arg.syntax(), value, ty)?;
            bound.insert(index, (arg, ty, value));
        }
        for (index, parameter) in parameters.iter().enumerate() {
            if parameter.default_value().is_none()
                && !bound.contains_key(&u16::try_from(index).ok()?)
            {
                let parameter = parameter
                    .name()
                    .map_or_else(String::new, |value| name(&value));
                self.error(
                    site,
                    node,
                    "E416",
                    format!("missing skin argument `{parameter}`"),
                );
                return None;
            }
        }
        Some(
            bound
                .into_iter()
                .map(|(index, (arg, ty, value))| (index, arg, ty, value))
                .collect(),
        )
    }

    fn skin_argument(
        &mut self,
        site: Site,
        node: &SyntaxNode,
        value: Expr,
        slot: Ty,
    ) -> Option<Expr> {
        // A skin reads only the discriminant. Compatible public enum domains
        // from the App and its library are normalized to the Skin's exact type.
        let domain = self
            .checked
            .types
            .get(value.ty)
            .zip(self.checked.types.get(slot))
            .filter(|(source, target)| {
                source.kind == NominalTypeKind::Enum
                    && target.kind == NominalTypeKind::Enum
                    && source.units.len() == source.members.len()
                    && source.members == target.members
                    && source
                        .name
                        .rsplit_once("::")
                        .zip(target.name.rsplit_once("::"))
                        .is_some_and(|((src_pkg, src_name), (dst_pkg, dst_name))| {
                            src_pkg != dst_pkg && src_name == dst_name
                        })
            })
            .map(|(_, target)| target.members.len());
        if let Some(len) = domain
            && (!optional(value.ty) || optional(slot))
        {
            let slot_base = base(slot);
            let source = if optional(value.ty) {
                unary(base(value.ty), OP_UNWRAP_OPT, 0, value.clone())
            } else {
                value.clone()
            };
            let enum_value = |variant| Expr {
                ty: slot_base,
                kind: ExprKind::Enum {
                    variant,
                    payload: None,
                },
            };
            let last = u16::try_from(len.checked_sub(1)?).ok()?;
            let mut remapped = enum_value(last);
            for variant in (0..last).rev() {
                let select = unary(TY_BOOL_ID, OP_IS_VARIANT, variant, source.clone());
                remapped = branch(slot_base, select, enum_value(variant), remapped);
            }
            if optional(value.ty) {
                let absent = unary(TY_BOOL_ID, OP_IS_NULL, 0, value);
                return Some(branch(slot, absent, constant(TY_NULL_LITERAL, 0), remapped));
            }
            return Some(remapped);
        }
        self.assign(site, node, value, slot)
    }

    fn function(
        &mut self,
        site: Site,
        caller: &Env,
        call: &ast::CallExpr,
        module: usize,
        decl: &ast::FnDecl,
    ) -> Option<Expr> {
        let id = (module, decl.syntax().range().start);
        if self.active_values.len() >= 128 || !self.active_values.insert(id) {
            self.error(site, call.syntax(), "E216", "cyclic function call");
            return None;
        }
        let result = self.function_body(site, caller, call, module, decl);
        self.active_values.remove(&id);
        result
    }

    fn function_body(
        &mut self,
        site: Site,
        caller: &Env,
        call: &ast::CallExpr,
        module: usize,
        decl: &ast::FnDecl,
    ) -> Option<Expr> {
        let params = decl.parameters()?.parameters().collect::<Vec<_>>();
        let args: Vec<_> = call.arguments().collect();
        if args.len() != params.len() {
            self.error(
                site,
                call.syntax(),
                "E205",
                "function argument count mismatch",
            );
            return None;
        }
        let scope = if site.static_only() {
            site.scope
        } else {
            Scope::Function
        };
        let inner = Site {
            module,
            scope,
            ..site
        };
        let mut env = Env::default();
        let keys = decl
            .type_params()
            .map(|p| p.names().map(|t| t.text().to_owned()).collect::<Vec<_>>())
            .unwrap_or_default();
        env.subst = self.explicit_type_arguments(site, caller, &call.name()?, &keys)?;
        for (param, arg) in params.iter().zip(args) {
            let ty = param.type_expr()?;
            let ast = arg.value()?;
            let n = param.binder()?.identifier()?.text().to_owned();
            let value = if let Some(pattern) =
                InferencePattern::new(self.program, module, &ty, &keys, &env.subst)
            {
                let value = self.expr(site, caller, ast, None)?;
                pattern.infer(&self.checked.types, value.ty, &mut env.subst);
                let expected = self.ty(inner, &ty, &env)?;
                self.assign(site, arg.syntax(), value, expected)?
            } else {
                let expected = self.ty(inner, &ty, &env)?;
                self.expr(site, caller, ast, Some(expected))?
            };
            let value = self.constrain_value(site, arg.syntax(), module, Some(ty), value)?;
            env.bind(n, value);
        }
        if keys.iter().any(|key| !env.subst.contains_key(key)) {
            self.error(
                site,
                call.syntax(),
                "E201",
                "cannot infer function type arguments",
            );
            return None;
        }
        let ty = decl.return_type()?;
        let expected = Some(self.ty(inner, &ty, &env)?);
        let value = if let Some(body) = decl.pure_block() {
            self.pure_block(inner, &env, &body, expected)
        } else {
            self.expr(inner, &env, decl.expression()?, expected)
        }?;
        self.constrain_value(inner, decl.syntax(), module, Some(ty), value)
    }
}

impl<'a> StaticValues<'a> {
    fn contains_percent_length(&self, value: &'a Expr) -> bool {
        let mut pending = vec![value];
        let mut visited = BTreeSet::new();
        while let Some(input) = pending.pop() {
            for value in self.origins(input).flatten() {
                if base(value.ty) != TY_LENGTH_ID || !visited.insert(std::ptr::from_ref(value)) {
                    continue;
                }
                match &value.kind {
                    ExprKind::Constant(Constant::Bits(bits))
                        if length_parts(*bits).0 == LENGTH_PERCENT =>
                    {
                        return true;
                    }
                    ExprKind::Apply {
                        opcode: OP_PURE_ARITH,
                        mode: ARITH_PCT,
                        ..
                    } => return true,
                    ExprKind::Unary { value, .. } => pending.push(value),
                    ExprKind::Binary { left, right, .. } => {
                        pending.extend([left.as_ref(), right.as_ref()])
                    }
                    ExprKind::Apply { args, .. } => pending.extend(args),
                    _ => {}
                }
            }
        }
        false
    }
}

fn continues_optional_chain(expr: &ast::Expr) -> bool {
    let mut expr = expr.clone();
    loop {
        let (optional, receiver) = match expr {
            ast::Expr::Field(field) => (field.is_optional(), field.receiver()),
            ast::Expr::Index(index) => (index.is_optional(), index.receiver()),
            _ => return false,
        };
        if optional {
            return true;
        }
        let Some(next) = receiver else {
            return false;
        };
        expr = next;
    }
}

fn literal_percent(expr: &ast::Expr) -> bool {
    matches!(expr, ast::Expr::Literal(lit) if lit.value().is_some_and(|t| t.text().ends_with('%')))
}

fn literal_length(expr: &ast::Expr) -> bool {
    matches!(expr, ast::Expr::Literal(lit) if lit.value().and_then(|t| numeric(t.text()).map(|(_, u)| matches!(u, "dp" | "px" | "rem" | "vw" | "vh" | "vmin" | "vmax"))).unwrap_or(false))
}

pub(super) fn bare_name(ast: &ast::Expr) -> Option<String> {
    match ast {
        ast::Expr::Name(n) => n.name().map(|n| name(&n)),
        ast::Expr::Group(g) => bare_name(&g.expression()?),
        _ => None,
    }
}

pub(super) fn narrowed(env: &Env, ast: &ast::Expr, when_true: bool) -> Env {
    let mut env = env.clone();
    let (yes, no) = channel_facts(ast);
    env.provided
        .extend(if when_true { yes } else { no }.into_iter().flatten());
    env
}

type Present = Option<BTreeSet<String>>;

fn channel_facts(ast: &ast::Expr) -> (Present, Present) {
    let no_facts = || Some(BTreeSet::new());
    let both = |left: &Present, right: &Present| -> Present {
        Some(left.as_ref()?.union(right.as_ref()?).cloned().collect())
    };
    let either = |left: Present, right: Present| -> Present {
        match (left, right) {
            (Some(a), Some(b)) => Some(a.intersection(&b).cloned().collect()),
            (a, b) => a.or(b),
        }
    };
    match ast {
        ast::Expr::Group(g) => {
            if let Some(e) = g.expression() {
                return channel_facts(&e);
            }
        }
        ast::Expr::Prefix(p) if p.operator().is_some_and(|op| op.kind() == K::Bang) => {
            if let Some(e) = p.operand() {
                let (yes, no) = channel_facts(&e);
                return (no, yes);
            }
        }
        ast::Expr::Call(c) if c.name().is_some_and(|n| name(&n) == "is_provided") => {
            if let Some(n) = c
                .arguments()
                .next()
                .and_then(|a| a.value())
                .and_then(|v| bare_name(&v))
            {
                return (Some(BTreeSet::from([n])), no_facts());
            }
        }
        ast::Expr::Literal(literal) => match literal.value().as_ref().map(SyntaxToken::text) {
            Some("true") => return (no_facts(), None),
            Some("false") => return (None, no_facts()),
            _ => {}
        },
        ast::Expr::Binary(b)
            if let Some(op) = b.operator().filter(|t| matches!(t.kind(), K::And | K::Or)) =>
        {
            let mut terms = b.operands();
            if let (Some(left), Some(right)) = (terms.next(), terms.next()) {
                let (lt, lf) = channel_facts(&left);
                let (rt, rf) = channel_facts(&right);
                return if op.kind() == K::And {
                    (both(&lt, &rt), either(lf, both(&lt, &rf)))
                } else {
                    (either(lt, both(&lf, &rt)), both(&lf, &rf))
                };
            }
        }
        ast::Expr::Ternary(ternary) => {
            let mut terms = ternary.operands();
            if let (Some(condition), Some(yes), Some(no)) =
                (terms.next(), terms.next(), terms.next())
            {
                let (ct, cf) = channel_facts(&condition);
                let (yt, yf) = channel_facts(&yes);
                let (nt, nf) = channel_facts(&no);
                return (
                    either(both(&ct, &yt), both(&cf, &nt)),
                    either(both(&ct, &yf), both(&cf, &nf)),
                );
            }
        }
        _ => {}
    }
    (no_facts(), no_facts())
}

fn color(raw: &str) -> Option<[u32; 4]> {
    let hex = raw.strip_prefix('#')?;
    let mut rgba = [255u8; 4];
    match hex.len() {
        3 | 4 => {
            for (byte, value) in rgba.iter_mut().zip(hex.chars()) {
                *byte = u8::try_from(value.to_digit(16)?).ok()? * 17;
            }
        }
        6 | 8 => {
            for (byte, value) in rgba.iter_mut().zip(hex.as_bytes().as_chunks::<2>().0) {
                *byte = u8::from_str_radix(std::str::from_utf8(value).ok()?, 16).ok()?;
            }
        }
        _ => return None,
    }
    let [r, g, b, a] = rgba.map(|v| f32::from(v) / 255.0);
    let lin = |c: f32| {
        (if c <= 0.04045 {
            c / 12.92
        } else {
            ((c + 0.055) / 1.055).powf(2.4)
        }) * a
    };
    Some([lin(r), lin(g), lin(b), a].map(f32::to_bits))
}
