//! Bounded, typed predicates over a captured command route.

use std::cmp::Ordering;

use serde::{Deserialize, Serialize};

use crate::{CommandContext, ContextKey, ContextLookup, UiValue, tree::next_identity};

const MAX_OPS: usize = 64;
const MAX_DEPTH: usize = 16;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
/// Identity of a compiled condition in the tree that allocated it.
pub struct WhenExprId(u64);

impl WhenExprId {
    pub(super) fn new() -> Self {
        Self(next_identity())
    }
}

/// Only scalar values take part in comparisons. Slots are checked against their actual
/// type at evaluation time; numeric types are never silently coerced.
#[derive(Debug, Clone, PartialEq)]
pub enum WhenOperand {
    /// Resolves a named slot from the captured command context.
    Slot(ContextKey),
    /// Compares against a literal scalar value.
    Value(UiValue),
}

#[derive(Debug, Clone, PartialEq)]
/// Predicate tree compiled into a bounded program for keymap conditions.
pub enum WhenExpr {
    /// Tests whether lookup yields a value for the named slot.
    Defined(ContextKey),
    /// Inverts the result of the inner predicate.
    Not(Box<Self>),
    /// Requires both predicates to hold.
    And(Box<Self>, Box<Self>),
    /// Requires either predicate to hold.
    Or(Box<Self>, Box<Self>),
    /// Tests equality between operands of the same scalar type.
    Eq(WhenOperand, WhenOperand),
    /// Tests inequality between operands of the same scalar type.
    Ne(WhenOperand, WhenOperand),
    /// Tests strict ascending order between orderable operands.
    Lt(WhenOperand, WhenOperand),
    /// Tests ascending order or equality.
    Le(WhenOperand, WhenOperand),
    /// Tests strict descending order between orderable operands.
    Gt(WhenOperand, WhenOperand),
    /// Tests descending order or equality.
    Ge(WhenOperand, WhenOperand),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
/// Condition rejected during compilation by [`crate::Keymap::compile_when`].
#[non_exhaustive]
pub enum WhenCompileError {
    /// The compiled predicate exceeded the operation or nesting limit.
    #[error("when expression exceeds its size or depth limit")]
    Limit,
    /// A literal operand is outside the supported scalar comparison types.
    #[error("invalid comparison operand")]
    Operand,
}

#[derive(Debug, Clone, Copy)]
enum Compare {
    Eq,
    Ne,
    Lt,
    Le,
    Gt,
    Ge,
}

#[derive(Debug)]
enum Op {
    Defined(ContextKey),
    Compare(Compare, WhenOperand, WhenOperand),
    Not,
    And,
    Or,
}

#[derive(Debug)]
pub(super) struct CompiledWhen(Box<[Op]>);

impl WhenOperand {
    fn resolve<'a>(&'a self, context: &'a CommandContext) -> Option<&'a UiValue> {
        match self {
            Self::Slot(key) => match context.slot(&key.0) {
                ContextLookup::Found(value) => Some(value),
                _ => None,
            },
            Self::Value(value) => Some(value),
        }
    }

    fn valid(&self) -> bool {
        match self {
            Self::Slot(_) => true,
            Self::Value(value) => value_order(value, value).is_some(),
        }
    }
}

fn value_order(left: &UiValue, right: &UiValue) -> Option<Ordering> {
    match (left, right) {
        (UiValue::Null, UiValue::Null) => Some(Ordering::Equal),
        (UiValue::Bool(a), UiValue::Bool(b)) => Some(a.cmp(b)),
        (UiValue::I64(a), UiValue::I64(b)) => Some(a.cmp(b)),
        (UiValue::U64(a), UiValue::U64(b)) => Some(a.cmp(b)),
        (UiValue::F64(a), UiValue::F64(b)) if a.is_finite() && b.is_finite() => a.partial_cmp(b),
        (UiValue::Str(a), UiValue::Str(b)) => Some(a.cmp(b)),
        _ => None,
    }
}

impl Compare {
    fn evaluate(self, left: &UiValue, right: &UiValue) -> Option<bool> {
        let order = value_order(left, right)?;
        if !matches!(self, Self::Eq | Self::Ne) && matches!(left, UiValue::Null | UiValue::Bool(_))
        {
            return None;
        }
        Some(match self {
            Self::Eq => order.is_eq(),
            Self::Ne => !order.is_eq(),
            Self::Lt => order.is_lt(),
            Self::Le => !order.is_gt(),
            Self::Gt => order.is_gt(),
            Self::Ge => !order.is_lt(),
        })
    }
}

impl CompiledWhen {
    pub(super) fn compile(expr: &WhenExpr) -> Result<Self, WhenCompileError> {
        let mut ops = Vec::new();
        Self::emit(expr, 0, &mut ops)?;
        Ok(Self(ops.into_boxed_slice()))
    }

    fn emit(expr: &WhenExpr, depth: usize, ops: &mut Vec<Op>) -> Result<(), WhenCompileError> {
        use WhenExpr::*;
        if depth == MAX_DEPTH || ops.len() == MAX_OPS {
            return Err(WhenCompileError::Limit);
        }
        let op = match expr {
            Defined(key) => Op::Defined(key.clone()),
            Not(value) => {
                Self::emit(value, depth + 1, ops)?;
                Op::Not
            }
            And(left, right) | Or(left, right) => {
                Self::emit(left, depth + 1, ops)?;
                Self::emit(right, depth + 1, ops)?;
                if matches!(expr, And(..)) {
                    Op::And
                } else {
                    Op::Or
                }
            }
            Eq(a, b) | Ne(a, b) | Lt(a, b) | Le(a, b) | Gt(a, b) | Ge(a, b) => {
                let compare = match expr {
                    Eq(..) => Compare::Eq,
                    Ne(..) => Compare::Ne,
                    Lt(..) => Compare::Lt,
                    Le(..) => Compare::Le,
                    Gt(..) => Compare::Gt,
                    Ge(..) => Compare::Ge,
                    _ => unreachable!(),
                };
                if !a.valid()
                    || !b.valid()
                    || matches!((a,b), (WhenOperand::Value(a), WhenOperand::Value(b)) if compare.evaluate(a,b).is_none())
                {
                    return Err(WhenCompileError::Operand);
                }
                Op::Compare(compare, a.clone(), b.clone())
            }
        };
        if ops.len() == MAX_OPS {
            return Err(WhenCompileError::Limit);
        }
        ops.push(op);
        Ok(())
    }

    /// Unknown propagates through negation and compound predicates. A missing, masked,
    /// or incorrectly typed slot cannot authorize a command through a boolean shortcut.
    pub(super) fn matches(&self, context: &CommandContext) -> bool {
        let mut stack = [None; MAX_DEPTH + 1];
        let mut len = 0;
        for op in &self.0 {
            match op {
                Op::Defined(key) => {
                    stack[len] =
                        matches!(context.slot(&key.0), ContextLookup::Found(_)).then_some(true);
                    len += 1;
                }
                Op::Compare(compare, a, b) => {
                    stack[len] = a
                        .resolve(context)
                        .zip(b.resolve(context))
                        .and_then(|(a, b)| compare.evaluate(a, b));
                    len += 1;
                }
                Op::Not => stack[len - 1] = stack[len - 1].map(|value| !value),
                Op::And | Op::Or => {
                    len -= 1;
                    stack[len - 1] = stack[len - 1].zip(stack[len]).map(|(a, b)| {
                        if matches!(op, Op::And) {
                            a && b
                        } else {
                            a || b
                        }
                    });
                }
            }
        }
        stack[0] == Some(true)
    }
}
