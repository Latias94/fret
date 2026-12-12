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

pub(crate) const LENGTH_PERCENT: u32 = 6;
pub(super) const SIZE_TAG_FR: u32 = 2;
const MAX_GRID_TRACKS: usize = 64;

fn node_controller(owner: &SyntaxNode, node: &ast::Node, tag: &str) -> Option<nodes::Controller> {
    let is_root = std::iter::successors(node.syntax().parent(), |parent| parent.parent())
        .take_while(|parent| parent.range() != owner.range())
        .all(|parent| parent.kind() != K::Node);
    if is_root
        && let Some(component) = ast::Component::cast(owner.clone())
        && let Some(nodes::RootController::Native(controller)) =
            nodes::RootController::declared(&component)
    {
        return Some(controller);
    }
    nodes::Controller::for_tag(tag)
}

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
}

impl ExprHint {
    fn ty(self) -> Ty {
        match self {
            Self::Type(ty) => ty,
            Self::ClampOperand => TY_SIZE_SPEC_ID,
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

    fn field_expr(&mut self, site: Site, env: &Env, field: &ast::PostfixField) -> Option<Expr> {
        let ast = field.receiver()?;
        let member = field.member()?;
        if let ast::Expr::Handle(handle) = &ast {
            return self.output_read(site, env, field, handle.name()?.text(), member.text());
        }
        if matches!(&ast, ast::Expr::Name(n) if n.name().is_some_and(|n| name(&n) == "container")) {
            if !site.host_allowed() {
                self.error(
                    site,
                    field.syntax(),
                    self.static_error(site),
                    "container queries require a live node",
                );
                return None;
            }
            return match member.text() {
                "w" => Some(load(TY_LENGTH_ID, OP_LOAD_CONTAINER, 0, 0)),
                "h" => Some(load(TY_LENGTH_ID, OP_LOAD_CONTAINER, 1, 0)),
                _ => {
                    self.error(site, field.syntax(), "E202", "unknown container field");
                    None
                }
            };
        }
        let inherited_optional = continues_optional_chain(&ast);
        let mut value = self.expr(site, env, ast, None)?;
        let mut is_optional =
            field.is_optional() || (inherited_optional && self.is_any_nullable(value.ty));
        for member in member.text().split('.') {
            value = self.project(site, field.syntax(), value, member, is_optional)?;
            is_optional &= self.is_any_nullable(value.ty);
        }
        Some(value)
    }

    fn output_read(
        &mut self,
        site: Site,
        env: &Env,
        field: &ast::PostfixField,
        handle: &str,
        member: &str,
    ) -> Option<Expr> {
        let owner = self.checked.owners.get(usize::from(site.owner))?;
        let origin = field.syntax().range().start;
        let mut scopes = std::iter::successors(field.syntax().parent(), |node| node.parent());
        let candidates = owner
            .node
            .descendants()
            .filter_map(ast::Node::cast)
            .filter(|node| {
                node.reference()
                    .and_then(|r| r.name())
                    .is_some_and(|n| n.text() == handle)
            })
            .collect::<Vec<_>>();
        let Some(node) = scopes.find_map(|scope| {
            let range = scope.range();
            candidates
                .iter()
                .find(|node| {
                    let mut parents =
                        std::iter::successors(node.syntax().parent(), |node| node.parent());
                    let visible = parents.all(|parent| {
                        let area = parent.range();
                        !matches!(parent.kind(), K::ForNode | K::FillSlot)
                            || (area.start <= origin && origin < area.end)
                    });
                    let node_range = node.syntax().range();
                    visible && range.start <= node_range.start && node_range.end <= range.end
                })
                .cloned()
        }) else {
            self.error(
                site,
                field.syntax(),
                "E202",
                format!("unknown output handle `&{handle}`"),
            );
            return None;
        };
        let path = node.name()?;
        let tag = name(&path);
        let target = self
            .program
            .resolve(site.module, &tag)
            .and_then(|symbol| Some((symbol.module, ast::Component::cast(symbol.node.clone())?)));
        let start = node.syntax().range().start;
        let ty = if let Some((module, callee)) = target {
            let Some(out) = callee
                .items()
                .filter_map(|item| ast::Out::cast(item.syntax().clone()))
                .find(|out| out.name().is_some_and(|n| name(&n) == member))
            else {
                self.error(
                    site,
                    field.syntax(),
                    "E202",
                    format!("unknown output `{member}` on `&{handle}`"),
                );
                return None;
            };
            let generics = callee
                .type_params()
                .map(|params| {
                    params
                        .names()
                        .map(|id| id.text().to_owned())
                        .collect::<Vec<_>>()
                })
                .unwrap_or_default();
            let subst = self
                .checked
                .component_calls
                .get(&(site.owner, start))
                .and_then(|id| {
                    let (_, _, args, _, _) =
                        self.components.iter().find(|(_, owner)| *owner == id)?.0;
                    Some(generics.iter().cloned().zip(args.iter().copied()).collect())
                })
                .map_or_else(
                    || self.explicit_type_arguments(site, env, &path, &generics),
                    Some,
                )?;
            self.ty(
                Site { module, ..site },
                &out.type_expr()?,
                &Env {
                    subst,
                    ..Env::default()
                },
            )?
        } else if let Some(ty) = node_controller(&owner.node, &node, &tag)
            .and_then(|controller| controller.output_type(member))
        {
            ty
        } else {
            self.error(
                site,
                field.syntax(),
                "E202",
                format!("unknown output `{member}` on `&{handle}`"),
            );
            return None;
        };
        if !optional(ty)
            && std::iter::successors(node.syntax().parent(), |node| node.parent())
                .filter(|node| matches!(node.kind(), K::Body | K::NodeArm | K::ElseNode))
                .any(|node| {
                    let range = node.range();
                    origin < range.start || origin >= range.end
                })
        {
            self.error(
                site,
                field.syntax(),
                "E205",
                "conditionally absent output must be nullable",
            );
            return None;
        }
        let key = (site.owner, start);
        let previous = self
            .checked
            .output_reads
            .get(&key)
            .and_then(|ports| ports.get(member))
            .copied();
        let slot = if let Some(slot) = previous {
            slot.slot
        } else {
            let slot = self.alloc_slot(site, field.syntax(), OP_LOAD_PARAM)?;
            self.checked
                .output_reads
                .entry(key)
                .or_default()
                .insert(member.to_owned(), OutputRead { slot, ty });
            slot
        };
        Some(load(ty, OP_LOAD_PARAM, slot, 0))
    }

    pub(super) fn project(
        &mut self,
        site: Site,
        node: &SyntaxNode,
        receiver: Expr,
        member: &str,
        safe: bool,
    ) -> Option<Expr> {
        let secret = self.checked.types.secret_inner(receiver.ty);
        let inner = secret.unwrap_or(receiver.ty);
        let receiver_nullable = optional(receiver.ty) || optional(inner);
        if receiver_nullable && !safe {
            self.error(
                site,
                node,
                "E205",
                "nullable receiver requires optional projection",
            );
            return None;
        }
        if !receiver_nullable && safe {
            self.lint(
                site,
                node,
                "redundant_coalesce_or_opt_chain",
                "receiver cannot be null",
            );
        }
        let Some((index, child)) = self.checked.types.field(inner, member) else {
            self.error(site, node, "E202", format!("unknown field `{member}`"));
            return None;
        };
        let child = if optional(inner) {
            nullable(child)
        } else {
            child
        };
        let ty = if secret.is_some() {
            let result = self.checked.types.lift(child);
            self.type_result(result, site, node)?
        } else {
            child
        };
        let ty = if optional(receiver.ty) {
            nullable(ty)
        } else {
            ty
        };
        Some(Expr {
            ty,
            kind: ExprKind::Field {
                receiver: Box::new(receiver),
                index,
                optional: safe && receiver_nullable,
            },
        })
    }

    fn index_expr(&mut self, site: Site, env: &Env, index: &ast::PostfixIndex) -> Option<Expr> {
        let receiver = index.receiver()?;
        let chained = continues_optional_chain(&receiver);
        let list = self.expr(site, env, receiver, None)?;
        let index_value = self.expr(site, env, index.index()?, None)?;
        if !self.public(site, index.syntax(), &list, "a list index operation", false)
            || !self.public(site, index.syntax(), &index_value, "a list index", true)
        {
            return None;
        }
        let Some(elem) = self.checked.types.list_elem(list.ty) else {
            self.error(site, index.syntax(), "E205", "indexing requires a list");
            return None;
        };
        if optional(list.ty) && !index.is_optional() && !chained {
            self.error(
                site,
                index.syntax(),
                "E205",
                "nullable list requires optional indexing",
            );
            return None;
        }
        if !matches!(index_value.ty, TY_INT_ID | TY_U64_ID) {
            self.error(
                site,
                index.syntax(),
                "E205",
                "list index must be Int or u64",
            );
            return None;
        }
        let optional = optional(list.ty);
        if index.is_optional() && !optional {
            self.lint(
                site,
                index.syntax(),
                "redundant_coalesce_or_opt_chain",
                "list cannot be null",
            );
        }
        let ty = if optional { nullable(elem) } else { elem };
        Some(Expr {
            ty,
            kind: ExprKind::Index {
                receiver: Box::new(list),
                index: Box::new(index_value),
                optional,
            },
        })
    }

    pub(super) fn is_any_nullable(&self, ty: Ty) -> bool {
        optional(ty) || self.checked.types.secret_inner(ty).is_some_and(optional)
    }

    fn prefix(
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

    fn binary_expr(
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

    pub(super) fn merge(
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

    fn merge_contextual(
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

    pub(super) fn composite(
        &mut self,
        site: Site,
        node: &SyntaxNode,
        kind: NominalTypeKind,
        values: Vec<Expr>,
    ) -> Option<Expr> {
        let result = self.checked.types.anonymous(
            kind,
            values
                .iter()
                .enumerate()
                .map(|(i, value)| (i.to_string(), value.ty))
                .collect(),
        );
        let ty = self.type_result(result, site, node)?;
        self.slotted(site, node, ty, values)
    }

    pub(super) fn slotted(
        &mut self,
        site: Site,
        node: &SyntaxNode,
        ty: Ty,
        values: Vec<Expr>,
    ) -> Option<Expr> {
        let slots = values
            .into_iter()
            .enumerate()
            .map(|(i, value)| Some((u16::try_from(i).ok()?, value)))
            .collect::<Option<Vec<_>>>();
        let Some(slots) = slots else {
            self.error(site, node, "W603", "too many composite slots");
            return None;
        };
        Some(Expr {
            ty,
            kind: ExprKind::Composite { slots },
        })
    }

    fn list(
        &mut self,
        site: Site,
        env: &Env,
        list: &ast::ListExpr,
        want: Option<Ty>,
    ) -> Option<Expr> {
        let mut elem = want.and_then(|ty| self.checked.types.list_elem(ty));
        let mut values = Vec::new();
        let single = list.items().count() == 1;
        for item in list.items() {
            match item {
                ast::ListItem::Spread(spread) => {
                    let value = self.expr(site, env, spread.value()?, None)?;
                    if !self.public(site, spread.syntax(), &value, "a list spread", false) {
                        return None;
                    }
                    let Some(spread_elem) = self
                        .checked
                        .types
                        .list_elem(value.ty)
                        .filter(|_| !optional(value.ty))
                    else {
                        self.error(
                            site,
                            spread.syntax(),
                            "E205",
                            "a list spread requires a non-null list",
                        );
                        return None;
                    };
                    if single {
                        return Some(value);
                    }
                    if let ExprKind::Composite { slots } = value.kind {
                        elem = elem.or(Some(spread_elem));
                        if elem != Some(spread_elem) {
                            self.error(
                                site,
                                spread.syntax(),
                                "E205",
                                "a list spread must have the same element type as its destination",
                            );
                            return None;
                        }
                        values.extend(slots.into_iter().map(|(_, expr)| expr));
                    } else {
                        self.error(
                            site,
                            spread.syntax(),
                            "E205",
                            "dynamic list spread cannot be materialized into a value slot",
                        );
                        return None;
                    }
                }
                ast::ListItem::Value(expr) => {
                    let value = self.expr(site, env, expr, elem)?;
                    elem = elem.or(Some(value.ty));
                    values.push(value);
                }
            }
        }
        let Some(elem) = elem else {
            self.error(
                site,
                list.syntax(),
                "E205",
                "empty list requires an expected element type",
            );
            return None;
        };
        if elem == TY_NULL_LITERAL {
            self.error(
                site,
                list.syntax(),
                "E205",
                "list of null requires an expected element type",
            );
            return None;
        }
        let result = self.checked.types.list(elem);
        let ty = self.type_result(result, site, list.syntax())?;
        let analysis = self.static_values();
        if elem == TY_TRACK_SIZE_ID
            && !(1..=MAX_GRID_TRACKS).contains(
                &values
                    .iter()
                    .map(|value| analysis.track_repeat_count(value))
                    .sum::<usize>(),
            )
        {
            self.error(
                site,
                list.syntax(),
                "E309",
                "grid track list must expand to 1..=64 tracks",
            );
            return None;
        }
        self.slotted(site, list.syntax(), ty, values)
    }

    pub(super) fn record(
        &mut self,
        site: Site,
        env: &Env,
        record: &ast::RecordExpr,
        want: Option<Ty>,
        public_fields: bool,
    ) -> Option<Expr> {
        let members = want
            .and_then(|ty| self.checked.types.get(ty))
            .filter(|n| n.kind == NominalTypeKind::Struct)
            .map(|n| n.members.clone());
        let mut fields = BTreeMap::new();
        for entry in record.items() {
            match entry {
                ast::RecordEntry::Field(field) => {
                    let name = key(&field.key()?);
                    let hint = members
                        .as_ref()
                        .and_then(|members| members.iter().find(|f| f.0 == name).map(|f| f.1));
                    let ast = field.value()?;
                    let value = if public_fields {
                        self.property_expr(site, env, &name, ast, hint, true)?
                    } else {
                        self.expr(site, env, ast, hint)?
                    };
                    if fields.insert(name, value).is_some() {
                        self.error(site, field.syntax(), "E205", "duplicate record field");
                    }
                }
                ast::RecordEntry::Spread(spread) => {
                    let value = self.expr(site, env, spread.value()?, None)?;
                    if !self.public(site, spread.syntax(), &value, "a record spread", false) {
                        return None;
                    }
                    let nominal = self
                        .checked
                        .types
                        .get(base(value.ty))
                        .filter(|ty| ty.kind == NominalTypeKind::Struct);
                    let Some(nominal) = nominal.filter(|_| !optional(value.ty)) else {
                        self.error(
                            site,
                            spread.syntax(),
                            "E205",
                            "record spread requires a non-null struct",
                        );
                        return None;
                    };
                    for i in 0..nominal.members.len() {
                        let (n, ty) = nominal.members.get(i)?.clone();
                        fields.insert(
                            n,
                            Expr {
                                ty,
                                kind: ExprKind::Field {
                                    receiver: Box::new(value.clone()),
                                    index: u16::try_from(i).ok()?,
                                    optional: false,
                                },
                            },
                        );
                    }
                }
            }
        }
        self.finish_record(site, record.syntax(), want, members, fields)
    }

    fn finish_record(
        &mut self,
        site: Site,
        node: &SyntaxNode,
        want: Option<Ty>,
        members: Option<Vec<(String, Ty)>>,
        mut fields: BTreeMap<String, Expr>,
    ) -> Option<Expr> {
        if let (Some(ty), Some(members)) = (want, members) {
            let mut slots = Vec::new();
            let text_style = self.checked.types.text_style().ok() == Some(ty);
            for (i, (name, field_ty)) in members.into_iter().enumerate() {
                if let Some(value) = fields.remove(&name) {
                    let value = self.assign(site, node, value, field_ty)?;
                    slots.push((u16::try_from(i).ok()?, value));
                } else if !text_style {
                    // A defaulted struct field is evaluated at its declaration site.
                    if let Some(default) = self.field_default(site, ty, &name, field_ty) {
                        slots.push((u16::try_from(i).ok()?, default));
                    } else {
                        self.error(site, node, "E205", format!("missing field `{name}`"));
                        return None;
                    }
                }
            }
            if let Some((name, _)) = fields.first_key_value() {
                self.error(site, node, "E205", format!("unknown field `{name}`"));
                return None;
            }
            return Some(Expr {
                ty,
                kind: ExprKind::Composite { slots },
            });
        }
        let result = self.checked.types.anonymous(
            NominalTypeKind::Struct,
            fields.iter().map(|(n, v)| (n.clone(), v.ty)).collect(),
        );
        let ty = self.type_result(result, site, node)?;
        self.slotted(site, node, ty, fields.into_values().collect())
    }

    fn field_default(&mut self, site: Site, ty: Ty, field: &str, expected: Ty) -> Option<Expr> {
        let nominal = self.checked.types.get(ty)?;
        let (module, _) = nominal.origin?;
        let n = nominal.name.rsplit("::").next()?;
        let decl = self.program.resolve(module, n)?.node.clone();
        let default = ast::Struct::cast(decl)?
            .fields()
            .find(|f| f.key().is_some_and(|k| key(&k) == field))?
            .default_value()?;
        self.expr(
            Site {
                module,
                scope: Scope::Const,
                ..site
            },
            &Env::default(),
            default,
            Some(expected),
        )
    }

    fn enum_value(
        &mut self,
        site: Site,
        env: &Env,
        node: &SyntaxNode,
        ty: Ty,
        member: &str,
        args: Vec<ast::Arg>,
    ) -> Option<Expr> {
        let Some((variant, payload)) = self.checked.types.variant(ty, member) else {
            self.error(
                site,
                node,
                "E205",
                format!("unknown enum variant `{member}`"),
            );
            return None;
        };
        let payload = match (payload, args.as_slice()) {
            (None, []) => None,
            (Some(t), [arg]) if arg.key().is_none() => {
                Some(Box::new(self.expr(site, env, arg.value()?, Some(t))?))
            }
            (Some(t), _) => {
                let nominal = self.checked.types.get(t).map(|n| n.members.clone());
                let mut values = BTreeMap::new();
                for arg in args {
                    let n = key(&arg.key()?);
                    let expected = nominal
                        .as_ref()
                        .and_then(|fields| fields.iter().find(|f| f.0 == n).map(|f| f.1));
                    let v = self.expr(site, env, arg.value()?, expected)?;
                    values.insert(n, v);
                }
                Some(Box::new(self.finish_record(
                    site,
                    node,
                    Some(t),
                    nominal,
                    values,
                )?))
            }
            _ => {
                self.error(
                    site,
                    node,
                    "E205",
                    "enum payload does not match its variant declaration",
                );
                return None;
            }
        };
        Some(Expr {
            ty,
            kind: ExprKind::Enum { variant, payload },
        })
    }

    pub(super) fn property_expr(
        &mut self,
        site: Site,
        env: &Env,
        n: &str,
        ast: ast::Expr,
        hint: Option<Ty>,
        restrict: bool,
    ) -> Option<Expr> {
        let node = ast.syntax().clone();
        let raw_hint = hint;
        let hint = if n == "clip_path" {
            let point = self.checked.types.tuple([TY_LENGTH_ID, TY_LENGTH_ID]);
            let point = self.type_result(point, site, &node)?;
            let polygon = self.checked.types.list(point);
            Some(nullable(self.type_result(polygon, site, &node)?))
        } else if n == "view_box" {
            let rect = self.checked.types.tuple([TY_NUMBER_ID; 4]);
            Some(self.type_result(rect, site, &node)?)
        } else {
            hint.or_else(|| property_type(n))
        };
        // Check the taint of the assembled value as well as its leaves. This
        // includes composite style sinks such as transform and background image.
        let value = match ast {
            ast::Expr::Record(record) => {
                let value = self.record(site, env, &record, hint, restrict)?;
                if let Some(expected) = hint {
                    self.assign(site, &node, value, expected)?
                } else {
                    value
                }
            }
            ast => self.expr(site, env, ast, hint)?,
        };
        if restrict && !self.public(site, &node, &value, n, true) {
            return None;
        }
        let value = if n == "box_shadow" && value.ty != TY_NULL_LITERAL {
            self.box_shadow(site, &node, value)?
        } else {
            value
        };
        if n == "font_family"
            && let Some(family) = text(&value)
        {
            self.font(site, &node, family)?;
        }
        if n == "lang"
            && let Some(locale) = text(&value)
        {
            self.locale(site, &node, locale)?;
        }
        if matches!(n, "aspect_ratio" | "max_lines")
            && unpack_number(&value).is_some_and(|x| x <= 0.0)
        {
            self.error(
                site,
                &node,
                "E205",
                format!("{n} requires a positive number"),
            );
        }
        let integer_range = match n {
            "caret_blink_ms" => Some(0..=i64::from(u32::MAX)),
            "max_length" => Some(0..=i64::MAX),
            _ => None,
        };
        if let Some(range) = integer_range
            && (value.ty & !NULLABLE_TYPE_BIT == TY_INT_ID)
            && scalar(&value).is_some_and(|bits| !range.contains(&(bits as i64)))
        {
            self.error(
                site,
                &node,
                "E205",
                format!("{n} is outside its integer range"),
            );
        }
        let analysis = self.static_values();
        let invalid_placement = matches!(n, "grid_col" | "grid_row" | "col_span" | "row_span")
            && analysis.origins(&value).flatten().any(|value| {
                base(value.ty) == TY_INT_ID
                    && analysis
                        .scalar_origin(value)
                        .is_some_and(|bits| !(1..=MAX_GRID_TRACKS as i64).contains(&(bits as i64)))
            });
        let invalid_keyword = if raw_hint.is_none()
            && let Some(cases) = nodes::builtin_property_keywords(n)
        {
            let strict_dot_enum = matches!(n, "display" | "bg_clip" | "border_style");
            let allows_string = matches!(n, "nine_slice_x" | "nine_slice_y" | "visible_chars_mode");
            let wrong_type = strict_dot_enum && value.ty != TY_U64_ID
                || n == "aria_current"
                    && value.ty != TY_NULL_LITERAL
                    && !matches!(base(value.ty), TY_BOOL_ID | TY_U64_ID);
            let invalid_origin = value.ty != TY_NULL_LITERAL
                && analysis.origins(&value).flatten().any(|origin| {
                    if base(origin.ty) == TY_U64_ID {
                        analysis.scalar_origin(origin).is_some_and(|bits| {
                            !cases.iter().any(|case| bits == blake3_64(case.as_bytes()))
                        })
                    } else if allows_string && base(origin.ty) == TY_STRING_ID {
                        text(origin).is_some_and(|raw| {
                            let normalized = raw.replace('-', "_");
                            !cases.iter().any(|case| *case == normalized)
                        })
                    } else {
                        false
                    }
                });
            (wrong_type || invalid_origin).then_some(cases)
        } else {
            None
        };
        if invalid_placement {
            self.error(site, &node, "E309", format!("`{n}` must be in 1..=64"));
        }
        if let Some(cases) = invalid_keyword {
            let suggestion = std::iter::once(node.clone())
                .chain(node.descendants())
                .filter_map(ast::DotEnum::cast)
                .filter_map(|dot| dot.member())
                .map(|tok| tok.text().to_owned())
                .find(|text| !cases.contains(&text.as_str()))
                .and_then(|bad| closest_keyword(&bad, cases));
            let message = if n == "display" {
                "display expects .auto, .none or .contents".to_owned()
            } else if n == "border_style" {
                "border_style expects .solid or .dashed".to_owned()
            } else if let Some(hint) = suggestion {
                format!("invalid `{n}` value; did you mean `.{hint}`?")
            } else if cases.len() <= 8 {
                let list = cases
                    .iter()
                    .map(|case| format!(".{case}"))
                    .collect::<Vec<_>>()
                    .join(", ");
                format!("`{n}` expects one of {list}")
            } else {
                format!("invalid `{n}` keyword value")
            };
            self.error(site, &node, "E205", message);
        }
        if self.role == PackageRole::Mod {
            let folded = tokens::fold(value.clone());
            self.check_mod_property(site, &node, n, &folded);
            if matches!(
                n,
                "backdrop_blur" | "box_shadow" | "isolation" | "blend_mode"
            ) {
                return Some(folded);
            }
        }
        Some(value)
    }

    fn box_shadow(&mut self, site: Site, node: &SyntaxNode, value: Expr) -> Option<Expr> {
        const FIELDS: [(&str, Ty); 6] = [
            ("blur", TY_LENGTH_ID),
            ("color", TY_COLOR_ID),
            ("inset", TY_BOOL_ID),
            ("offset_x", TY_LENGTH_ID),
            ("offset_y", TY_LENGTH_ID),
            ("spread", TY_LENGTH_ID),
        ];
        let present = if optional(value.ty) {
            unary(base(value.ty), OP_UNWRAP_OPT, 0, value.clone())
        } else {
            value.clone()
        };
        let members = self
            .checked
            .types
            .get(present.ty)
            .filter(|nominal| nominal.kind == NominalTypeKind::Struct)
            .map(|nominal| nominal.members.clone());
        let Some(members) = members else {
            self.error(
                site,
                node,
                "E205",
                "box_shadow expects a shadow record or null",
            );
            return None;
        };
        if let Some((name, _)) = members
            .iter()
            .find(|(name, _)| !FIELDS.iter().any(|(allowed, _)| name == allowed))
        {
            self.error(site, node, "E205", format!("unknown shadow field `{name}`"));
            return None;
        }
        let mut fields = Vec::with_capacity(FIELDS.len());
        for (name, expected) in FIELDS {
            let field = if let Some((index, (_, ty))) = members
                .iter()
                .enumerate()
                .find(|(_, (field, _))| field == name)
            {
                let index = u16::try_from(index).ok()?;
                if let ExprKind::Composite { slots } = &present.kind {
                    slots.iter().find(|(slot, _)| *slot == index)?.1.clone()
                } else {
                    Expr {
                        ty: *ty,
                        kind: ExprKind::Field {
                            receiver: Box::new(present.clone()),
                            index,
                            optional: false,
                        },
                    }
                }
            } else {
                match name {
                    "color" => {
                        self.error(site, node, "E205", "box_shadow requires a color");
                        return None;
                    }
                    "inset" => constant(TY_BOOL_ID, 0),
                    _ => constant(TY_LENGTH_ID, length_bits(LEN_TAG_PX, 0.0)),
                }
            };
            fields.push(self.assign(site, node, field, expected)?);
        }
        let ty = self.checked.types.anonymous(
            NominalTypeKind::Struct,
            FIELDS
                .iter()
                .map(|(name, ty)| ((*name).into(), *ty))
                .collect(),
        );
        let ty = self.type_result(ty, site, node)?;
        let shadow = self.slotted(site, node, ty, fields)?;
        Some(if optional(value.ty) {
            branch(
                nullable(ty),
                unary(TY_BOOL_ID, OP_IS_NULL, 0, value),
                constant(TY_NULL_LITERAL, 0),
                shadow,
            )
        } else {
            shadow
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
            let mut checked = Vec::new();
            let mut keys = std::collections::BTreeSet::new();
            for (i, arg) in args.iter().enumerate() {
                let ast = arg.value()?;
                let k = arg.key().map(|key_node| key(&key_node)).unwrap_or_default();
                if !k.is_empty() && !keys.insert(k.clone()) {
                    self.error(
                        site,
                        arg.syntax(),
                        "E_DUPLICATE_PROP",
                        format!("duplicate span field `{k}`"),
                    );
                    return None;
                }
                checked.push(if i == 0 && (k.is_empty() || k == "text") {
                    self.expr(site, env, ast, None)?
                } else {
                    self.property_expr(site, env, &k, ast, None, true)?
                });
            }
            let first = checked.first()?;
            if self.is_any_nullable(first.ty)
                || self
                    .checked
                    .types
                    .secret_inner(first.ty)
                    .unwrap_or(first.ty)
                    != TY_STRING_ID
            {
                self.error(site, syntax, "E205", "span requires non-null String text");
                return None;
            }
            let ty = if self.checked.types.taint(first.ty) == Taint::Public {
                TY_RICH_SPAN_ID
            } else {
                let result = self.checked.types.secret(TY_RICH_SPAN_ID);
                self.type_result(result, site, syntax)?
            };
            if checked.len() > 2 {
                let style =
                    self.composite(site, syntax, NominalTypeKind::Tuple, checked.split_off(1))?;
                checked.push(style);
            }
            return Some(apply(ty, OP_RICH_SPAN, 0, checked));
        }
        if n == "rich" {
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
            return self.rich_list(site, env, syntax, arg);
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

    fn prelude(
        &mut self,
        site: Site,
        env: &Env,
        syntax: &SyntaxNode,
        n: &str,
        args: Vec<ast::Arg>,
        want: Option<Ty>,
    ) -> Option<Expr> {
        if matches!(n, "fit_content" | "minmax" | "repeat") {
            return self.track_constructor(site, env, syntax, n, &args);
        }
        let hints: &[Ty] = match n {
            "clamp" if matches!(want, Some(TY_LENGTH_ID | TY_SIZE_SPEC_ID)) => {
                &[TY_SIZE_SPEC_ID; 3]
            }
            "ratio" | "fr" | "pct" | "flex_fit" => &[TY_NUMBER_ID],
            "linear_rgba" | "srgba" => &[TY_NUMBER_ID; 4],
            "oklch" => &[TY_NUMBER_ID; 2],
            "with_alpha" => &[TY_COLOR_ID, TY_NUMBER_ID],
            "mix_color" => &[TY_COLOR_ID, TY_COLOR_ID, TY_NUMBER_ID],
            "linear_gradient" => &[TY_ANGLE_ID],
            _ => &[],
        };
        let mut values = Vec::new();
        for (i, arg) in args.iter().enumerate() {
            let ast = arg.value()?;
            let hint = hints.get(i).copied();
            // For scalar polymorphic operators, an expected Number converts
            // public literals immediately and preserves a dynamic Secret input.
            let val = if n.ends_with("gradient") && matches!(ast, ast::Expr::List(_)) {
                let tuple = self.checked.types.tuple([TY_COLOR_ID, TY_RATIO_ID]);
                let ty = self.type_result(tuple, site, syntax)?;
                let list = self.checked.types.list(ty);
                let ty = self.type_result(list, site, syntax)?;
                self.expr(site, env, ast, Some(ty))?
            } else if n.ends_with("gradient") && matches!(ast, ast::Expr::Tuple(_)) {
                let center = self.checked.types.tuple([TY_RATIO_ID, TY_RATIO_ID]);
                let ty = self.type_result(center, site, syntax)?;
                self.expr(site, env, ast, Some(ty))?
            } else if hint == Some(TY_SIZE_SPEC_ID) {
                // Only Size-specific operands (such as `.fit` or `1fr`) need the
                // sizing overload here. A nested all-Length clamp stays Length.
                self.contextual_expr(site, env, ast, Some(ExprHint::ClampOperand))?
            } else if let Some(ty) =
                hint.filter(|_| !matches!(ast, ast::Expr::Literal(_) | ast::Expr::DotEnum(_)))
            {
                let val = self.expr(site, env, ast, None)?;
                if self.checked.types.taint(val.ty) == Taint::Public {
                    self.assign(site, syntax, val, ty)?
                } else {
                    val
                }
            } else {
                self.expr(site, env, ast, hint)?
            };
            values.push(val);
        }
        let first = values.first();
        let inner_first = first.map(|v| self.checked.types.secret_inner(v.ty).unwrap_or(v.ty));
        let tainted = values
            .iter()
            .any(|v| self.checked.types.taint(v.ty) != Taint::Public);
        let (ty, opcode, mode, count) = match n {
            "ratio" => (TY_RATIO_ID, OP_PURE_ARITH, ARITH_RATIO, 1..=1),
            "abs" => (inner_first?, OP_PURE_ARITH, ARITH_ABS, 1..=1),
            "round" => (
                rounded_type(inner_first?),
                OP_PURE_ARITH,
                ARITH_ROUND,
                1..=1,
            ),
            "floor" => (
                rounded_type(inner_first?),
                OP_PURE_ARITH,
                ARITH_FLOOR,
                1..=1,
            ),
            "ceil" => (rounded_type(inner_first?), OP_PURE_ARITH, ARITH_CEIL, 1..=1),
            "min" => (self.clamp_type(&values)?, OP_PURE_ARITH, ARITH_MIN, 2..=2),
            "max" => (self.clamp_type(&values)?, OP_PURE_ARITH, ARITH_MAX, 2..=2),
            "sin" => (TY_NUMBER_ID, OP_PURE_ARITH, ARITH_SIN, 1..=1),
            "cos" => (TY_NUMBER_ID, OP_PURE_ARITH, ARITH_COS, 1..=1),
            "atan2" => (TY_ANGLE_ID, OP_PURE_ARITH, ARITH_ATAN2, 2..=2),
            "lerp" => (
                interpolation_type(inner_first?),
                OP_PURE_ARITH,
                ARITH_LERP,
                3..=3,
            ),
            "inverse_lerp" => (TY_NUMBER_ID, OP_PURE_ARITH, ARITH_INVERSE_LERP, 3..=3),
            "remap" => (
                interpolation_type(
                    values
                        .get(3)
                        .map(|v| self.checked.types.secret_inner(v.ty).unwrap_or(v.ty))?,
                ),
                OP_PURE_ARITH,
                ARITH_REMAP,
                5..=5,
            ),
            "clamp"
                if want == Some(TY_SIZE_SPEC_ID)
                    || values.iter().any(|v| v.ty == TY_SIZE_SPEC_ID) =>
            {
                (TY_SIZE_SPEC_ID, OP_CONSTRUCT_SIZE, 0, 3..=3)
            }
            "clamp" => (self.clamp_type(&values)?, OP_PURE_CLAMP, 0, 3..=3),
            "fr" if want == Some(TY_TRACK_SIZE_ID) => {
                (TY_TRACK_SIZE_ID, OP_CONSTRUCT_SIZE, SIZE_TRACK_FR, 1..=1)
            }
            "fr" => (TY_SIZE_SPEC_ID, OP_CONSTRUCT_SIZE, SIZE_FR, 1..=1),
            "flex_fit" => (TY_SIZE_SPEC_ID, OP_CONSTRUCT_SIZE, SIZE_FLEX_FIT, 1..=1),
            "pct" => (TY_LENGTH_ID, OP_PURE_ARITH, ARITH_PCT, 1..=1),
            "linear_rgba" => (TY_COLOR_ID, OP_PURE_COLOR_OP, COLOR_LINEAR_RGBA, 4..=4),
            "srgba" => (TY_COLOR_ID, OP_PURE_COLOR_OP, COLOR_SRGBA, 4..=4),
            "oklch" => (TY_COLOR_ID, OP_PURE_COLOR_OP, COLOR_OKLCH, 3..=3),
            "with_alpha" => (TY_COLOR_ID, OP_PURE_COLOR_OP, COLOR_WITH_ALPHA, 2..=2),
            "mix_color" => (TY_COLOR_ID, OP_PURE_COLOR_OP, COLOR_MIX, 3..=3),
            "linear_gradient" => (TY_GRADIENT_ID, OP_BUILD_GRADIENT, GRADIENT_LINEAR, 2..=2),
            "radial_gradient" => (TY_GRADIENT_ID, OP_BUILD_GRADIENT, GRADIENT_RADIAL, 1..=2),
            "conic_gradient" => (TY_GRADIENT_ID, OP_BUILD_GRADIENT, GRADIENT_CONIC, 1..=3),
            "len" => {
                if inner_first
                    .and_then(|ty| self.checked.types.list_elem(ty).filter(|_| !optional(ty)))
                    .is_none()
                    || first.is_some_and(|v| optional(v.ty))
                {
                    self.error(site, syntax, "E205", "len requires a non-null list");
                    return None;
                }
                (TY_INT_ID, OP_LIST_LEN, 0, 1..=1)
            }
            _ => {
                self.error(site, syntax, "E202", format!("unknown function `{n}`"));
                return None;
            }
        };
        if !count.contains(&values.len()) {
            self.error(
                site,
                syntax,
                "E205",
                format!("invalid argument count for `{n}`"),
            );
            return None;
        }
        if n == "abs" && !inner_first.is_some_and(|ty| ordinary_numeric(ty) || dimensional(ty)) {
            self.error(
                site,
                syntax,
                "E205",
                "abs requires a non-null numeric value",
            );
            return None;
        }
        if matches!(
            opcode,
            OP_BUILD_GRADIENT | OP_CONSTRUCT_SIZE | OP_PURE_COLOR_OP
        ) && tainted
        {
            self.error(
                site,
                syntax,
                "E501",
                "secret input is forbidden in layout and paint constructors",
            );
            return None;
        }
        if n == "ratio"
            && first
                .and_then(unpack_number)
                .is_some_and(|n| !(0.0..=1.0).contains(&n))
        {
            self.error(
                site,
                syntax,
                "E205",
                "constant ratio argument must be in 0..=1",
            );
        }
        if n == "clamp"
            && let [min, _, max] = values.as_slice()
            && reversed_bounds(min, max)
        {
            self.error(
                site,
                syntax,
                "E215",
                "clamp expects minimum, value, maximum",
            );
        }
        let secret = if opcode == OP_LIST_LEN {
            first.is_some_and(|v| self.checked.types.taint(v.ty) == Taint::OuterSecret)
        } else {
            tainted
        };
        if n == "clamp" && ty == TY_SIZE_SPEC_ID {
            let analysis = self.static_values();
            if values
                .iter()
                .any(|value| analysis.contains_size_clamp(value))
            {
                self.error(
                    site,
                    syntax,
                    "E611",
                    "a Size clamp cannot contain a nested Size clamp",
                );
                return None;
            }
            values = values
                .into_iter()
                .map(|value| self.assign(site, syntax, value, TY_SIZE_SPEC_ID))
                .collect::<Option<Vec<_>>>()?;
        }
        let ty = if secret {
            let result = self.checked.types.lift(ty);
            self.type_result(result, site, syntax)?
        } else {
            ty
        };
        match mode {
            COLOR_LINEAR_RGBA | COLOR_SRGBA if opcode == OP_PURE_COLOR_OP => {
                let alpha = values.pop()?;
                let rgb = self.composite(site, syntax, NominalTypeKind::Tuple, values)?;
                values = vec![rgb, alpha];
            }
            ARITH_LERP | ARITH_INVERSE_LERP if opcode == OP_PURE_ARITH => {
                let sample = values.pop()?;
                let range = self.composite(site, syntax, NominalTypeKind::Tuple, values)?;
                values = vec![range, sample];
            }
            ARITH_REMAP if opcode == OP_PURE_ARITH => {
                values = vec![self.composite(site, syntax, NominalTypeKind::Tuple, values)?];
            }
            _ => {}
        }
        Some(tokens::fold(apply(ty, opcode, mode, values)))
    }

    fn track_constructor(
        &mut self,
        site: Site,
        env: &Env,
        syntax: &SyntaxNode,
        name: &str,
        args: &[ast::Arg],
    ) -> Option<Expr> {
        let (mode, types): (_, &[Ty]) = match name {
            "fit_content" => (SIZE_FIT_CONTENT, &[TY_LENGTH_ID]),
            "minmax" => (SIZE_MINMAX, &[TY_TRACK_SIZE_ID; 2]),
            "repeat" => (SIZE_REPEAT, &[TY_INT_ID, TY_TRACK_SIZE_ID]),
            _ => return None,
        };
        if args.len() != types.len() {
            self.error(
                site,
                syntax,
                "E205",
                format!("invalid argument count for `{name}`"),
            );
            return None;
        }
        let mut values = args
            .iter()
            .zip(types)
            .map(|(arg, &ty)| self.expr(site, env, arg.value()?, Some(ty)))
            .collect::<Option<Vec<_>>>()?;
        let analysis = self.static_values();
        match values.as_slice() {
            [length] if analysis.contains_percent_length(length) => {
                self.error(
                    site,
                    syntax,
                    "E205",
                    "fit_content requires a non-percent Length",
                );
                return None;
            }
            [min, max] if mode == SIZE_MINMAX => {
                for (index, value, allow_fraction, expected) in [
                    (0, min, false, "Length or .fit"),
                    (1, max, true, "Length, .fit or a fraction"),
                ] {
                    if !track_breadth(value, allow_fraction) {
                        self.error(
                            site,
                            args.get(index)?.syntax(),
                            "E205",
                            format!("minmax bound requires {expected}"),
                        );
                        return None;
                    }
                }
            }
            [count, track] => {
                let Some(count) = analysis.scalar(count).map(|n| n as i64) else {
                    self.error(site, syntax, "E205", "repeat requires a constant Int count");
                    return None;
                };
                if !(1..=MAX_GRID_TRACKS as i64).contains(&count)
                    || count as usize * analysis.track_repeat_count(track) > MAX_GRID_TRACKS
                {
                    self.error(site, syntax, "E309", "repeat must expand to 1..=64 tracks");
                    return None;
                }
                values[0] = constant(TY_INT_ID, count as u64);
            }
            _ => {}
        }
        Some(apply(TY_TRACK_SIZE_ID, OP_CONSTRUCT_SIZE, mode, values))
    }

    fn clamp_type(&self, values: &[Expr]) -> Option<Ty> {
        let mut types = values.iter().map(|value| {
            self.checked
                .types
                .secret_inner(value.ty)
                .unwrap_or(value.ty)
        });
        let first = types.next()?;
        Some(
            if ordinary_numeric(first) && types.any(|ty| ordinary_numeric(ty) && ty != first) {
                TY_NUMBER_ID
            } else {
                first
            },
        )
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
        let expected = Some(self.ty(inner, &decl.return_type()?, &env)?);
        if let Some(body) = decl.pure_block() {
            self.pure_block(inner, &env, &body, expected)
        } else {
            self.expr(inner, &env, decl.expression()?, expected)
        }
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

    fn track_repeat_count(&self, track: &'a Expr) -> usize {
        self.origins(track)
            .flatten()
            .map(|track| {
                if let ExprKind::Apply {
                    opcode: OP_CONSTRUCT_SIZE,
                    mode: SIZE_REPEAT,
                    args,
                } = &track.kind
                    && let [count, track] = args.as_slice()
                    && let Some(count) = self.scalar(count)
                {
                    return (count as usize).saturating_mul(self.track_repeat_count(track));
                }
                1
            })
            .max()
            .unwrap_or(1)
    }

    fn contains_size_clamp(&self, value: &'a Expr) -> bool {
        self.origins(value).flatten().any(|value| {
            value.size_clamp().is_some()
                || matches!(&value.kind, ExprKind::Apply { opcode: OP_PURE_ARITH, mode: ARITH_MIN | ARITH_MAX, args }
                    if base(value.ty) == TY_SIZE_SPEC_ID && args.iter().any(|arg| self.contains_size_clamp(arg)))
        })
    }
}

fn track_breadth(value: &Expr, allow_fraction: bool) -> bool {
    match &value.kind {
        ExprKind::Constant(Constant::Bits(bits)) => {
            let tag = length_parts(*bits).0;
            matches!(
                tag,
                1 | LEN_TAG_PX
                    | LEN_TAG_DP
                    | LEN_TAG_REM
                    | LENGTH_PERCENT
                    | LEN_TAG_VW
                    | LEN_TAG_VH
                    | LEN_TAG_VMIN
                    | LEN_TAG_VMAX
            ) || allow_fraction && tag == SIZE_TAG_FR
        }
        ExprKind::Unary {
            opcode: OP_PURE_ARITH,
            mode: ARITH_LENGTH_TO_TRACK,
            ..
        } => true,
        ExprKind::Apply {
            opcode: OP_CONSTRUCT_SIZE,
            mode: SIZE_TRACK_FR,
            ..
        } => allow_fraction,
        ExprKind::Branch { yes, no, .. } => {
            track_breadth(yes, allow_fraction) && track_breadth(no, allow_fraction)
        }
        _ => false,
    }
}

fn reversed_bounds(min: &Expr, max: &Expr) -> bool {
    if let (Some(min), Some(max)) = (unpack_number(min), unpack_number(max)) {
        return min > max;
    }
    if !matches!(min.ty, TY_LENGTH_ID | TY_SIZE_SPEC_ID) || min.ty != max.ty {
        return false;
    }
    let (Some(min), Some(max)) = (scalar(min), scalar(max)) else {
        return false;
    };
    let (min_unit, min_value) = length_parts(min);
    let (max_unit, max_value) = length_parts(max);
    matches!(
        min_unit,
        LEN_TAG_PX
            | LEN_TAG_DP
            | LEN_TAG_REM
            | LENGTH_PERCENT
            | LEN_TAG_VW
            | LEN_TAG_VH
            | LEN_TAG_VMIN
            | LEN_TAG_VMAX
    ) && min_unit == max_unit
        && f32::from_bits(min_value) > f32::from_bits(max_value)
}

fn rounded_type(ty: Ty) -> Ty {
    if ty == TY_INT_ID { ty } else { TY_NUMBER_ID }
}

fn interpolation_type(ty: Ty) -> Ty {
    if dimensional(ty) { ty } else { TY_NUMBER_ID }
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

fn closest_keyword<'a>(input: &str, cases: &[&'a str]) -> Option<&'a str> {
    if let Some(&suffix_match) = cases.iter().find(|&&case| {
        case.ends_with(input)
            && case
                .strip_suffix(input)
                .is_some_and(|prefix| prefix.ends_with('_'))
    }) {
        return Some(suffix_match);
    }
    let a = input.as_bytes();
    let mut best: Option<(usize, &'a str)> = None;
    for &case in cases {
        let b = case.as_bytes();
        if a.len().abs_diff(b.len()) > 2 {
            continue;
        }
        let mut prev: Vec<usize> = (0..=b.len()).collect();
        let mut curr = vec![0usize; b.len() + 1];
        for (i, &ca) in a.iter().enumerate() {
            curr[0] = i + 1;
            for (j, &cb) in b.iter().enumerate() {
                let cost = usize::from(ca != cb);
                curr[j + 1] = (prev[j + 1] + 1).min(curr[j] + 1).min(prev[j] + cost);
            }
            std::mem::swap(&mut prev, &mut curr);
        }
        let distance = prev[b.len()];
        if distance <= 2 && best.is_none_or(|(best_dist, _)| distance < best_dist) {
            best = Some((distance, case));
        }
    }
    best.map(|(_, case)| case)
}

pub(super) fn property_type(n: &str) -> Option<Ty> {
    Some(match n {
        "w" | "h" | "size" | "len" => TY_SIZE_SPEC_ID,
        "padding" | "pad" | "pad_x" | "pad_y" | "pad_start" | "pad_end" | "pad_top"
        | "pad_bottom" | "gap" | "gap_x" | "gap_y" | "width" | "height" | "radius" | "offset"
        | "offset_x" | "offset_y" | "spread" | "font_size" | "letter_spacing" | "extent"
        | "min" | "max" | "blur" | "border_width" | "backdrop_blur" | "margin" | "margin_x"
        | "margin_y" | "hit_slop" | "x" | "y" => TY_LENGTH_ID,
        "color" | "border_color" | "tint" | "fill" => TY_COLOR_ID,
        "fallback_color" => nullable(TY_COLOR_ID),
        "font_weight" | "max_lines" | "iterations_count" | "grid_col" | "grid_row" | "col_span"
        | "row_span" | "max_length" => TY_INT_ID,
        "caret_blink_ms" | "visible_chars" => nullable(TY_INT_ID),
        "aspect_ratio" | "visible_ratio" | "radial_fill" | "backdrop_saturation" => {
            nullable(TY_NUMBER_ID)
        }
        "opacity" | "scale" | "scale_x" | "scale_y" | "inset_scale" | "origin_x" | "origin_y" => {
            TY_NUMBER_ID
        }
        "ratio" => TY_RATIO_ID,
        "line_height" => TY_RATIO_SCALE_ID,
        "rotate" | "radial_start_angle" => TY_ANGLE_ID,
        "font_family" => TY_STRING_ID,
        "path" => nullable(TY_STRING_ID),
        "lang" | "text_effect" | "color_matrix" | "filter" => nullable(TY_STRING_ID),
        "duration" | "delay" => TY_DURATION_ID,
        "src" => TY_ASSET_IMAGE_ID,
        "fallback_texture" => nullable(TY_ASSET_IMAGE_ID),
        "truncate"
        | "wrap"
        | "reverse"
        | "cross_stretch"
        | "selectable"
        | "remember"
        | "select_all_on_focus"
        | "deselect_on_focus_loss"
        | "middle_mouse_paste"
        | "primary_enter_submit"
        | "clear_on_escape"
        | "omit_center"
        | "radial_clockwise"
        | "mirror_rtl" => TY_BOOL_ID,
        "ime_purpose" | "input_mode" | "enter_key_hint" | "a11y" | "role" | "a11y_role"
        | "a11y_live" | "aria_live" | "cursor" | "bg_clip" | "border_style" | "nine_slice_x"
        | "nine_slice_y" => TY_U64_ID,
        "a11y_label"
        | "aria_label"
        | "a11y_description"
        | "aria_description"
        | "a11y_keyshortcuts"
        | "aria_keyshortcuts"
        | "aria_roledescription" => nullable(TY_STRING_ID),
        "aria_hidden" | "aria_invalid" | "a11y_invalid" | "aria_busy" => TY_BOOL_ID,
        "aria_expanded" | "aria_required" => nullable(TY_BOOL_ID),
        "aria_errormessage" | "aria_orientation" | "aria_sort" | "forward_focus" | "clear_text" => {
            nullable(TY_U64_ID)
        }
        "touch_action" | "safe_area" | "fill_rule" | "stroke_linecap" | "stroke_linejoin" => {
            TY_U64_ID
        }
        "stroke_width" => TY_LENGTH_ID,
        _ => return None,
    })
}

impl Checker<'_> {
    pub(super) fn check_match(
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

    fn match_expression(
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

    pub(super) fn pattern(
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
