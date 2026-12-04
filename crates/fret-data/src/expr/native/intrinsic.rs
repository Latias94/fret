use super::super::{
    EvalError, NativeExprOptions, ScanCost, UiValue, ValueKind,
    ops::{self, ExprOp, ExprOp::*},
};
use fret_core::{ClipPath, layout::Length};
use fret_render::{MAX_CLIP_POLYGON_VERTICES, MAX_GRADIENT_STOPS};
use smallvec::SmallVec;
use smol_str::SmolStr;
use std::{cell::Cell, fmt::Write, mem::discriminant, sync::Arc};

#[derive(Debug, Clone, PartialEq)]
pub(in crate::expr) enum Intrinsic {
    Checked(&'static ExprOp),
    FilterContains { max_items: usize, max_bytes: usize },
    List(usize),
    Record(Arc<[SmolStr]>),
    Repeat,
    Minmax,
    Polygon(usize),
    Gradient { linear: bool, stops: usize },
    TextEffect { name: &'static str, count: usize },
}

impl Intrinsic {
    pub(super) fn named(
        name: &str,
        count: usize,
        profile: NativeExprOptions<'_>,
    ) -> Result<Self, &'static str> {
        let call = match name {
            "min" | "max" | "clamp" | "abs" | "round" | "floor" | "ceil" | "lerp" | "len"
            | "contains" | "lower" | "trim" | "alpha" | "with_alpha" | "mix" => {
                Self::Checked(ExprOp::named(name)?)
            }
            "filter_contains" => Self::FilterContains {
                max_items: profile.max_filter_items,
                max_bytes: profile.max_filter_bytes,
            },
            "repeat" => Self::Repeat,
            "minmax" => Self::Minmax,
            "polygon" if (3..=MAX_CLIP_POLYGON_VERTICES).contains(&count) => Self::Polygon(count),
            "linear_gradient" if (3..=1 + MAX_GRADIENT_STOPS).contains(&count) => Self::Gradient {
                linear: true,
                stops: count - 1,
            },
            "radial_gradient" if (2..=MAX_GRADIENT_STOPS).contains(&count) => Self::Gradient {
                linear: false,
                stops: count,
            },
            "wave" => Self::TextEffect {
                name: "wave",
                count: 3,
            },
            "shake" => Self::TextEffect {
                name: "shake",
                count: if count == 3 { 3 } else { 2 },
            },
            "jitter" => Self::TextEffect {
                name: "jitter",
                count: 2,
            },
            "polygon" | "linear_gradient" | "radial_gradient" => {
                return Err("invalid Native constructor arity");
            }
            _ => return Err("unknown Native intrinsic"),
        };
        if call.arity() != count {
            return Err("invalid Native intrinsic arity");
        }
        Ok(call)
    }

    pub(in crate::expr) fn arity(&self) -> usize {
        match self {
            Self::Checked(op) => op.arity(),
            Self::FilterContains { .. } => 3,
            Self::List(count) | Self::Polygon(count) | Self::TextEffect { count, .. } => *count,
            Self::Record(names) => names.len(),
            Self::Repeat | Self::Minmax => 2,
            Self::Gradient { linear, stops } => stops + usize::from(*linear),
        }
    }

    pub(in crate::expr) fn result_kind(&self, operands: &[Option<ValueKind>]) -> Option<ValueKind> {
        match self {
            Self::Checked(Min | Max) if operands.contains(&Some(ValueKind::Length)) => {
                Some(ValueKind::Length)
            }
            Self::Checked(op) => op.result_kind(operands),
            Self::FilterContains { .. } => Some(ValueKind::List),
            Self::List(_) => Some(ValueKind::List),
            Self::Record(_) => Some(ValueKind::Object),
            _ => Some(ValueKind::Str),
        }
    }

    pub(in crate::expr) fn evaluate(
        &self,
        args: &[UiValue],
        max_bytes: usize,
        scan: &Cell<ScanCost>,
    ) -> Result<UiValue, EvalError> {
        use UiValue::{I64, List, Null, Object, Str};
        if args
            .iter()
            .any(|arg| arg.as_str().is_some_and(|text| text.len() > max_bytes))
        {
            return Err(EvalError::StringLimit);
        }
        let value = match self {
            Self::Checked(Len) if matches!(args, [Null]) => I64(0),
            Self::FilterContains { .. } if matches!(args, [Null, Str(_), Str(_)]) => Null,
            Self::FilterContains {
                max_items,
                max_bytes: scan_bytes,
            } => {
                return filter_contains(
                    args,
                    scan,
                    ScanCost {
                        items: *max_items,
                        bytes: (*scan_bytes).min(max_bytes),
                    },
                );
            }
            Self::Checked(Neg) if matches!(args, [UiValue::U64(_)]) => {
                return Err(EvalError::InvalidNativeOperand);
            }
            Self::Checked(Lower) => match args {
                [Str(text)] => return bounded_lower(text, max_bytes).map(|text| Str(text.into())),
                _ => return Err(EvalError::InvalidNativeOperand),
            },
            Self::Checked(op) => {
                if op.inexact_unsigned_operand(args) {
                    return Err(EvalError::InexactUnsigned);
                }
                if let Some(value) = length_compare(op, args) {
                    return Ok(value);
                }
                let value = op.evaluate(args);
                if value == Null {
                    return Err(EvalError::InvalidNativeOperand);
                }
                value
            }
            Self::List(_) => List(Arc::from(args)),
            Self::Record(names) => Object(Arc::new(
                names.iter().cloned().zip(args.iter().cloned()).collect(),
            )),
            _ => self
                .encode_constructor(args)
                .map(|text| Str(text.into()))
                .ok_or(EvalError::InvalidNativeOperand)?,
        };
        if value.as_str().is_some_and(|text| text.len() > max_bytes) {
            return Err(EvalError::StringLimit);
        }
        Ok(value)
    }

    fn encode_constructor(&self, args: &[UiValue]) -> Option<String> {
        match (self, args) {
            (Self::Repeat, [count, track]) => {
                let count = count
                    .as_u64()
                    .or_else(|| u64::try_from(count.as_i64()?).ok())?;
                if !(1..=1024).contains(&count) {
                    return None;
                }
                let track = encode_track(track, true, true)?;
                Some(format!("repeat({count}, {track})"))
            }
            (Self::Minmax, [min, max]) => {
                let min = encode_track(min, false, false)?;
                let max = encode_track(max, true, false)?;
                Some(format!("minmax({min}, {max})"))
            }
            (Self::Polygon(_), _) => polygon(args),
            (Self::Gradient { linear: true, .. }, [angle, stops @ ..]) => {
                let angle = scalar(angle)?;
                gradient(format!("linear-gradient({angle}rad, "), stops)
            }
            (Self::Gradient { linear: false, .. }, _) => gradient("radial-gradient(".into(), args),
            (Self::TextEffect { name, .. }, _) => text_effect(name, args),
            _ => None,
        }
    }
}

fn length_compare(op: &ExprOp, args: &[UiValue]) -> Option<UiValue> {
    use UiValue::{Bool, F64, I64, Length as Dimension, U64};
    let ([left, right], Lt | Le | Gt | Ge | Min | Max) = (args, op) else {
        return None;
    };
    let compatible = match (left, right) {
        (Dimension(left), Dimension(right)) => discriminant(left) == discriminant(right),
        (Dimension(Length::Px(_)), F64(_) | I64(_) | U64(_))
        | (F64(_) | I64(_) | U64(_), Dimension(Length::Px(_))) => true,
        _ => false,
    };
    if !compatible {
        return None;
    }
    let measure = |value: &UiValue| match value {
        Dimension(length) => ops::dimension(*length).map(|(number, _)| number),
        value => ops::number(value),
    };
    let (lhs, rhs) = (measure(left)?, measure(right)?);
    Some(match op {
        Lt => Bool(lhs < rhs),
        Le => Bool(lhs <= rhs),
        Gt => Bool(lhs > rhs),
        Ge => Bool(lhs >= rhs),
        Min | Max => {
            let (selected, magnitude) = if matches!(op, Min) == (lhs <= rhs) {
                (left, lhs)
            } else {
                (right, rhs)
            };
            if matches!(selected, Dimension(_)) {
                selected.clone()
            } else {
                let pixels = magnitude as f32;
                if !pixels.is_finite() {
                    return None;
                }
                Dimension(Length::Px(pixels))
            }
        }
        _ => return None,
    })
}

fn filter_contains(
    args: &[UiValue],
    scan: &Cell<ScanCost>,
    limits: ScanCost,
) -> Result<UiValue, EvalError> {
    use UiValue::{List, Str};
    let [List(items), Str(field), Str(query)] = args else {
        return Err(EvalError::InvalidNativeOperand);
    };
    let query = query.trim();
    if query.is_empty() {
        return Ok(List(Arc::clone(items)));
    }
    let mut cost = scan.get().charge(items.len(), 0, limits)?;
    let mut lower = |source| {
        let text = bounded_lower(source, limits.bytes)?;
        cost = cost.charge(0, text.len(), limits)?;
        Ok::<_, EvalError>(text)
    };
    let query = lower(query)?;
    let mut matches = Vec::new();
    for item in items.iter() {
        if let Some(text) = item
            .as_object()
            .and_then(|record| record.get(field.as_ref()))
            .and_then(UiValue::as_str)
            && lower(text)?.contains(&query)
        {
            matches.push(item.clone());
        }
    }
    scan.set(cost);
    Ok(List(matches.into()))
}

fn bounded_lower(source: &str, max_bytes: usize) -> Result<String, EvalError> {
    if source.len() > max_bytes {
        return Err(EvalError::StringLimit);
    }
    let text = source.to_lowercase();
    if text.len() > max_bytes {
        return Err(EvalError::StringLimit);
    }
    Ok(text)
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
    if let UiValue::Length(length) = value {
        let (amount, _) = ops::dimension(*length)?;
        return (amount >= 0.0).then(|| encode_length(*length)).flatten();
    }
    let text = value.as_str()?;
    match text {
        "auto" | "min-content" | "max-content" => Some(text.to_owned()),
        _ if flex
            && text
                .strip_suffix("fr")
                .and_then(|value| value.parse::<f32>().ok())
                .is_some_and(|value| value.is_finite() && value >= 0.0) =>
        {
            Some(text.to_owned())
        }
        _ if compound => {
            let (low, high) = text
                .strip_prefix("minmax(")?
                .strip_suffix(')')?
                .split_once(',')?;
            let breadth = |text: &str, flex| {
                let text = text.trim();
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
        _ => None,
    }
}

fn polygon(args: &[UiValue]) -> Option<String> {
    let mut points = SmallVec::<[[Length; 2]; MAX_CLIP_POLYGON_VERTICES]>::new();
    for point in args {
        let [UiValue::Length(x), UiValue::Length(y)] = point.as_list()? else {
            return None;
        };
        points.push([*x, *y]);
    }
    ClipPath::polygon(&points)?;
    let mut text = String::from("polygon(");
    for (index, &[x, y]) in points.iter().enumerate() {
        if index != 0 {
            text.push_str(", ");
        }
        write!(text, "{} {}", encode_length(x)?, encode_length(y)?).ok()?;
    }
    text.push(')');
    Some(text)
}

fn scalar(value: &UiValue) -> Option<f32> {
    let value = ops::number(value)? as f32;
    value.is_finite().then_some(value)
}

fn gradient(mut text: String, stops: &[UiValue]) -> Option<String> {
    let mut previous_offset = 0.0;
    for (index, stop) in stops.iter().enumerate() {
        if index != 0 {
            text.push_str(", ");
        }
        let (color, offset) = match stop.as_list() {
            Some([color, UiValue::Length(Length::Percent(percent))]) => {
                (color.as_color()?, Some(percent / 100.0))
            }
            Some([color, offset]) => (color.as_color()?, Some(scalar(offset)?)),
            None => (stop.as_color()?, None),
            _ => return None,
        };
        let channels = color.to_array();
        if !channels
            .into_iter()
            .all(|channel| (0.0..=1.0).contains(&channel))
        {
            return None;
        }
        let [r, g, b] = [color.r, color.g, color.b].map(|linear| {
            let srgb = if linear <= 0.0031308 {
                12.92 * linear
            } else {
                1.055 * linear.powf(1.0 / 2.4) - 0.055
            };
            srgb.clamp(0.0, 1.0) * 255.0
        });
        write!(text, "rgb({r} {g} {b} / {})", color.a).ok()?;
        if let Some(offset) = offset {
            if !(previous_offset..=1.0).contains(&offset) {
                return None;
            }
            write!(text, " {offset}").ok()?;
            previous_offset = offset;
        }
    }
    text.push(')');
    Some(text)
}

fn text_effect(name: &str, args: &[UiValue]) -> Option<String> {
    let mut text = format!("{name}(");
    for (index, arg) in args.iter().enumerate() {
        let value = scalar(arg)?;
        if name == "jitter" && index == 1 && value < 0.0 {
            return None;
        }
        if index != 0 {
            text.push_str(", ");
        }
        write!(text, "{value}").ok()?;
    }
    text.push(')');
    Some(text)
}
