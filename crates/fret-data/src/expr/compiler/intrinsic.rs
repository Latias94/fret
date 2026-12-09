use super::super::{EvalError, UiValue, ValueKind, ops};
use fret_core::layout::{CalcLengths, Length};
use smol_str::SmolStr;
use std::sync::Arc;

#[cfg(test)]
use {
    super::super::{
        EvalFault,
        ops::{ExprOp, ExprOp::*},
    },
    std::mem::discriminant,
};

#[derive(Debug, Clone, PartialEq)]
pub(in crate::expr) enum Intrinsic {
    Record(Arc<[SmolStr]>),
    GridTracks,
    #[cfg(test)]
    Checked(&'static ExprOp),
}

impl Intrinsic {
    pub(in crate::expr) fn arity(&self) -> usize {
        match self {
            Self::Record(names) => names.len(),
            Self::GridTracks => 1,
            #[cfg(test)]
            Self::Checked(op) => op.arity(),
        }
    }

    pub(in crate::expr) fn result_kind(
        &self,
        _operands: &[Option<ValueKind>],
    ) -> Option<ValueKind> {
        match self {
            Self::Record(_) => Some(ValueKind::Object),
            Self::GridTracks => Some(ValueKind::Str),
            #[cfg(test)]
            Self::Checked(Max | Clamp) if _operands.contains(&Some(ValueKind::Length)) => {
                Some(ValueKind::Length)
            }
            #[cfg(test)]
            Self::Checked(op) => op.result_kind(_operands),
        }
    }

    pub(in crate::expr) fn evaluate(
        &self,
        args: &[UiValue],
        max_bytes: usize,
    ) -> Result<UiValue, EvalError> {
        if args
            .iter()
            .any(|arg| arg.as_str().is_some_and(|text| text.len() > max_bytes))
        {
            return Err(EvalError::StringLimit);
        }
        match self {
            Self::Record(names) => Ok(UiValue::Object(Arc::new(
                names.iter().cloned().zip(args.iter().cloned()).collect(),
            ))),
            Self::GridTracks => encode_grid_tracks(&args[0], max_bytes),
            #[cfg(test)]
            Self::Checked(op) => {
                if op.inexact_unsigned_operand(args) {
                    return Err(EvalError::InexactUnsigned);
                }
                let value = op.evaluate(args);
                if value == UiValue::Null {
                    return length_calc(op, args).ok_or_else(|| {
                        arithmetic_fault(op, args)
                            .map_or(EvalError::InvalidOperand, EvalError::Arithmetic)
                    });
                }
                Ok(value)
            }
        }
    }
}

#[cfg(test)]
fn length_calc(op: &ExprOp, args: &[UiValue]) -> Option<UiValue> {
    let composite = |value: &UiValue| CalcLengths::has_expression_tag(value) || is_calc_text(value);
    let operator = match (op, args) {
        (Add | Sub, [UiValue::Length(left), UiValue::Length(right)])
            if discriminant(left) == discriminant(right) =>
        {
            return None;
        }
        (Add, _) => "+",
        (Sub, _) => "-",
        (Mul, [left, right]) if composite(left) || composite(right) => "*",
        (Div, [left, right]) if composite(left) && ops::number(right)? != 0.0 => "/",
        (Max, _) => "max",
        (Clamp, _) => "clamp",
        _ => return None,
    };
    CalcLengths::compose(operator, args)
}

#[cfg(test)]
fn is_calc_text(value: &UiValue) -> bool {
    value
        .as_str()
        .is_some_and(|text| text.starts_with("calc(") && text.ends_with(')'))
}

pub(crate) fn valid_calc_length(text: &str) -> bool {
    text.starts_with("calc(") && CalcLengths::is_valid_text(text)
}

#[cfg(test)]
fn length_bounds_inverted(lower: Length, upper: Length) -> bool {
    discriminant(&lower) == discriminant(&upper)
        && ops::dimension(lower)
            .zip(ops::dimension(upper))
            .is_some_and(|((lower, _), (upper, _))| lower > upper)
}

#[cfg(test)]
fn arithmetic_fault(op: &ExprOp, args: &[UiValue]) -> Option<EvalFault> {
    let magnitude = |value: &UiValue| match value {
        UiValue::Length(length) => ops::dimension(*length).map(|(value, _)| value),
        UiValue::U64(value) => Some(*value as f64),
        value => ops::number(value),
    };
    if let (Div, [left, right]) = (op, args)
        && magnitude(right) == Some(0.0)
        && (magnitude(left).is_some()
            || CalcLengths::is_expression(left)
            || left.as_str().is_some_and(valid_calc_length))
    {
        return Some(EvalFault::ZeroDivisor);
    }
    if args.iter().any(|arg| magnitude(arg).is_none()) {
        return None;
    }
    if let (Clamp, [_, lower, upper]) = (op, args) {
        let inverted = match (lower, upper) {
            (UiValue::Length(lower), UiValue::Length(upper)) => {
                length_bounds_inverted(*lower, *upper)
            }
            _ => ops::numeric_order(lower, upper).is_some_and(|order| order.is_gt()),
        };
        return inverted.then_some(EvalFault::InvertedClamp);
    }
    if matches!(op, Add | Sub | Mul | Div) {
        return Some(
            if args
                .iter()
                .all(|arg| matches!(arg, UiValue::I64(_) | UiValue::U64(_)))
            {
                EvalFault::IntegerOverflow
            } else {
                EvalFault::NonFinite
            },
        );
    }
    None
}

fn encode_length(length: Length) -> Option<String> {
    let (amount, suffix) = match length {
        Length::Px(value) => (value, "px"),
        Length::Percent(value) => (value, "%"),
        Length::Vw(value) => (value, "vw"),
        Length::Vh(value) => (value, "vh"),
        Length::Vmin(value) => (value, "vmin"),
        Length::Vmax(value) => (value, "vmax"),
        Length::Rem(value) => (value, "rem"),
        _ => return None,
    };
    amount.is_finite().then(|| format!("{amount}{suffix}"))
}

fn encode_track(value: &UiValue, flex: bool, compound: bool) -> Option<String> {
    match value {
        UiValue::Length(Length::Auto) => return Some("auto".into()),
        UiValue::Length(length) if nonnegative_length(*length) => return encode_length(*length),
        UiValue::List(_) => return CalcLengths::expression_text(value),
        _ => {}
    }
    let text = value.as_str()?;
    if track_keyword(text) || flex && fraction(text) || valid_calc_length(text) {
        return Some(text.to_owned());
    }
    if !compound {
        return None;
    }
    let (low, high) = minmax_bounds(text)?;
    let breadth = |text: &str, flex| {
        let value = crate::blueprint::literal_string(text)
            .flatten()
            .unwrap_or_else(|| UiValue::Str(text.into()));
        encode_track(&value, flex, false)
    };
    Some(format!(
        "minmax({}, {})",
        breadth(low, false)?,
        breadth(high, true)?
    ))
}

/// Adapts the typed track list to Core's grid property input.
pub(crate) fn encode_grid_tracks(value: &UiValue, max_bytes: usize) -> Result<UiValue, EvalError> {
    let tracks: &[UiValue] = match value {
        UiValue::List(_) if CalcLengths::has_expression_tag(value) => std::slice::from_ref(value),
        UiValue::List(tracks) => tracks,
        UiValue::Null => return Ok(UiValue::Null),
        UiValue::Str(text) if text.len() <= max_bytes => return Ok(value.clone()),
        UiValue::Str(_) => return Err(EvalError::StringLimit),
        _ => return Err(EvalError::InvalidOperand),
    };
    if tracks.len() > 1024 {
        return Err(EvalError::InvalidOperand);
    }
    let mut text = String::new();
    for track in tracks.iter() {
        let track = encode_track(track, true, true).ok_or(EvalError::InvalidOperand)?;
        let separator = usize::from(!text.is_empty());
        if text
            .len()
            .saturating_add(separator)
            .saturating_add(track.len())
            > max_bytes
        {
            return Err(EvalError::StringLimit);
        }
        if separator != 0 {
            text.push(' ');
        }
        text.push_str(&track);
    }
    Ok(if text.is_empty() {
        UiValue::Null
    } else {
        UiValue::from(text)
    })
}

fn fraction(text: &str) -> bool {
    text.strip_suffix("fr")
        .and_then(|value| value.parse::<f32>().ok())
        .is_some_and(|value| value.is_finite() && value >= 0.0)
}

fn minmax_bounds(text: &str) -> Option<(&str, &str)> {
    let args = text.strip_prefix("minmax(")?.strip_suffix(')')?;
    let mut depth = 0_usize;
    let comma = args.find(|ch| match ch {
        '(' => {
            depth += 1;
            false
        }
        ')' => {
            depth = depth.saturating_sub(1);
            false
        }
        ',' => depth == 0,
        _ => false,
    })?;
    Some((args[..comma].trim(), args[comma + 1..].trim()))
}

fn nonnegative_length(length: Length) -> bool {
    ops::dimension(length).is_some_and(|(amount, _)| amount >= 0.0)
}

fn track_keyword(text: &str) -> bool {
    matches!(text, "auto" | "min-content" | "max-content")
}

/// Checks the two string representations emitted for typed grid tracks.
pub(crate) fn valid_track_text(text: &str) -> bool {
    let breadth = |text, flex| {
        track_keyword(text)
            || flex && fraction(text)
            || valid_calc_length(text)
            || matches!(
                crate::blueprint::literal_string(text).flatten(),
                Some(UiValue::Length(length)) if nonnegative_length(length)
            )
    };
    fraction(text)
        || valid_calc_length(text)
        || minmax_bounds(text).is_some_and(|(low, high)| breadth(low, false) && breadth(high, true))
}

#[cfg(test)]
mod tests {
    use super::{EvalError, ExprOp::*, Intrinsic, UiValue, encode_grid_tracks};
    use crate::{
        expr::{CompiledExpr, EvalScratch},
        value::ValueSlots,
    };
    use fret_core::layout::{CalcLengths, Length};
    use smallvec::smallvec;

    #[test]
    fn mixed_length_bytecode_uses_zero_string_budget() {
        let eval = |expr: CompiledExpr| {
            expr.evaluate_limited(
                ValueSlots::dense(&[]),
                None,
                &mut EvalScratch::default(),
                None,
                0,
            )
        };
        let mixed = CompiledExpr::stack(smallvec![
            Literal(Length::Percent(50.0).into()),
            Literal(Length::Px(12.0).into()),
            IntrinsicCall(Intrinsic::Checked(&Sub)),
        ]);
        let mixed_value = eval(mixed.clone()).unwrap();
        assert!(CalcLengths::is_expression(&mixed_value));
        assert!(mixed_value.strings_fit(0));

        let nested = CompiledExpr::stack(smallvec![
            Literal(Length::Px(40.0).into()),
            mixed.into_operand(),
            Literal(2_i64.into()),
            IntrinsicCall(Intrinsic::Checked(&Mul)),
            Literal(Length::Rem(1.0).into()),
            IntrinsicCall(Intrinsic::Checked(&Max)),
            Literal(Length::Px(120.0).into()),
            IntrinsicCall(Intrinsic::Checked(&Clamp)),
        ]);
        let value = eval(nested).unwrap();
        assert!(CalcLengths::is_expression(&value));
        assert!(value.strings_fit(0));
        assert_eq!(
            eval(CompiledExpr::literal(UiValue::from("x"))),
            Err(EvalError::StringLimit)
        );
    }

    #[test]
    fn a_calc_program_can_supply_one_grid_track() {
        let value = CalcLengths::compose(
            "+",
            &[Length::Percent(25.0).into(), Length::Px(12.0).into()],
        )
        .unwrap();
        let text = "calc(25% + 12px)";
        assert_eq!(encode_grid_tracks(&value, text.len()), Ok(text.into()));
        assert_eq!(encode_grid_tracks(&value, 0), Err(EvalError::StringLimit));
    }
}
