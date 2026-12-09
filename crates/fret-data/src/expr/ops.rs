use super::{CompiledExpr, VectorChannel, path::vector_width};
use crate::{
    blueprint::literal_string,
    value::{PathId, UiValue, ValueKind},
};
use ExprOp::*;
use UiValue::{Bool, F64, I64, Null, Str, U64};
use fret_core::layout::Length;
use fret_render::Color;
use smallvec::SmallVec;
use smol_str::SmolStr;
use std::{cmp::Ordering, slice, sync::Arc};

#[cfg(test)]
use {super::SelfMetric, std::mem::discriminant};

#[cfg(test)]
macro_rules! numeric {
    ($args:expr, ([$($operand:ident),+] => $integer:expr, $float:expr)) => {
        match $args {
            [$(I64($operand)),+] => $integer,
            [$($operand),+] => {
                $(let Some($operand) = number($operand) else { return Null };)+
                $float
            }
            _ => Null,
        }
    };
}

#[derive(Debug, Clone, PartialEq)]
pub(super) enum ExprOp {
    Path(PathId),
    Literal(UiValue),
    Nested(Arc<CompiledExpr>),
    Field(SmolStr),
    Channel(VectorChannel),
    NodeRef(usize, Arc<str>),
    ScopedNodeRef(Arc<[UiValue; 3]>),
    LengthOr(bool),
    ClassList(usize),
    Coerce(ValueKind),
    PropertyCoerce(crate::schema::PropertyCoercion),
    JumpIfFalse(usize),
    JumpIfNotNull(usize),
    Jump(usize),
    IntrinsicCall(super::compiler::Intrinsic),
    Eq,
    Ne,
    #[cfg(test)]
    Metric(SelfMetric),
    #[cfg(test)]
    Add,
    #[cfg(test)]
    Sub,
    #[cfg(test)]
    Mul,
    #[cfg(test)]
    Div,
    #[cfg(test)]
    Ge,
    #[cfg(test)]
    Max,
    #[cfg(test)]
    Clamp,
}

impl ExprOp {
    pub(super) fn paths(&self) -> &[PathId] {
        match self {
            Path(path) => slice::from_ref(path),
            Nested(expr) => expr.paths(),
            _ => &[],
        }
    }

    pub(super) fn reads(&self, path: PathId) -> bool {
        self.paths().contains(&path)
    }

    pub(super) fn arity(&self) -> usize {
        match self {
            ClassList(count) => *count,
            Field(_) | Channel(_) | Coerce(_) | PropertyCoerce(_) => 1,
            IntrinsicCall(call) => call.arity(),
            #[cfg(test)]
            Clamp => 3,
            _ => 2,
        }
    }

    pub(super) fn evaluate(&self, args: &[UiValue]) -> UiValue {
        match (self, args) {
            (Field(path), [object]) => project(object, path),
            (Channel(channel), [value]) => channel.project(value).unwrap_or(Null),
            (Coerce(kind), [value]) => coerce(*kind, value),
            (PropertyCoerce(conversion), [value]) => conversion.convert(value).unwrap_or(Null),
            (
                op @ (Eq | Ne),
                [left @ (I64(_) | U64(_)), right @ F64(_)]
                | [left @ F64(_), right @ (I64(_) | U64(_))]
                | [left @ I64(_), right @ U64(_)]
                | [left @ U64(_), right @ I64(_)],
            ) => Bool((numeric_order(left, right) == Some(Ordering::Equal)) == matches!(op, Eq)),
            (op @ (Eq | Ne), [left, right]) => Bool((left == right) == matches!(op, Eq)),
            (LengthOr(clear), [primary, _]) if crate::patch::valid_edge_length(primary) => {
                if *clear { Null } else { primary.clone() }
            }
            (LengthOr(_), [_, fallback]) => fallback.clone(),
            (ClassList(_), values) => class_list(values.iter()),
            #[cfg(test)]
            (
                op @ (Add | Sub | Mul | Div),
                [left @ UiValue::Length(_), right] | [left, right @ UiValue::Length(_)],
            ) => length_math(op, left, right).unwrap_or(Null),
            #[cfg(test)]
            (op @ (Add | Sub | Mul | Div | Max), [left, right])
                if matches!(left, U64(_)) || matches!(right, U64(_)) =>
            {
                unsigned_binary(op, left, right)
            }
            #[cfg(test)]
            (Ge, [left, right]) => {
                numeric_order(left, right).map_or(Null, |order| Bool(!order.is_lt()))
            }
            #[cfg(test)]
            (Add, args) => {
                numeric!(args, ([left, right] => left.checked_add(*right).map_or(Null, I64), finite(left + right)))
            }
            #[cfg(test)]
            (Sub, args) => {
                numeric!(args, ([left, right] => left.checked_sub(*right).map_or(Null, I64), finite(left - right)))
            }
            #[cfg(test)]
            (Mul, args) => {
                numeric!(args, ([left, right] => left.checked_mul(*right).map_or(Null, I64), finite(left * right)))
            }
            #[cfg(test)]
            (Div, args) => {
                numeric!(args, ([left, right] => finite(*left as f64 / *right as f64), finite(left / right)))
            }
            #[cfg(test)]
            (Max, args) => {
                numeric!(args, ([left, right] => I64(*left.max(right)), finite(left.max(right))))
            }
            #[cfg(test)]
            (Clamp, args) => numeric!(args, ([value, low, high] =>
                if low <= high { I64((*value).clamp(*low, *high)) } else { Null },
                if low <= high { finite(value.clamp(low, high)) } else { Null })),
            _ => Null,
        }
    }

    #[cfg(test)]
    pub(super) fn inexact_unsigned_operand(&self, args: &[UiValue]) -> bool {
        matches!(self, Add | Sub | Mul | Div | Max | Clamp)
            && args.iter().any(|value| matches!(value, F64(_)))
            && args
                .iter()
                .any(|value| matches!(value, U64(_)) && number(value).is_none())
    }

    pub(super) fn result_kind(&self, operands: &[Option<ValueKind>]) -> Option<ValueKind> {
        use ValueKind::{Bool, F64, Str};
        #[cfg(test)]
        use ValueKind::{I64, Length};

        match (self, operands) {
            #[cfg(test)]
            (Add | Sub | Mul | Div, [left, right]) => match (self, (*left)?, (*right)?) {
                (Div, Length, Length) | (Div, I64 | F64, I64 | F64) => Some(F64),
                (Mul, Length, Length) | (Div, I64 | F64, Length) => None,
                (_, Length, Length | I64 | F64) | (_, I64 | F64, Length) => Some(Length),
                _ => numeric_kind(operands),
            },
            #[cfg(test)]
            (Max | Clamp, _) => numeric_kind(operands),
            #[cfg(test)]
            (Ge, _) => Some(Bool),
            (Channel(_), _) => Some(F64),
            (Field(field), [vector])
                if vector_width(*vector).is_some() && VectorChannel::from_name(field).is_some() =>
            {
                Some(F64)
            }
            (Eq | Ne, _) => Some(Bool),
            (IntrinsicCall(call), _) => call.result_kind(operands),
            (ClassList(_), _) => Some(Str),
            (Coerce(kind), _) => Some(*kind),
            (PropertyCoerce(_), _) => Some(F64),
            _ => None,
        }
    }
}

pub(super) fn class_list<'a>(values: impl IntoIterator<Item = &'a UiValue>) -> UiValue {
    let mut seen = SmallVec::<[&str; 8]>::new();
    for class in values
        .into_iter()
        .filter_map(UiValue::as_str)
        .flat_map(str::split_whitespace)
    {
        if !seen.contains(&class) {
            seen.push(class);
        }
    }
    Str(seen.join(" ").into())
}

#[cfg(test)]
fn numeric_kind(operands: &[Option<ValueKind>]) -> Option<ValueKind> {
    use ValueKind::{F64, I64, U64};

    operands
        .iter()
        .try_fold(I64, |kind, operand| match operand {
            Some(I64) => Some(kind),
            Some(U64) if kind != F64 => Some(U64),
            Some(U64) => Some(F64),
            Some(F64) => Some(F64),
            _ => None,
        })
}

pub(super) fn number(value: &UiValue) -> Option<f64> {
    match value {
        I64(value) => Some(*value as f64),
        U64(_) => value.as_f64(),
        F64(value) if value.is_finite() => Some(*value),
        _ => None,
    }
}

#[cfg(test)]
fn finite(value: f64) -> UiValue {
    if value.is_finite() { F64(value) } else { Null }
}

fn project(mut value: &UiValue, path: &str) -> UiValue {
    let mut parts = path.split('.').peekable();
    while let Some(part) = parts.next() {
        if let Some(fields) = value.as_object() {
            value = fields.get(part).unwrap_or(&Null);
        } else if parts.peek().is_none() {
            return VectorChannel::from_name(part)
                .and_then(|channel| channel.project(value))
                .unwrap_or(Null);
        } else {
            return Null;
        }
    }
    value.clone()
}

pub(super) type LengthUnit = fn(f32) -> Length;

pub(super) fn dimension(length: Length) -> Option<(f64, LengthUnit)> {
    let (value, unit): (_, LengthUnit) = match length {
        Length::Px(value) => (value, Length::Px),
        Length::Percent(value) => (value, Length::Percent),
        Length::Vw(value) => (value, Length::Vw),
        Length::Vh(value) => (value, Length::Vh),
        Length::Vmin(value) => (value, Length::Vmin),
        Length::Vmax(value) => (value, Length::Vmax),
        Length::Rem(value) => (value, Length::Rem),
        Length::Auto
        | Length::SafeInset(..)
        | Length::MinContent
        | Length::MaxContent
        | Length::Calc(_) => return None,
    };
    value.is_finite().then_some((f64::from(value), unit))
}

#[cfg(test)]
fn with_length(unit: LengthUnit, value: f64) -> UiValue {
    let value = value as f32;
    if value.is_finite() {
        UiValue::Length(unit(value))
    } else {
        Null
    }
}

#[cfg(test)]
fn length_math(op: &ExprOp, left: &UiValue, right: &UiValue) -> Option<UiValue> {
    let (left, right, unit) = match (left, right) {
        (UiValue::Length(left), UiValue::Length(right)) => {
            if discriminant(left) != discriminant(right) || matches!(op, Mul) {
                return None;
            }
            let (left, unit) = dimension(*left)?;
            let (right, _) = dimension(*right)?;
            if matches!(op, Div) {
                return Some(finite(left / right));
            }
            (left, right, unit)
        }
        (UiValue::Length(length), scalar)
            if matches!(op, Mul | Div) || matches!(length, Length::Px(_)) =>
        {
            let (left, unit) = dimension(*length)?;
            (left, number(scalar)?, unit)
        }
        (scalar, UiValue::Length(length))
            if matches!(op, Mul) || matches!(op, Add | Sub) && matches!(length, Length::Px(_)) =>
        {
            let (right, unit) = dimension(*length)?;
            (number(scalar)?, right, unit)
        }
        _ => return None,
    };
    Some(with_length(
        unit,
        match op {
            Add => left + right,
            Sub => left - right,
            Mul => left * right,
            Div => left / right,
            _ => return None,
        },
    ))
}

fn color(value: &UiValue) -> Option<Color> {
    let color = value
        .as_color()
        .or_else(|| literal_string(value.as_str()?)??.as_color())?;
    color
        .to_array()
        .into_iter()
        .all(f32::is_finite)
        .then_some(color)
}

fn coerce(kind: ValueKind, value: &UiValue) -> UiValue {
    let converted = match kind {
        ValueKind::Color => color(value).map(UiValue::Color),
        ValueKind::F64 => number(value).map(F64),
        ValueKind::Length if !matches!(value, Null) => value
            .length()
            .or_else(|| literal_string(value.as_str()?)??.as_length())
            .map(UiValue::Length),
        _ => None,
    };
    converted.unwrap_or_else(|| value.clone())
}

fn integer(value: &UiValue) -> Option<i128> {
    match value {
        I64(value) => Some(i128::from(*value)),
        U64(value) => Some(i128::from(*value)),
        _ => None,
    }
}

#[cfg(test)]
fn unsigned_result(result: Option<i128>) -> UiValue {
    result
        .and_then(|value| u64::try_from(value).ok())
        .map_or(Null, U64)
}

pub(super) fn numeric_order(left: &UiValue, right: &UiValue) -> Option<Ordering> {
    match (left, right) {
        (F64(left), F64(right)) if left.is_finite() && right.is_finite() => left.partial_cmp(right),
        (F64(float), value) => integer_float_order(integer(value)?, *float).map(Ordering::reverse),
        (value, F64(float)) => integer_float_order(integer(value)?, *float),
        (left, right) => Some(integer(left)?.cmp(&integer(right)?)),
    }
}

fn integer_float_order(integer: i128, float: f64) -> Option<Ordering> {
    if float.is_nan() {
        return None;
    }
    // Both integer kinds fit strictly inside i128, so saturation still orders out-of-range floats.
    Some(match integer.cmp(&(float as i128)) {
        Ordering::Equal => (float as i128 as f64).partial_cmp(&float)?,
        order => order,
    })
}

#[cfg(test)]
fn unsigned_binary(op: &ExprOp, left: &UiValue, right: &UiValue) -> UiValue {
    if matches!(left, F64(_)) || matches!(right, F64(_)) {
        let (Some(left), Some(right)) = (number(left), number(right)) else {
            return Null;
        };
        return finite(match op {
            Add => left + right,
            Sub => left - right,
            Mul => left * right,
            Div => left / right,
            Max => left.max(right),
            _ => return Null,
        });
    }
    let (Some(left), Some(right)) = (integer(left), integer(right)) else {
        return Null;
    };
    unsigned_result(match op {
        Add => left.checked_add(right),
        Sub => left.checked_sub(right),
        Mul => left.checked_mul(right),
        Div => left.checked_div(right),
        Max => Some(left.max(right)),
        _ => None,
    })
}
