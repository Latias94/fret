//! Static expression provenance shared by authoring and native control checks.

use std::cell::RefCell;

use rustc_hash::FxHashMap;

use super::{
    expr::scalar,
    types::{base, optional},
    *,
};

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Projection {
    Field(u16),
    AnyIndex,
    Payload(u16),
}

pub(super) struct StaticValues<'a> {
    dags: &'a [Dag],
    immutable_values: &'a BTreeMap<u16, u32>,
    // Repeated reads of the same immutable initializer share its result.
    scalars: RefCell<FxHashMap<*const Expr, Option<u64>>>,
}

impl Checker<'_> {
    pub(super) fn static_values(&self) -> StaticValues<'_> {
        StaticValues {
            dags: &self.checked.dags,
            immutable_values: &self.immutable_values,
            scalars: RefCell::default(),
        }
    }
}

impl<'a> StaticValues<'a> {
    /// Follows possible values through immutable bindings, projections and control flow.
    /// A missing origin represents a projection whose source cannot be resolved.
    pub(super) fn origins(&self, value: &'a Expr) -> impl Iterator<Item = Option<&'a Expr>> + '_ {
        let mut pending = vec![(value, Vec::<Projection>::new())];
        let mut seen = BTreeSet::new();
        std::iter::from_fn(move || {
            while let Some((value, mut projection)) = pending.pop() {
                if !seen.insert((std::ptr::from_ref(value), projection.clone())) {
                    continue;
                }
                match &value.kind {
                    ExprKind::Branch { condition, yes, no } => match self.scalar(condition) {
                        Some(0) => pending.push((no, projection)),
                        Some(_) => pending.push((yes, projection)),
                        None => {
                            pending.extend([(yes.as_ref(), projection.clone()), (no, projection)])
                        }
                    },
                    ExprKind::Coalesce { left, right } => {
                        match self.known(left, |value| {
                            if value.ty == TY_NULL_LITERAL {
                                Some(true)
                            } else {
                                (!optional(value.ty)).then_some(false)
                            }
                        }) {
                            Some(true) => pending.push((right, projection)),
                            Some(false) => pending.push((left, projection)),
                            None => pending.extend([
                                (left.as_ref(), projection.clone()),
                                (right.as_ref(), projection),
                            ]),
                        }
                    }
                    ExprKind::Unary {
                        opcode: OP_UNWRAP_OPT,
                        value,
                        ..
                    } => {
                        pending.push((value, projection));
                    }
                    ExprKind::Load {
                        opcode: OP_LOAD_STATE,
                        a,
                        ..
                    } => {
                        if let Some(dag) = self
                            .immutable_values
                            .get(a)
                            .and_then(|&dag| self.dags.get(dag as usize))
                        {
                            pending.push((&dag.root, projection));
                        } else {
                            return Some(projection.is_empty().then_some(value));
                        }
                    }
                    ExprKind::Field {
                        receiver, index, ..
                    } => {
                        projection.push(Projection::Field(*index));
                        pending.push((receiver, projection));
                    }
                    ExprKind::Index {
                        receiver, index, ..
                    } => {
                        let slot = match self.scalar(index) {
                            Some(index) => match u16::try_from(index) {
                                Ok(index) => Projection::Field(index),
                                Err(_) => return Some(None),
                            },
                            None => Projection::AnyIndex,
                        };
                        projection.push(slot);
                        pending.push((receiver, projection));
                    }
                    ExprKind::VariantPayload {
                        value,
                        variant,
                        index,
                    } => {
                        if *index != 0 {
                            projection.push(Projection::Field(index - 1));
                        }
                        projection.push(Projection::Payload(*variant));
                        pending.push((value, projection));
                    }
                    _ => match (projection.pop(), &value.kind) {
                        (None, _) => return Some(Some(value)),
                        (
                            Some(Projection::Payload(expected)),
                            ExprKind::Enum { variant, payload },
                        ) => {
                            if expected == *variant
                                && let Some(value) = payload
                            {
                                pending.push((value, projection));
                            }
                        }
                        (Some(Projection::Field(field)), ExprKind::Composite { slots }) => {
                            if let Some((_, value)) =
                                slots.iter().find(|(index, _)| *index == field)
                            {
                                pending.push((value, projection));
                            } else {
                                return Some(None);
                            }
                        }
                        (Some(Projection::AnyIndex), ExprKind::Composite { slots }) => {
                            pending
                                .extend(slots.iter().map(|(_, value)| (value, projection.clone())));
                            return Some(None);
                        }
                        _ => return Some(None),
                    },
                }
            }
            None
        })
    }

    pub(super) fn known<T: Eq>(
        &self,
        value: &'a Expr,
        resolve: impl Fn(&'a Expr) -> Option<T>,
    ) -> Option<T> {
        let mut origins = self.origins(value).map(|origin| resolve(origin?));
        let first = origins.next()??;
        origins
            .all(|origin| origin.as_ref() == Some(&first))
            .then_some(first)
    }

    pub(super) fn scalar(&self, value: &'a Expr) -> Option<u64> {
        self.cached(value, || {
            self.known(value, |origin| self.scalar_origin(origin))
        })
    }

    pub(super) fn scalar_origin(&self, origin: &'a Expr) -> Option<u64> {
        self.cached(origin, || self.fold_origin(origin))
    }

    fn cached(&self, value: &'a Expr, resolve: impl FnOnce() -> Option<u64>) -> Option<u64> {
        let id = std::ptr::from_ref(value);
        if let Some(&known) = self.scalars.borrow().get(&id) {
            return known;
        }
        let known = resolve();
        self.scalars.borrow_mut().insert(id, known);
        known
    }

    fn fold_origin(&self, origin: &'a Expr) -> Option<u64> {
        let operand = |value: &'a Expr| Some(constant(base(value.ty), self.scalar(value)?));
        match &origin.kind {
            ExprKind::Unary {
                opcode: OP_IS_VARIANT,
                mode,
                value,
            } => self.known(value, |origin| match origin.kind {
                ExprKind::Enum { variant, .. } => Some(u64::from(variant == *mode)),
                _ => None,
            }),
            ExprKind::Unary {
                opcode: OP_IS_NULL,
                value,
                ..
            } => self.known(value, |origin| {
                if origin.ty == TY_NULL_LITERAL {
                    Some(1)
                } else {
                    (!optional(origin.ty)).then_some(0)
                }
            }),
            _ if origin.ty == TY_NULL_LITERAL => None,
            ExprKind::Unary {
                opcode: OP_PURE_ARITH,
                mode,
                value,
            } => tokens::fold_unary(*mode, &operand(value)?),
            ExprKind::Binary {
                opcode,
                mode,
                left,
                right,
            } => tokens::fold_binary(origin.ty, *opcode, *mode, &operand(left)?, &operand(right)?),
            ExprKind::Apply { opcode, mode, args } => {
                let args = args.iter().map(operand).collect::<Option<Vec<_>>>()?;
                tokens::fold_apply(origin.ty, *opcode, *mode, &args)
                    .as_ref()
                    .and_then(scalar)
            }
            _ => scalar(origin),
        }
    }
}
