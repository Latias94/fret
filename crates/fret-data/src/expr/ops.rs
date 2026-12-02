use super::{CompiledExpr, SelfMetric, Syntax, VectorChannel, path::vector_width};
use crate::{
    blueprint::literal_string,
    value::{PathId, UiValue, ValueKey, ValueKind},
};
use ExprOp::*;
use UiValue::{Bool, F64, I64, Null, Str};
use fret_core::layout::Length;
use fret_render::Color;
use smol_str::SmolStr;
use std::{mem::discriminant, slice, sync::Arc};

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

macro_rules! instructions {
    ($($power:literal [$($token:literal => $binary:ident $(= $binary_eval:tt)?),+]),+;
     $($name:literal => $call:ident($args:literal) $(= $call_eval:tt)?),+;
     $($prefix:literal => $unary:ident $(= $unary_eval:tt)?),+;
     $($special:tt)+) => {
        #[derive(Debug, Clone, PartialEq)]
        pub(super) enum ExprOp {
            Path(PathId), Metric(SelfMetric), Literal(UiValue), Nested(Arc<CompiledExpr>), Field(SmolStr), Channel(VectorChannel), Index,
            LengthOr(bool), Coerce(ValueKind), Precision(u8), Truthy,
            JumpIfFalse(usize), JumpIfNotNull(usize), Jump(usize),
            $($($binary,)+)+ $($call,)+ $($unary,)+
        }
        pub(super) static BINARY: &[(&str, ExprOp, usize)] = &[$($(($token, ExprOp::$binary, $power),)+)+];
        pub(super) static PREFIX: &[(&str, ExprOp)] = &[$(($prefix, ExprOp::$unary)),+];
        impl ExprOp {
            pub(super) fn paths(&self) -> &[PathId] {
                match self {
                    Path(path) => slice::from_ref(path),
                    Nested(expr) => expr.paths(),
                    _ => &[],
                }
            }
            pub(super) fn reads(&self, path: PathId) -> bool { self.paths().contains(&path) }
            pub(super) fn named(name: &str) -> Syntax<Self> {
                match name { $($name => Ok(Self::$call),)+ _ => Err("unknown function") }
            }
            pub(super) fn arity(&self) -> usize {
                match self { $(Self::$call => $args,)+ $(Self::$unary => 1,)+ Field(_) | Channel(_) | Coerce(_) | Truthy => 1, _ => 2 }
            }
            pub(super) fn evaluate(&self, args: &[UiValue]) -> UiValue {
                match (self, args) {
                    $($special)+
                    $($($((Self::$binary, args) => numeric!(args, $binary_eval),)?)+)+
                    $($((Self::$call, args) => numeric!(args, $call_eval),)?)+
                    $($((Self::$unary, args) => numeric!(args, $unary_eval),)?)+
                    _ => Null,
                }
            }
        }
    };
}
instructions!(
    4 ["==" => Eq, "!=" => Ne],
    5 ["<=" => Le = ([left, right] => Bool(left <= right), Bool(left <= right)),
     ">=" => Ge = ([left, right] => Bool(left >= right), Bool(left >= right)),
     "<" => Lt = ([left, right] => Bool(left < right), Bool(left < right)),
     ">" => Gt = ([left, right] => Bool(left > right), Bool(left > right))],
    6 ["+" => Add = ([left, right] => left.checked_add(*right).map_or(Null, I64), finite(left + right)),
     "-" => Sub = ([left, right] => left.checked_sub(*right).map_or(Null, I64), finite(left - right))],
    7 ["*" => Mul = ([left, right] => left.checked_mul(*right).map_or(Null, I64), finite(left * right)),
     "/" => Div = ([left, right] => finite(*left as f64 / *right as f64), finite(left / right)),
     "%" => Rem = ([left, right] => left.checked_rem(*right).map_or(Null, I64), finite(left % right))];
    "clamp" => Clamp(3) = ([value, low, high] =>
        if low <= high { I64((*value).clamp(*low, *high)) } else { Null },
        if low <= high { finite(value.clamp(low, high)) } else { Null }),
    "min" => Min(2) = ([left, right] => I64(*left.min(right)), finite(left.min(right))),
    "max" => Max(2) = ([left, right] => I64(*left.max(right)), finite(left.max(right))),
    "round" => Round(1) = ([value] => I64(*value), finite(value.round())),
    "abs" => Abs(1) = ([value] => value.checked_abs().map_or(Null, I64), finite(value.abs())),
    "floor" => Floor(1) = ([value] => I64(*value), finite(value.floor())),
    "ceil" => Ceil(1) = ([value] => I64(*value), finite(value.ceil())),
    "len" => Len(1), "lerp" => Lerp(3), "alpha" => Alpha(2), "mix" => Mix(3),
    "pct" => Pct(1), "px" => Px(1), "contains" => Contains(2), "lower" => Lower(1), "trim" => Trim(1),
    "filter_contains" => FilterContains(3);
    "-" => Neg = ([value] => value.checked_neg().map_or(Null, I64), finite(-value)), "!" => Not;
    (op @ (Add | Sub | Mul | Div | Rem), [left @ UiValue::Length(_), right] | [left, right @ UiValue::Length(_)]) => {
        length_math(op, left, right).unwrap_or(Null)
    },
    (op @ (Neg | Abs | Floor | Ceil | Round), [UiValue::Length(length)]) => {
        let Some((amount, unit)) = dimension(*length) else { return Null };
        with_length(unit, match op {
            Neg => -amount, Abs => amount.abs(), Floor => amount.floor(), Ceil => amount.ceil(), _ => amount.round(),
        })
    },
    (Field(path), [object]) => project(object, path),
    (Channel(channel), [value]) => channel.project(value).unwrap_or(Null),
    (Index, [object, key]) => index(object, key).unwrap_or(Null),
    (Coerce(kind), [value]) => coerce(*kind, value),
    (Not, [value]) => Bool(!truthy(value)),
    (Truthy, [value]) => Bool(truthy(value)),
    (op @ (Eq | Ne), [I64(integer), float @ F64(_)] | [float @ F64(_), I64(integer)]) => Bool(
        (ValueKey::try_from(float) == Ok(ValueKey::I64(*integer))) == matches!(op, Eq),
    ),
    (op @ (Eq | Ne), [lhs, rhs]) => Bool((lhs == rhs) == matches!(op, Eq)),
    (LengthOr(clear), [primary, fallback]) if crate::patch::valid_edge_length(primary) => {
        if *clear { Null } else { primary.clone() }
    }
    (LengthOr(_), [_, fallback]) => fallback.clone(),
    (Len, [value]) => len(value).and_then(|count| i64::try_from(count).ok()).map_or(Null, I64),
    (Lerp, [from, to, amount]) => lerp(from, to, amount).unwrap_or(Null),
    (Alpha, [base, amount]) => alpha(base, amount).map_or(Null, UiValue::Color),
    (Mix, [from, to, amount]) => mix(from, to, amount).map_or(Null, UiValue::Color),
    (Pct, [value]) => number(value).map_or(Null, |value| with_length(Length::Percent, value)),
    (Px, [value]) => number(value).map_or(Null, |value| with_length(Length::Px, value)),
    (Contains, [Str(text), Str(needle)]) => Bool(text.contains(needle.as_ref())),
    (FilterContains, [UiValue::List(items), Str(field), Str(query)]) => {
        let query = query.trim();
        if query.is_empty() {
            return UiValue::List(items.clone());
        }
        let query = query.to_lowercase();
        let matches = items.iter().filter(|item| {
            item.as_object()
                .and_then(|record| record.get(field.as_ref()))
                .and_then(UiValue::as_str)
                .is_some_and(|text| text.to_lowercase().contains(&query))
        });
        UiValue::List(matches.cloned().collect())
    },
    (Lower, [Str(text)]) => Str(text.to_lowercase().into()),
    (Trim, [Str(text)]) => {
        let trimmed = text.trim();
        Str(if trimmed.len() == text.len() { Arc::clone(text) } else { trimmed.into() })
    },
);

impl ExprOp {
    pub(super) fn result_kind(&self, operands: &[Option<ValueKind>]) -> Option<ValueKind> {
        use ValueKind::{Bool, Color, F64, I64, Length, List, Str};

        match (self, operands) {
            (Add | Sub | Mul | Div | Rem, [left, right]) => match (self, (*left)?, (*right)?) {
                (Div, Length, Length) | (Div, I64 | F64, I64 | F64) => Some(F64),
                (Mul, Length, Length) | (Div, I64 | F64, Length) => None,
                (_, Length, Length | I64 | F64) | (_, I64 | F64, Length) => Some(Length),
                _ => numeric_kind(operands),
            },
            (Neg | Abs | Floor | Ceil | Round, [Some(Length)])
            | (Lerp, [Some(Length), Some(Length), Some(I64 | F64)])
            | (Pct | Px, _) => Some(Length),
            (Neg | Abs | Floor | Ceil | Round | Min | Max | Clamp, _) => numeric_kind(operands),
            (Lerp, _) => numeric_kind(operands).map(|_| F64),
            (Channel(_), _) => Some(F64),
            (Index, [vector, _]) if vector_width(*vector).is_some() => Some(F64),
            (Field(field), [vector])
                if vector_width(*vector).is_some() && VectorChannel::from_name(field).is_some() =>
            {
                Some(F64)
            }
            (Eq | Ne | Lt | Le | Gt | Ge | Not | Truthy | Contains, _) => Some(Bool),
            (Lower | Trim, _) => Some(Str),
            (FilterContains, _) => Some(List),
            (Len, _) => Some(I64),
            (Alpha | Mix, _) => Some(Color),
            (Coerce(kind), _) => Some(*kind),
            _ => None,
        }
    }
}

fn numeric_kind(operands: &[Option<ValueKind>]) -> Option<ValueKind> {
    use ValueKind::{F64, I64};

    operands
        .iter()
        .try_fold(I64, |kind, operand| match operand {
            Some(I64) => Some(kind),
            Some(F64) => Some(F64),
            _ => None,
        })
}

pub(super) fn number(value: &UiValue) -> Option<f64> {
    match value {
        I64(value) => Some(*value as f64),
        F64(value) if value.is_finite() => Some(*value),
        _ => None,
    }
}

fn finite(value: f64) -> UiValue {
    if value.is_finite() { F64(value) } else { Null }
}

pub(super) fn truthy(value: &UiValue) -> bool {
    match value {
        Null => false,
        Bool(value) => *value,
        I64(value) => *value != 0,
        F64(value) => value.is_finite() && *value != 0.0,
        Str(value) => !value.is_empty(),
        UiValue::List(values) => !values.is_empty(),
        UiValue::Object(fields) => !fields.is_empty(),
        _ => true,
    }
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

fn index(value: &UiValue, key: &UiValue) -> Option<UiValue> {
    if let Some(fields) = value.as_object() {
        return fields.get(key.as_str()?).cloned();
    }
    let index = match key {
        I64(integer) => usize::try_from(*integer).ok()?,
        F64(_) => match ValueKey::try_from(key).ok()? {
            ValueKey::I64(integer) => usize::try_from(integer).ok()?,
            _ => return None,
        },
        _ => return None,
    };
    if let Some(list) = value.as_list() {
        return list.get(index).cloned();
    }
    VectorChannel::from_index(index)?.project(value)
}

fn len(value: &UiValue) -> Option<usize> {
    match value {
        Str(text) => Some(text.chars().count()),
        UiValue::List(list) => Some(list.len()),
        UiValue::Object(fields) => Some(fields.len()),
        _ => Some(value.as_vector()?.len()),
    }
}

type LengthUnit = fn(f32) -> Length;

fn dimension(length: Length) -> Option<(f64, LengthUnit)> {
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

fn with_length(unit: LengthUnit, value: f64) -> UiValue {
    let value = value as f32;
    if value.is_finite() {
        UiValue::Length(unit(value))
    } else {
        Null
    }
}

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
            if matches!(op, Mul)
                || matches!(op, Add | Sub | Rem) && matches!(length, Length::Px(_)) =>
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
            Rem => left % right,
            _ => return None,
        },
    ))
}

fn interpolate(from: f64, to: f64, amount: f64) -> f64 {
    from * (1.0 - amount) + to * amount
}

fn lerp(from: &UiValue, to: &UiValue, amount: &UiValue) -> Option<UiValue> {
    let amount = number(amount)?;
    if let (UiValue::Length(from), UiValue::Length(to)) = (from, to) {
        if discriminant(from) != discriminant(to) {
            return None;
        }
        let (from, unit) = dimension(*from)?;
        let (to, _) = dimension(*to)?;
        return Some(with_length(unit, interpolate(from, to, amount)));
    }
    Some(finite(interpolate(number(from)?, number(to)?, amount)))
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

fn alpha(base: &UiValue, amount: &UiValue) -> Option<Color> {
    let mut color = color(base)?;
    color.a = number(amount)?.clamp(0.0, 1.0) as f32;
    Some(color)
}

fn mix(from: &UiValue, to: &UiValue, amount: &UiValue) -> Option<Color> {
    let from = color(from)?.to_array().map(f64::from);
    let to = color(to)?.to_array().map(f64::from);
    let amount = number(amount)?.clamp(0.0, 1.0);
    let [red, green, blue, alpha] =
        std::array::from_fn(|index| interpolate(from[index], to[index], amount) as f32);
    Some(Color::from_linear(red, green, blue, alpha))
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
