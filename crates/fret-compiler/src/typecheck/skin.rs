//! Compile static skin guards into bounded rows over discrete parameters and PseudoState.
#![deny(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use super::{
    expr::scalar,
    types::{base, optional},
    *,
};
use crate::emit::dag::ARITH_NOT;

const MAX_VARIANTS: u16 = 64;
const MAX_ENTRIES: usize = 512;

pub(super) fn discrete_cases(types: &Types, ty: Ty) -> Option<u16> {
    if base(ty) == TY_BOOL_ID {
        return Some(2);
    }
    let nominal = types.get(ty)?;
    let count = u16::try_from(nominal.members.len()).ok()?;
    (nominal.kind == NominalTypeKind::Enum
        && nominal.units.len() == usize::from(count)
        && count > 0)
        .then_some(count)
}

#[derive(Debug)]
pub(crate) struct Parameter {
    pub(crate) slot: u16,
    pub(crate) ty: Ty,
    pub(crate) cases: u16,
}

impl Parameter {
    pub(crate) fn cardinality(&self) -> u16 {
        self.cases.saturating_add(u16::from(optional(self.ty)))
    }

    fn value(&self, ordinal: u16) -> Value {
        if ordinal == self.cases {
            Value::Null
        } else if base(self.ty) == TY_BOOL_ID {
            Value::Bool(ordinal != 0)
        } else {
            Value::Variant(ordinal)
        }
    }
}

#[derive(Debug)]
pub(crate) struct SkinLut {
    pub(crate) parameters: Vec<Parameter>,
    pub(crate) variants: u16,
    pub(crate) pseudo_mask: u16,
    pub(crate) entries: Vec<u16>,
    pub(crate) rows: Vec<Vec<GuardRef>>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct GuardRef {
    pub(crate) dag: u32,
    // A token read still depends on the active theme. Keep its typed DAG in the row.
    pub(crate) evaluate: bool,
}

impl Checker<'_> {
    pub(super) fn skin_choice(
        &mut self,
        site: Site,
        env: &Env,
        source: ast::Expr,
    ) -> Option<(Expr, u16)> {
        let node = source.syntax().clone();
        let value = self.skin_choice_expr(site, env, source.clone())?;
        if !self.public(site, &node, &value, "a skin selector", true) {
            return None;
        }
        let variants = self.skin_choice_variants(site, env, source)?;
        let variants = self.skin_variant_budget(site, &node, variants)?;
        Some((value, variants))
    }

    pub(super) fn skin_variant_budget(
        &mut self,
        site: Site,
        node: &SyntaxNode,
        count: u64,
    ) -> Option<u16> {
        if count > u64::from(MAX_VARIANTS) {
            let count = if count == u64::MAX {
                format!("at least {count}")
            } else {
                count.to_string()
            };
            self.error(
                site,
                node,
                "E416",
                format!("skin parameter combinations require {count} variants (limit {MAX_VARIANTS} variants)"),
            );
            return None;
        }
        u16::try_from(count).ok()
    }

    fn skin_choice_variants(&mut self, site: Site, env: &Env, expr: ast::Expr) -> Option<u64> {
        let syntax = expr.syntax().clone();
        let mut pending = vec![expr];
        let mut variants = 0u64;
        while let Some(expr) = pending.pop() {
            let symbol = match expr {
                ast::Expr::Name(value) => value.name(),
                ast::Expr::Call(value) => value.name(),
                ast::Expr::Group(value) => {
                    pending.extend(value.expression());
                    continue;
                }
                ast::Expr::Ternary(value) => {
                    pending.extend(value.operands().skip(1));
                    continue;
                }
                ast::Expr::Match(value) => {
                    pending.extend(value.arms().filter_map(|arm| arm.value()));
                    continue;
                }
                ast::Expr::Binary(value)
                    if value.operator().is_some_and(|op| op.kind() == K::Coalesce) =>
                {
                    pending.extend(value.operands());
                    continue;
                }
                ast::Expr::Literal(value)
                    if value.value().is_some_and(|token| token.text() == "null") =>
                {
                    variants = variants.saturating_add(1);
                    continue;
                }
                _ => None,
            };
            let resolved = symbol
                .map(|symbol| name(&symbol))
                .filter(|symbol| !env.locals.contains_key(symbol))
                .and_then(|symbol| self.program.resolve(site.module, &symbol))
                .and_then(|symbol| Some((symbol.module, ast::Skin::cast(symbol.node.clone())?)));
            let Some((module, skin)) = resolved else {
                self.error(
                    site,
                    &syntax,
                    "E416",
                    "skin selector must resolve to declared skins or null",
                );
                return None;
            };
            let mut product = 1u64;
            for parameter in skin.parameters() {
                let ty = self.ty(
                    Site { module, ..site },
                    &parameter.type_expr()?,
                    &Env::default(),
                )?;
                let Some(cases) = discrete_cases(&self.checked.types, ty) else {
                    self.error(
                        site,
                        parameter.syntax(),
                        "E416",
                        "skin parameter requires a discrete type",
                    );
                    return None;
                };
                product = product.saturating_mul(u64::from(cases) + u64::from(optional(ty)));
            }
            variants = variants.saturating_add(product);
        }
        Some(variants)
    }

    pub(super) fn skin_id(
        &mut self,
        site: Site,
        reference: &SyntaxNode,
        module: usize,
        declaration: &SyntaxNode,
    ) -> Option<u32> {
        let id = self
            .checked
            .skin_ids
            .get(&(module, declaration.range().start))
            .copied();
        if id.is_none() {
            self.error(
                site,
                reference,
                "E416",
                "skin is outside the bundle's linked modules",
            );
        }
        id
    }

    pub(super) fn compile_skin_lut(
        &mut self,
        site: Site,
        skin: &ast::Skin,
        parameters: Vec<Parameter>,
        first_binding: usize,
    ) {
        let variants = parameters.iter().fold(1u64, |count, parameter| {
            count.saturating_mul(u64::from(parameter.cardinality()))
        });
        let Some(variants) = self.skin_variant_budget(site, skin.syntax(), variants) else {
            return;
        };
        let bindings = self
            .checked
            .bindings
            .iter()
            .skip(first_binding)
            .filter(|binding| binding.owner == site.owner && binding.name == "when")
            .map(|binding| (binding.span, binding.dag))
            .collect::<BTreeMap<_, _>>();
        let mut parents = BTreeMap::new();
        let mut guards = Vec::new();
        for node in skin
            .syntax()
            .descendants()
            .filter(|node| node.kind() == K::WhenBlock)
        {
            let start = node.range().start;
            let found = bindings.get(&start).and_then(|&dag| {
                self.checked
                    .dags
                    .get(dag as usize)
                    .map(|entry| (dag, &entry.root))
            });
            let Some((dag, expr)) = found else {
                self.error(site, &node, "E416", "unresolved static skin guard");
                return;
            };
            let parent = std::iter::successors(node.parent(), |parent| parent.parent())
                .find(|node| node.kind() == K::WhenBlock)
                .and_then(|node| parents.get(&node.range().start).copied());
            parents.insert(start, guards.len());
            guards.push(Guard { dag, expr, parent });
        }
        let pseudo_mask =
            guards
                .iter()
                .flat_map(|guard| guard.expr.preorder())
                .fold(0, |mask, node| match node.kind {
                    ExprKind::Load {
                        opcode: OP_LOAD_PSEUDO_STATE,
                        a,
                        ..
                    } => mask | a,
                    _ => mask,
                });
        let states = 1usize << pseudo_mask.count_ones();
        let entry_count = usize::from(variants) * states;
        if entry_count > MAX_ENTRIES {
            let axes = skin
                .parameters()
                .zip(&parameters)
                .map(|(decl, param)| (decl_name(decl.syntax()), param.cardinality()));
            self.error(
                site,
                skin.syntax(),
                "E416",
                lut_overflow(&decl_name(skin.syntax()), entry_count, axes, pseudo_mask),
            );
            return;
        }
        self.checked.skin_luts.insert(
            site.owner,
            build_lut(
                parameters,
                variants,
                pseudo_mask,
                entry_count,
                &guards,
                states,
            ),
        );
    }
}

fn lut_overflow(
    skin: &str,
    entries: usize,
    axes: impl Iterator<Item = (String, u16)>,
    pseudo_mask: u16,
) -> String {
    let axes = axes
        .chain(
            super::expr::PSEUDO_STATES
                .iter()
                .enumerate()
                .filter(|(index, _)| pseudo_mask & (1 << index) != 0)
                .map(|(_, state)| (format!(".{state}"), 2)),
        )
        .map(|(name, cases)| format!("{name} ({cases})"))
        .collect::<Vec<_>>()
        .join(", ");
    format!(
        "skin `{skin}` pseudo-state LUT requires {entries} entries (limit {MAX_ENTRIES} entries) across {axes}"
    )
}

struct Guard<'a> {
    dag: u32,
    expr: &'a Expr,
    parent: Option<usize>,
}

fn build_lut(
    parameters: Vec<Parameter>,
    variants: u16,
    pseudo_mask: u16,
    entry_count: usize,
    guards: &[Guard<'_>],
    states: usize,
) -> SkinLut {
    let mut rows = BTreeMap::<Vec<GuardRef>, u16>::new();
    let mut entries = Vec::with_capacity(entry_count);
    let mut active = Vec::with_capacity(guards.len());
    let mut inputs = BTreeMap::new();
    for variant in 0..variants {
        // The first parameter is the least-significant digit. Null follows the present cases.
        let mut ordinal = variant;
        for parameter in &parameters {
            let radix = parameter.cardinality();
            inputs.insert(parameter.slot, parameter.value(ordinal % radix));
            ordinal /= radix;
        }
        let mut bucket = 0u16;
        for _ in 0..states {
            let selection = Selection {
                inputs: &inputs,
                bucket,
            };
            active.clear();
            let mut row = Vec::new();
            for guard in guards {
                let reachable = guard
                    .parent
                    .is_none_or(|parent| active.get(parent) == Some(&true));
                let value = if reachable {
                    selection.value(guard.expr, 128).and_then(Value::as_bool)
                } else {
                    Some(false)
                };
                active.push(value != Some(false));
                if value != Some(false) {
                    row.push(GuardRef {
                        dag: guard.dag,
                        evaluate: value.is_none(),
                    });
                }
            }
            // There are at most MAX_ENTRIES rows, in first-use order.
            let next = rows.len() as u16;
            entries.push(*rows.entry(row).or_insert(next));
            // Ascending subsets are the PseudoState word with unused bit positions removed.
            bucket = bucket.wrapping_sub(pseudo_mask) & pseudo_mask;
        }
    }
    let mut rows: Vec<_> = rows.into_iter().collect();
    rows.sort_unstable_by_key(|(_, id)| *id);
    SkinLut {
        parameters,
        variants,
        pseudo_mask,
        entries,
        rows: rows.into_iter().map(|(row, _)| row).collect(),
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Value {
    Null,
    Bool(bool),
    Variant(u16),
    Integer(u64),
}

impl Value {
    fn as_bool(self) -> Option<bool> {
        match self {
            Self::Bool(value) => Some(value),
            _ => None,
        }
    }
}

struct Selection<'a> {
    inputs: &'a BTreeMap<u16, Value>,
    bucket: u16,
}

impl Selection<'_> {
    fn value(&self, expr: &Expr, depth: u8) -> Option<Value> {
        use ExprKind::*;
        let depth = depth.checked_sub(1)?;
        let read = |value: &Expr| self.value(value, depth);
        match &expr.kind {
            Constant(_) => match base(expr.ty) {
                TY_NULL_BASE_ID => Some(Value::Null),
                TY_BOOL_ID => Some(Value::Bool(scalar(expr)? != 0)),
                TY_INT_ID | TY_U64_ID => Some(Value::Integer(scalar(expr)?)),
                _ => None,
            },
            Enum {
                variant,
                payload: None,
            } => Some(Value::Variant(*variant)),
            Load {
                opcode: OP_LOAD_PARAM,
                a,
                ..
            } => self.inputs.get(a).copied(),
            Load {
                opcode: OP_LOAD_PSEUDO_STATE,
                a,
                ..
            } => Some(Value::Bool(self.bucket & a != 0)),
            Unary {
                opcode,
                mode,
                value,
            } => {
                let value = read(value)?;
                match *opcode {
                    OP_IS_NULL => Some(Value::Bool(value == Value::Null)),
                    OP_UNWRAP_OPT => (value != Value::Null).then_some(value),
                    OP_IS_VARIANT => Some(Value::Bool(value == Value::Variant(*mode))),
                    OP_PURE_ARITH if *mode == ARITH_NOT => Some(Value::Bool(!value.as_bool()?)),
                    _ => None,
                }
            }
            Binary {
                opcode: OP_EQ_NE_CMP,
                mode,
                left,
                right,
            } => Some(Value::Bool((read(left)? == read(right)?) != (*mode == 1))),
            Coalesce { left, right } => match read(left)? {
                Value::Null => read(right),
                value => Some(value),
            },
            Branch { condition, yes, no } => match read(condition).and_then(Value::as_bool) {
                Some(true) => read(yes),
                Some(false) => read(no),
                None => read(yes).filter(|&value| Some(value) == read(no)),
            },
            _ => None,
        }
    }
}
