use super::super::{
    EvalError, EvalFault, ExprOptions, ScanCost, UiValue, ValueKind,
    ops::{self, ExprOp, ExprOp::*},
};
use super::{
    ArgNames, CompiledExpr, K, Lowerer, Ops, Parsed, SyntaxNode, error, expression, ident,
};
use crate::patch::rich_text::{self, SpanStyle};
use fret_core::text::TextSpan;
use fret_core::{ClipPath, layout::Length};
use fret_render::Color;
use fret_render::{MAX_CLIP_POLYGON_VERTICES, MAX_GRADIENT_STOPS, oklab_to_linear_srgb};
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
    GridTracks,
    Span(usize),
    Polygon(usize),
    Gradient { linear: bool, stops: usize },
    Color(ColorSpace, usize),
    TextEffect { name: &'static str, count: usize },
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub(in crate::expr) enum ColorSpace {
    Linear,
    P3,
    Lab,
    Lch { radians: bool },
}

impl Intrinsic {
    pub(in crate::expr) fn named(
        name: &str,
        count: usize,
        profile: ExprOptions<'_>,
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
            "span" if (1..=2).contains(&count) => Self::Span(count),
            "polygon" if (3..=MAX_CLIP_POLYGON_VERTICES).contains(&count) => Self::Polygon(count),
            "linear_gradient" if (3..=1 + MAX_GRADIENT_STOPS).contains(&count) => Self::Gradient {
                linear: true,
                stops: count - 1,
            },
            "radial_gradient" if (2..=MAX_GRADIENT_STOPS).contains(&count) => Self::Gradient {
                linear: false,
                stops: count,
            },
            "oklab" if (3..=4).contains(&count) => Self::Color(ColorSpace::Lab, count),
            "oklch" if (3..=4).contains(&count) => {
                Self::Color(ColorSpace::Lch { radians: false }, count)
            }
            "display_p3" if (3..=4).contains(&count) => Self::Color(ColorSpace::P3, count),
            "linear_rgba" if count == 4 => Self::Color(ColorSpace::Linear, count),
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
            "polygon" | "linear_gradient" | "radial_gradient" | "span" => {
                return Err("invalid constructor arity");
            }
            _ => return Err("unknown intrinsic"),
        };
        if call.arity() != count {
            return Err("invalid intrinsic arity");
        }
        Ok(call)
    }

    pub(in crate::expr) fn arity(&self) -> usize {
        match self {
            Self::Checked(op) => op.arity(),
            Self::FilterContains { .. } => 3,
            Self::List(count)
            | Self::Polygon(count)
            | Self::Span(count)
            | Self::TextEffect { count, .. }
            | Self::Color(_, count) => *count,
            Self::Record(names) => names.len(),
            Self::Repeat | Self::Minmax => 2,
            Self::GridTracks => 1,
            Self::Gradient { linear, stops } => stops + usize::from(*linear),
        }
    }

    pub(in crate::expr) fn result_kind(&self, operands: &[Option<ValueKind>]) -> Option<ValueKind> {
        match self {
            Self::Checked(Min | Max | Clamp) if operands.contains(&Some(ValueKind::Length)) => {
                Some(ValueKind::Length)
            }
            Self::Checked(op) => op.result_kind(operands),
            Self::FilterContains { .. } => Some(ValueKind::List),
            Self::List(_) => Some(ValueKind::List),
            Self::Record(_) | Self::Span(_) => Some(ValueKind::Object),
            Self::Color(..) => Some(ValueKind::Color),
            _ => Some(ValueKind::Str),
        }
    }

    pub(in crate::expr) fn evaluate(
        &self,
        args: &[UiValue],
        max_bytes: usize,
        scan: &Cell<ScanCost>,
        scan_limit: ScanCost,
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
                    scan_limit.tightened(ScanCost {
                        items: *max_items,
                        bytes: (*scan_bytes).min(max_bytes),
                    }),
                );
            }
            Self::Checked(Neg) if matches!(args, [UiValue::U64(_)]) => {
                return Err(EvalError::InvalidOperand);
            }
            Self::Checked(Lower) => match args {
                [Str(text)] => return bounded_lower(text, max_bytes).map(|text| Str(text.into())),
                _ => return Err(EvalError::InvalidOperand),
            },
            Self::Checked(op) => {
                if op.inexact_unsigned_operand(args) {
                    return Err(EvalError::InexactUnsigned);
                }
                if let (Clamp, [UiValue::Length(lower), _, UiValue::Length(upper)]) = (op, args)
                    && length_bounds_inverted(*lower, *upper)
                {
                    return Err(EvalError::Arithmetic(EvalFault::InvertedClamp));
                }
                if let Some(value) = length_compare(op, args).or_else(|| length_calc(op, args)) {
                    return Ok(value);
                }
                let value = op.evaluate(args);
                if value == Null {
                    return Err(arithmetic_fault(op, args)
                        .map_or(EvalError::InvalidOperand, EvalError::Arithmetic));
                }
                value
            }
            Self::List(_) => List(Arc::from(args)),
            Self::Record(names) => Object(Arc::new(
                names.iter().cloned().zip(args.iter().cloned()).collect(),
            )),
            Self::Span(_) => rich_text::span(args)?,
            Self::GridTracks => return encode_grid_tracks(&args[0], max_bytes),
            Self::Color(space, _) => {
                UiValue::Color(space.convert(args).ok_or(EvalError::InvalidOperand)?)
            }
            _ => self
                .encode_constructor(args)
                .map(|text| Str(text.into()))
                .ok_or(EvalError::InvalidOperand)?,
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

impl<R, T, D> Lowerer<'_, R, T, D>
where
    R: FnMut(&str) -> super::Access,
    T: FnMut(&str) -> Option<super::ExprType>,
    D: FnMut(&SyntaxNode) -> Option<super::MatchDomain>,
{
    pub(super) fn span(
        &mut self,
        node: &SyntaxNode,
        args: &[SyntaxNode],
        depth: usize,
    ) -> Parsed<CompiledExpr> {
        let [text, styles @ ..] = args else {
            return Err(error(node, "span requires a positional String argument"));
        };
        if text.kind() == K::RecordField {
            return Err(error(text, "span requires a positional String argument"));
        }
        let value = self.lower(text, depth)?;
        if self
            .result_type(&value)
            .is_some_and(|ty| ty.kind != ValueKind::Str || ty.nullable)
        {
            return Err(error(text, "span text must be a non-null String"));
        }
        let mut ops = Ops::new();
        ops.push(value.into_operand());
        let mut names = ArgNames::new();
        for arg in styles {
            if arg.kind() != K::RecordField {
                return Err(error(arg, "span styles require named arguments"));
            }
            let key = ident(arg)?;
            let name = key.text();
            let style = SpanStyle::named(name).ok_or_else(|| error(arg, "unknown span style"))?;
            if names.iter().any(|existing| existing == name) {
                return Err(error(arg, "duplicate span style"));
            }
            let value = self.lower(&expression(arg)?, depth)?;
            if self
                .result_type(&value)
                .is_some_and(|ty| !style.accepts(ty.kind) || ty.nullable)
                || value
                    .constant()
                    .is_some_and(|value| style.apply(&mut TextSpan::default(), value).is_none())
            {
                return Err(error(arg, "invalid value for span style"));
            }
            names.push(name.into());
            ops.push(value.into_operand());
        }
        let count = if names.is_empty() {
            1
        } else {
            ops.push(IntrinsicCall(Intrinsic::Record(names.into_vec().into())));
            2
        };
        ops.push(IntrinsicCall(Intrinsic::Span(count)));
        Ok(CompiledExpr::stack(ops))
    }
}

impl ColorSpace {
    fn convert(self, args: &[UiValue]) -> Option<Color> {
        let [a, b, c, alpha @ ..] = args else {
            return None;
        };
        let alpha = match alpha {
            [] => 1.0,
            [alpha] => scalar(alpha)?,
            _ => return None,
        };
        if !(0.0..=1.0).contains(&alpha) {
            return None;
        }
        let [a, b, c] = [ops::number(a)?, ops::number(b)?, ops::number(c)?];
        let rgb = match self {
            Self::Linear => [a, b, c],
            Self::Lab => oklab_to_linear_srgb([a, b, c]),
            Self::Lch { radians } => {
                let hue = if radians { c } else { c.to_radians() };
                oklab_to_linear_srgb([a, b * hue.cos(), b * hue.sin()])
            }
            Self::P3 => {
                let [r, g, b] = [a, b, c].map(|v| {
                    let magnitude = v.abs();
                    v.signum()
                        * if magnitude <= 0.04045 {
                            magnitude / 12.92
                        } else {
                            ((magnitude + 0.055) / 1.055).powf(2.4)
                        }
                });
                [
                    1.224940176 * r - 0.224940176 * g,
                    -0.042056955 * r + 1.042056955 * g,
                    -0.019637555 * r - 0.078636046 * g + 1.098273601 * b,
                ]
            }
        };
        let [r, g, b] = rgb.map(|channel| channel as f32);
        [r, g, b]
            .iter()
            .all(|channel| channel.is_finite())
            .then_some(Color::from_linear(r, g, b, alpha))
    }
}

fn length_calc(op: &ExprOp, args: &[UiValue]) -> Option<UiValue> {
    let is_length = |value: &UiValue| matches!(value, UiValue::Length(_)) || is_calc(value);
    if !args.iter().any(is_length) {
        return None;
    }
    let component = |value: &UiValue| match value {
        UiValue::Length(length) => encode_length(*length),
        UiValue::Str(text) => text
            .strip_prefix("calc(")?
            .strip_suffix(')')
            .map(|s| format!("({s})")),
        value => ops::number(value).map(|n| n.to_string()),
    };
    let value = match (op, args) {
        (Add | Sub, [left, right]) if is_length(left) && is_length(right) => {
            if matches!((left, right), (UiValue::Length(a), UiValue::Length(b)) if discriminant(a) == discriminant(b))
            {
                return None;
            }
            let sign = if matches!(op, Add) { '+' } else { '-' };
            format!("{} {sign} {}", component(left)?, component(right)?)
        }
        (Mul | Div, [left, right])
            if is_length(left) != is_length(right)
                && (matches!(op, Mul) || is_length(left) && ops::number(right)? != 0.0)
                && (left.as_str().is_some() || right.as_str().is_some()) =>
        {
            let sign = if matches!(op, Mul) { '*' } else { '/' };
            format!("{} {sign} {}", component(left)?, component(right)?)
        }
        (Min | Max | Clamp, _) if args.iter().all(is_length) => {
            let function = match op {
                Min => "min",
                Max => "max",
                _ => "clamp",
            };
            let args = args.iter().map(component).collect::<Option<Vec<_>>>()?;
            format!("{function}({})", args.join(", "))
        }
        _ => return None,
    };
    Some(UiValue::Str(format!("calc({value})").into()))
}

fn is_calc(value: &UiValue) -> bool {
    value
        .as_str()
        .is_some_and(|text| text.starts_with("calc(") && text.ends_with(')'))
}

pub(crate) fn valid_calc_length(text: &str) -> bool {
    text.starts_with("calc(")
        && fret_core::tree::NodeStyle::default()
            .calc_length(text)
            .is_some()
}

pub(crate) fn valid_track_bound(value: &UiValue, flex: bool) -> bool {
    encode_track(value, flex, false).is_some()
}

fn length_bounds_inverted(lower: Length, upper: Length) -> bool {
    discriminant(&lower) == discriminant(&upper)
        && ops::dimension(lower)
            .zip(ops::dimension(upper))
            .is_some_and(|((lower, _), (upper, _))| lower > upper)
}

fn arithmetic_fault(op: &ExprOp, args: &[UiValue]) -> Option<EvalFault> {
    let magnitude = |value: &UiValue| match value {
        UiValue::Length(length) => ops::dimension(*length).map(|(value, _)| value),
        UiValue::U64(value) => Some(*value as f64),
        value => ops::number(value),
    };
    if let (Div | Rem, [left, right]) = (op, args)
        && (is_calc(left) || magnitude(left).is_some())
        && magnitude(right) == Some(0.0)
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
            _ => Gt.evaluate(&[lower.clone(), upper.clone()]) == UiValue::Bool(true),
        };
        return inverted.then_some(EvalFault::InvertedClamp);
    }
    if matches!(op, Add | Sub | Mul | Div | Rem | Neg | Abs | Lerp) {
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
        return Err(EvalError::InvalidOperand);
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
    match value {
        UiValue::Length(Length::Auto) => return Some("auto".into()),
        UiValue::Length(length) if nonnegative_length(*length) => return encode_length(*length),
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
    let tracks = match value {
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
    let (low, high) = text
        .strip_prefix("minmax(")?
        .strip_suffix(')')?
        .split_once(',')?;
    Some((low.trim(), high.trim()))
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
        if !channels.into_iter().all(f32::is_finite) {
            return None;
        }
        write!(
            text,
            "linear-rgba({} {} {} / {})",
            color.r, color.g, color.b, color.a
        )
        .ok()?;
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
