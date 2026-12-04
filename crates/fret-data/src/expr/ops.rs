use super::{CompiledExpr, SelfMetric, Syntax, VectorChannel, path::vector_width};
use crate::{
    blueprint::literal_string,
    value::{PathId, UiValue, ValueKey, ValueKind},
};
use ExprOp::*;
use UiValue::{Bool, F64, I64, Null, Str, U64};
use fret_core::layout::Length;
use fret_render::Color;
use smallvec::SmallVec;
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
            LengthOr(bool), ClassList(usize), Coerce(ValueKind), Precision(u8), NativePrecision(u8), Truthy,
            JumpIfFalse(usize), JumpIfNotNull(usize), Jump(usize), Try(usize),
            MatchPayload(usize, super::NativeValueType),
            Match(Arc<super::native::MatchTable>), RequireBool, NativeCall(super::native::Intrinsic),
            $($($binary,)+)+ $($call,)+ $($unary,)+
        }
        pub(super) static BINARY: &[(&str, ExprOp, usize)] = &[$($(($token, ExprOp::$binary, $power),)+)+];
        pub(super) static PREFIX: &[(&str, ExprOp)] = &[$(($prefix, ExprOp::$unary)),+];
        impl ExprOp {
            pub(super) fn portable_name(&self) -> Option<&'static str> {
                match self {
                    $($(Self::$binary => Some(stringify!($binary)),)+)+
                    $(Self::$call => Some(stringify!($call)),)+
                    $(Self::$unary => Some(stringify!($unary)),)+
                    _ => None,
                }
            }

            pub(super) fn portable_opcode(name: &str) -> Option<&'static Self> {
                match name {
                    $($(stringify!($binary) => Some(&Self::$binary),)+)+
                    $(stringify!($call) => Some(&Self::$call),)+
                    $(stringify!($unary) => Some(&Self::$unary),)+
                    _ => None,
                }
            }

            pub(super) fn paths(&self) -> &[PathId] {
                match self {
                    Path(path) => slice::from_ref(path),
                    Nested(expr) => expr.paths(),
                    Match(table) => &table.program.deps,
                    _ => &[],
                }
            }
            pub(super) fn reads(&self, path: PathId) -> bool { self.paths().contains(&path) }
            pub(super) fn named(name: &str) -> Syntax<&'static Self> {
                match name { $($name => Ok(&Self::$call),)+ _ => Err("unknown function") }
            }
            pub(super) fn arity(&self) -> usize {
                match self { $(Self::$call => $args,)+ $(Self::$unary => 1,)+ ClassList(count) => *count, Field(_) | Channel(_) | Coerce(_) | Truthy | RequireBool | Match(_) => 1, NativeCall(call) => call.arity(), _ => 2 }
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
    "len" => Len(1), "lerp" => Lerp(3), "rgba" => Rgba(4),
    "alpha" => Alpha(2), "with_alpha" => WithAlpha(2), "mix" => Mix(3),
    "lighten" => Lighten(2), "darken" => Darken(2),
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
    (op @ (Eq | Ne | Lt | Le | Gt | Ge | Add | Sub | Mul | Div | Rem | Min | Max), [left, right]) if matches!(left, U64(_)) || matches!(right, U64(_)) => {
        unsigned_binary(op, left, right)
    },
    (Abs | Floor | Ceil | Round, [U64(value)]) => U64(*value),
    (Clamp, [value, low, high]) if [value, low, high].iter().any(|value| matches!(value, U64(_))) => {
        if [value, low, high].iter().any(|value| matches!(value, F64(_))) {
            match (number(value), number(low), number(high)) {
                (Some(value), Some(low), Some(high)) if low <= high => finite(value.clamp(low, high)),
                _ => Null,
            }
        } else { match (integer(value), integer(low), integer(high)) {
            (Some(value), Some(low), Some(high)) if low <= high => unsigned_result(Some(value.clamp(low, high))),
            _ => Null,
        } }
    },
    (op @ (Eq | Ne), [I64(integer), float @ F64(_)] | [float @ F64(_), I64(integer)]) => Bool(
        (ValueKey::try_from(float) == Ok(ValueKey::I64(*integer))) == matches!(op, Eq),
    ),
    (op @ (Eq | Ne), [lhs, rhs]) => Bool((lhs == rhs) == matches!(op, Eq)),
    (LengthOr(clear), [primary, fallback]) if crate::patch::valid_edge_length(primary) => {
        if *clear { Null } else { primary.clone() }
    }
    (LengthOr(_), [_, fallback]) => fallback.clone(),
    (ClassList(_), values) => class_list(values.iter()),
    (Len, [value]) => len(value).and_then(|count| i64::try_from(count).ok()).map_or(Null, I64),
    (Lerp, [from, to, amount]) => lerp(from, to, amount).unwrap_or(Null),
    (Rgba, [red, green, blue, opacity]) => rgba(red, green, blue, opacity).map_or(Null, UiValue::Color),
    (op @ (Alpha | WithAlpha), [base, amount]) => opacity(base, amount, *op == WithAlpha).map_or(Null, UiValue::Color),
    (Mix, [from, to, amount]) => mix(from, to, amount).map_or(Null, UiValue::Color),
    (op @ (Lighten | Darken), [base, amount]) => adjust_lightness(base, amount, *op == Darken).map_or(Null, UiValue::Color),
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
    pub(super) fn inexact_unsigned_operand(&self, args: &[UiValue]) -> bool {
        matches!(self, Add | Sub | Mul | Div | Rem | Min | Max | Clamp)
            && args.iter().any(|value| matches!(value, F64(_)))
            && args
                .iter()
                .any(|value| matches!(value, U64(_)) && number(value).is_none())
    }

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
            (Eq | Ne | Lt | Le | Gt | Ge | Not | Truthy | RequireBool | Contains, _) => Some(Bool),
            (NativeCall(call), _) => call.result_kind(operands),
            (Lower | Trim | ClassList(_), _) => Some(Str),
            (FilterContains, _) => Some(List),
            (Len, _) => Some(I64),
            (Rgba | Alpha | WithAlpha | Mix | Lighten | Darken, _) => Some(Color),
            (Coerce(kind), _) => Some(*kind),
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

fn finite(value: f64) -> UiValue {
    if value.is_finite() { F64(value) } else { Null }
}

pub(super) fn truthy(value: &UiValue) -> bool {
    match value {
        Null => false,
        Bool(value) => *value,
        I64(value) => *value != 0,
        U64(value) => *value != 0,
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
        U64(integer) => usize::try_from(*integer).ok()?,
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

fn rgba(red: &UiValue, green: &UiValue, blue: &UiValue, alpha: &UiValue) -> Option<Color> {
    let channel = |value| Some((number(value)?.clamp(0.0, 255.0) / 255.0) as f32);
    Some(Color::from_srgb(
        channel(red)?,
        channel(green)?,
        channel(blue)?,
        unit_interval(alpha)? as f32,
    ))
}

fn unit_interval(value: &UiValue) -> Option<f64> {
    Some(number(value)?.clamp(0.0, 1.0))
}

fn opacity(base: &UiValue, amount: &UiValue, absolute: bool) -> Option<Color> {
    let base = color(base)?;
    let amount = unit_interval(amount)? as f32;
    if absolute {
        Some(Color { a: amount, ..base })
    } else {
        Some(base.modulate_alpha(amount))
    }
}

fn linear_rgb(color: Color) -> [f64; 3] {
    [color.r, color.g, color.b].map(f64::from)
}

fn to_oklab([red, green, blue]: [f64; 3]) -> [f64; 3] {
    let long = (0.4122214708 * red + 0.5363325363 * green + 0.0514459929 * blue).cbrt();
    let medium = (0.2119034982 * red + 0.6806995451 * green + 0.1073969566 * blue).cbrt();
    let short = (0.0883024619 * red + 0.2817188376 * green + 0.6299787005 * blue).cbrt();
    [
        0.2104542553 * long + 0.7936177850 * medium - 0.0040720468 * short,
        1.9779984951 * long - 2.4285922050 * medium + 0.4505937099 * short,
        0.0259040371 * long + 0.7827717662 * medium - 0.8086757660 * short,
    ]
}

pub(super) fn from_oklab([lightness, green_red, blue_yellow]: [f64; 3]) -> [f64; 3] {
    let long = (lightness + 0.3963377774 * green_red + 0.2158037573 * blue_yellow).powi(3);
    let medium = (lightness - 0.1055613458 * green_red - 0.0638541728 * blue_yellow).powi(3);
    let short = (lightness - 0.0894841775 * green_red - 1.2914855480 * blue_yellow).powi(3);
    [
        4.0767416621 * long - 3.3077115913 * medium + 0.2309699292 * short,
        -1.2684380046 * long + 2.6097574011 * medium - 0.3413193965 * short,
        -0.0041960863 * long - 0.7034186147 * medium + 1.7076147010 * short,
    ]
}

fn mix(from: &UiValue, to: &UiValue, amount: &UiValue) -> Option<Color> {
    let from = color(from)?;
    let to = color(to)?;
    let amount = unit_interval(amount)?;
    if from.a < 0.0 || to.a < 0.0 {
        return None;
    }
    let from_weight = f64::from(from.a) * (1.0 - amount);
    let to_weight = f64::from(to.a) * amount;
    let alpha = from_weight + to_weight;
    if alpha as f32 == 0.0 {
        return Some(Color::TRANSPARENT);
    }
    if from_weight == 0.0 {
        return Some(Color {
            a: alpha as f32,
            ..to
        });
    }
    if to_weight == 0.0 {
        return Some(Color {
            a: alpha as f32,
            ..from
        });
    }
    let from = to_oklab(linear_rgb(from));
    let to = to_oklab(linear_rgb(to));
    let lab =
        std::array::from_fn(|index| (from[index] * from_weight + to[index] * to_weight) / alpha);
    let [red, green, blue] = from_oklab(lab).map(|channel| channel as f32);
    [red, green, blue]
        .into_iter()
        .all(f32::is_finite)
        .then_some(Color::from_linear(red, green, blue, alpha as f32))
}

fn adjust_lightness(base: &UiValue, amount: &UiValue, darken: bool) -> Option<Color> {
    let base = color(base)?;
    let delta = unit_interval(amount)?;
    let rgb = linear_rgb(base);
    if delta == 0.0 && rgb.into_iter().all(|channel| channel >= 0.0) {
        return Some(base);
    }
    let peak = rgb.into_iter().fold(1.0, f64::max);
    let max_lightness = peak.cbrt();
    let [lightness, green_red, blue_yellow] = to_oklab(rgb);
    let delta = if darken { -delta } else { delta };
    let lightness = (lightness + delta).clamp(0.0, max_lightness);
    let [red, green, blue] = gamut_map(
        lightness / max_lightness,
        green_red / max_lightness,
        blue_yellow / max_lightness,
    )
    .map(|channel| (channel * peak) as f32);
    Some(Color::from_linear(red, green, blue, base.a))
}

fn gamut_map(lightness: f64, green_red: f64, blue_yellow: f64) -> [f64; 3] {
    let neutral = [lightness.powi(3); 3];
    if lightness == 0.0 || lightness == 1.0 {
        return neutral;
    }
    let rgb_at_chroma = |scale| from_oklab([lightness, green_red * scale, blue_yellow * scale]);
    let in_gamut = |rgb: [f64; 3]| {
        rgb.into_iter()
            .all(|channel| (0.0..=1.0).contains(&channel))
    };
    let rgb = rgb_at_chroma(1.0);
    if in_gamut(rgb) {
        return rgb;
    }

    let mut mapped = neutral;
    let (mut low, mut high) = (0.0, 1.0);
    for _ in 0..24 {
        let middle = (low + high) * 0.5;
        let rgb = rgb_at_chroma(middle);
        if in_gamut(rgb) {
            low = middle;
            mapped = rgb;
        } else {
            high = middle;
        }
    }
    mapped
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

fn unsigned_result(result: Option<i128>) -> UiValue {
    result
        .and_then(|value| u64::try_from(value).ok())
        .map_or(Null, U64)
}

fn integer_float_order(integer: u64, float: f64) -> Option<std::cmp::Ordering> {
    use std::cmp::Ordering;
    if float.is_nan() {
        return None;
    }
    if float < 0.0 {
        return Some(Ordering::Greater);
    }
    if float >= 18446744073709551616.0 {
        return Some(Ordering::Less);
    }
    let integral = float.trunc() as u64;
    Some(match integer.cmp(&integral) {
        Ordering::Equal if float.fract() > 0.0 => Ordering::Less,
        order => order,
    })
}

fn unsigned_binary(op: &ExprOp, left: &UiValue, right: &UiValue) -> UiValue {
    use std::cmp::Ordering;
    if matches!(op, Eq | Ne | Lt | Le | Gt | Ge) {
        let order = match (left, right) {
            (U64(integer), F64(float)) => integer_float_order(*integer, *float),
            (F64(float), U64(integer)) => {
                integer_float_order(*integer, *float).map(Ordering::reverse)
            }
            (left, right) => integer(left)
                .zip(integer(right))
                .map(|(left, right)| left.cmp(&right)),
        };
        return match op {
            Eq => Bool(order == Some(Ordering::Equal)),
            Ne => Bool(order != Some(Ordering::Equal)),
            Lt => order.map_or(Null, |order| Bool(order.is_lt())),
            Le => order.map_or(Null, |order| Bool(order.is_le())),
            Gt => order.map_or(Null, |order| Bool(order.is_gt())),
            Ge => order.map_or(Null, |order| Bool(order.is_ge())),
            _ => Null,
        };
    }
    if matches!(left, F64(_)) || matches!(right, F64(_)) {
        let (Some(left), Some(right)) = (number(left), number(right)) else {
            return Null;
        };
        return finite(match op {
            Add => left + right,
            Sub => left - right,
            Mul => left * right,
            Div => left / right,
            Rem => left % right,
            Min => left.min(right),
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
        Rem => left.checked_rem(right),
        Min => Some(left.min(right)),
        Max => Some(left.max(right)),
        _ => None,
    })
}
