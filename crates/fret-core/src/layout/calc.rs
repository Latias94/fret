use std::{cell::Cell, fmt, fmt::Write, sync::Arc};

use slotmap::Key;
use smallvec::SmallVec;
use taffy::style::{CalcHandle, LengthPercentage};

use super::{Direction, Length, UnitFlags, ViewportMetrics};
use crate::{NodeId, UiValue};

const MAX_OPS: usize = 128;
// Local IDs fit in the index portion of a Taffy handle. This tag is outside that range.
// A tagged list's remaining cells encode a postfix sequence of lengths, scalars and opcodes.
const EXPRESSION_TAG: u32 = u32::MAX;
type Ops = SmallVec<[Op; 16]>;

/// An expression index local to the [`crate::NodeStyle`] that created it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
pub struct CalcId(u32);

/// The expression table owned by an authored style. Use `NodeStyle::apply_property` to add lengths.
#[derive(Debug, Default, Clone, PartialEq)]
pub struct CalcLengths(Vec<Option<Arc<Expression>>>);

#[derive(Clone, Copy)]
pub(super) struct LengthContext<'a> {
    pub(super) viewport: ViewportMetrics,
    pub(super) direction: Direction,
    pub(super) units: &'a Cell<UnitFlags>,
    pub(super) calcs: Option<(NodeId, &'a CalcLengths)>,
}

impl LengthContext<'_> {
    pub(super) fn calc(self, id: CalcId, non_negative: bool) -> LengthPercentage {
        let Some((node, calcs)) = self.calcs else {
            return LengthPercentage::length(0.0);
        };
        let Some(expr) = calcs.get(id) else {
            return LengthPercentage::length(0.0);
        };
        self.units.set(self.units.get() | expr.units);
        if expr.percent {
            LengthPercentage::calc(CalcHandle::from_bits(
                (u64::from(node_index(node)) << 32)
                    | u64::from(crate::runtime::encode_calc_handle(id.0, non_negative)),
            ))
        } else {
            LengthPercentage::length(super::node::solver_length(
                expr.resolve(self.viewport, 0.0),
                non_negative,
            ))
        }
    }
}

pub(super) fn node_index(node: NodeId) -> u32 {
    node.data().as_ffi() as u32
}

pub(super) fn decode(handle: CalcHandle) -> Option<(u32, CalcId, bool)> {
    let bits = handle.to_bits();
    let (non_negative, index) = crate::runtime::decode_calc_handle(bits as u32)?;
    Some(((bits >> 32) as u32, CalcId(index as u32), non_negative))
}

impl CalcLengths {
    /// Identifies the reserved calc carrier, including malformed programs.
    pub fn has_expression_tag(value: &UiValue) -> bool {
        expression_cells(value).is_some()
    }

    /// Returns whether a value carries a well-formed, layout-independent length program.
    pub fn is_expression(value: &UiValue) -> bool {
        Self::expression_op_count(value).is_some()
    }

    /// Validates a length program and returns the instruction count for admission budgets.
    pub fn expression_op_count(value: &UiValue) -> Option<usize> {
        let ops = expression_ops(value)?;
        let count = ops.len();
        (inspect(ops)?.result == Dimension::Length).then_some(count)
    }

    /// Checks the expression syntax accepted by `NodeStyle::calc_length`.
    pub fn is_valid_text(text: &str) -> bool {
        parse_ops(text).is_some_and(|ops| inspect(ops.into_iter().map(Some)).is_some())
    }

    /// Composes finite lengths, scalars and existing calc operands into a bounded length program.
    /// The operator is one of `+`, `-`, `*`, `/`, `negate`, `min`, `max` or `clamp`.
    /// Clamp takes its lower bound, preferred value and upper bound in that order.
    pub fn compose(operator: &str, operands: &[UiValue]) -> Option<UiValue> {
        let operator = Operator::named(operator)?;
        (operands.len() == operator.arity()).then_some(())?;
        let mut ops = Ops::new();
        let mut dimensions = SmallVec::<[Dimension; 3]>::new();
        for operand in operands {
            let start = ops.len();
            match operand {
                UiValue::List(_) => {
                    let program = expression_ops(operand)?;
                    (start + program.len() < MAX_OPS).then_some(())?;
                    for op in program {
                        ops.push(op?);
                    }
                }
                UiValue::Str(text) if text.starts_with("calc(") && text.ends_with(')') => {
                    let program = parse_ops(text)?;
                    (start + program.len() < MAX_OPS).then_some(())?;
                    ops.extend(program);
                }
                value => ops.push(Op::operand(value)?),
            }
            (ops.len() < MAX_OPS).then_some(())?;
            let info = inspect(ops[start..].iter().copied().map(Some))?;
            if info.result == Dimension::Scalar
                && matches!(operand, UiValue::List(_) | UiValue::Str(_))
            {
                return None;
            }
            dimensions.push(info.result);
        }
        (operator.result(&dimensions)? == Dimension::Length).then_some(())?;
        ops.push(Op::Operator(operator));
        Some(UiValue::List(
            std::iter::once(UiValue::Length(Length::Calc(CalcId(EXPRESSION_TAG))))
                .chain(ops.into_iter().map(Op::encode))
                .collect(),
        ))
    }

    /// Formats a length program for an API that takes CSS-like layout text.
    pub fn expression_text(value: &UiValue) -> Option<String> {
        let (ops, _) = decode_expression(value)?;
        let mut starts = [0; MAX_OPS];
        for (index, op) in ops.iter().enumerate() {
            let mut start = index;
            for _ in 0..op.arity() {
                start = starts[start - 1];
            }
            starts[index] = start;
        }
        let mut text = String::from("calc(");
        write_node(&ops, &starts, ops.len() - 1, 0, &mut text).ok()?;
        text.push(')');
        Some(text)
    }

    pub(crate) fn read(&mut self, value: &UiValue) -> Option<Length> {
        if let Some(length) = value.length() {
            return match length {
                Length::Calc(id) => self.get(id).map(|_| length),
                _ => Some(length),
            };
        }
        if let Some(text) = value.as_str() {
            return self.parse(text);
        }
        let (ops, info) = decode_expression(value)?;
        self.intern(ops, info)
    }

    pub(crate) fn parse(&mut self, text: &str) -> Option<Length> {
        let ops = parse_ops(text)?;
        let info = inspect(ops.iter().copied().map(Some))?;
        self.intern(ops, info)
    }

    fn intern(&mut self, ops: Ops, info: ProgramInfo) -> Option<Length> {
        if let Some(index) = self.0.iter().position(|entry| {
            entry
                .as_deref()
                .is_some_and(|expr| expr.ops.as_ref() == ops.as_slice())
        }) {
            return Some(Length::Calc(CalcId(index as u32)));
        }
        let expr = Expression {
            ops: ops.into_vec().into_boxed_slice(),
            units: info.units,
            percent: info.percent,
        };
        let index = if let Some(index) = self.0.iter().position(Option::is_none) {
            self.0[index] = Some(Arc::new(expr));
            index
        } else {
            let index = self.0.len();
            if index > crate::runtime::CALC_POOL_INDEX_MASK as usize {
                return None;
            }
            self.0.push(Some(Arc::new(expr)));
            index
        };
        Some(Length::Calc(CalcId(index as u32)))
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    pub(crate) fn retain(&mut self, used: &[CalcId]) {
        for (index, expr) in self.0.iter_mut().enumerate() {
            if !used.contains(&CalcId(index as u32)) {
                *expr = None;
            }
        }
        self.0.truncate(
            self.0
                .iter()
                .rposition(Option::is_some)
                .map_or(0, |last| last + 1),
        );
    }

    fn get(&self, id: CalcId) -> Option<&Expression> {
        self.0.get(id.0 as usize)?.as_deref()
    }

    pub(super) fn resolve(&self, id: CalcId, viewport: ViewportMetrics, basis: f32) -> f32 {
        self.get(id)
            .map_or(0.0, |expr| expr.resolve(viewport, basis))
    }
}

#[derive(Debug, Clone, PartialEq)]
struct Expression {
    ops: Box<[Op]>,
    units: UnitFlags,
    percent: bool,
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum Op {
    Length(Length),
    Scalar(f32),
    Operator(Operator),
}

impl Op {
    fn operand(value: &UiValue) -> Option<Self> {
        if let UiValue::Length(length) = value {
            return Some(Self::Length(*length));
        }
        let number = match value {
            UiValue::I64(value) => (*value) as f64,
            value => value.as_f64()?,
        } as f32;
        number.is_finite().then_some(Self::Scalar(number))
    }

    fn decode(value: &UiValue) -> Option<Self> {
        Some(match value {
            UiValue::Length(length) => Self::Length(*length),
            UiValue::F64(number) if f64::from(*number as f32) == *number => {
                Self::Scalar(*number as f32)
            }
            UiValue::I64(code) => {
                Self::Operator(Operator::TABLE.get(usize::try_from(*code).ok()?)?.1)
            }
            _ => return None,
        })
    }

    fn encode(self) -> UiValue {
        match self {
            Self::Length(length) => UiValue::Length(length),
            Self::Scalar(value) => UiValue::F64(f64::from(value)),
            Self::Operator(operator) => UiValue::I64(operator as i64),
        }
    }

    fn arity(self) -> usize {
        match self {
            Self::Operator(operator) => operator.arity(),
            _ => 0,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
#[repr(u8)]
enum Operator {
    Add = 0,
    Subtract = 1,
    Multiply = 2,
    Divide = 3,
    Negate = 4,
    Min = 5,
    Max = 6,
    Clamp = 7,
}

impl Operator {
    const TABLE: [(&str, Self); 8] = [
        ("+", Self::Add),
        ("-", Self::Subtract),
        ("*", Self::Multiply),
        ("/", Self::Divide),
        ("negate", Self::Negate),
        ("min", Self::Min),
        ("max", Self::Max),
        ("clamp", Self::Clamp),
    ];

    fn named(name: &str) -> Option<Self> {
        Self::TABLE
            .iter()
            .find_map(|&(key, op)| (key == name).then_some(op))
    }

    fn arity(self) -> usize {
        match self {
            Self::Negate => 1,
            Self::Clamp => 3,
            _ => 2,
        }
    }

    fn precedence(self) -> u8 {
        match self {
            Self::Add | Self::Subtract => 1,
            Self::Multiply | Self::Divide => 2,
            Self::Negate => 3,
            _ => 4,
        }
    }

    fn result(self, operands: &[Dimension]) -> Option<Dimension> {
        use Dimension::Scalar;
        use Operator::*;
        Some(match (self, operands) {
            (Negate, [value]) => *value,
            (Add | Subtract | Min | Max, [left, right]) if left == right => *left,
            (Multiply, [Scalar, value]) | (Multiply | Divide, [value, Scalar]) => *value,
            (Clamp, [lower, value, upper]) if lower == value && value == upper => *value,
            _ => return None,
        })
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Dimension {
    Scalar,
    Length,
}

fn expression_cells(value: &UiValue) -> Option<&[UiValue]> {
    let [
        UiValue::Length(Length::Calc(CalcId(EXPRESSION_TAG))),
        ops @ ..,
    ] = value.as_list()?
    else {
        return None;
    };
    Some(ops)
}

fn expression_ops(value: &UiValue) -> Option<impl ExactSizeIterator<Item = Option<Op>> + '_> {
    let ops = expression_cells(value)?;
    (2..=MAX_OPS)
        .contains(&ops.len())
        .then(|| ops.iter().map(Op::decode))
}

fn decode_expression(value: &UiValue) -> Option<(Ops, ProgramInfo)> {
    let ops = expression_ops(value)?.collect::<Option<Ops>>()?;
    let info = inspect(ops.iter().copied().map(Some))?;
    (info.result == Dimension::Length).then_some((ops, info))
}

struct ProgramInfo {
    result: Dimension,
    units: UnitFlags,
    percent: bool,
}

fn inspect(ops: impl Iterator<Item = Option<Op>>) -> Option<ProgramInfo> {
    let mut stack = [Dimension::Scalar; MAX_OPS];
    let mut depth = 0_usize;
    let mut units = UnitFlags::empty();
    let mut percent = false;
    for op in ops {
        let result = match op? {
            Op::Length(length) if length.is_finite() => {
                match length {
                    Length::Px(_) => {}
                    Length::Percent(_) => percent = true,
                    Length::Rem(_) => units |= UnitFlags::ROOT_FONT,
                    Length::Vw(_) | Length::Vh(_) | Length::Vmin(_) | Length::Vmax(_) => {
                        units |= UnitFlags::VIEWPORT;
                    }
                    _ => return None,
                }
                Dimension::Length
            }
            Op::Scalar(value) if value.is_finite() => Dimension::Scalar,
            Op::Operator(operator) => {
                let start = depth.checked_sub(operator.arity())?;
                let result = operator.result(&stack[start..depth])?;
                depth = start;
                result
            }
            _ => return None,
        };
        *stack.get_mut(depth)? = result;
        depth += 1;
    }
    (depth == 1).then_some(ProgramInfo {
        result: stack[0],
        units,
        percent,
    })
}

fn parse_ops(text: &str) -> Option<Ops> {
    let text = text.trim();
    let function = ["calc(", "min(", "max(", "clamp("]
        .iter()
        .any(|prefix| text.starts_with(prefix));
    let mut parser = Parser {
        rest: text,
        ops: Ops::new(),
    };
    parser.expression(0, 0)?;
    (parser.rest.trim().is_empty() && (function || parser.ops.len() > 1)).then_some(parser.ops)
}

impl Expression {
    fn resolve(&self, viewport: ViewportMetrics, basis: f32) -> f32 {
        use Operator::*;
        let [width, height] = viewport.size;
        let mut stack = SmallVec::<[f32; MAX_OPS]>::new();
        for &op in &self.ops {
            let value = match op {
                Op::Length(length) => match length {
                    Length::Px(value) => value,
                    Length::Percent(part) => basis * (part / 100.0),
                    Length::Rem(part) => viewport.root_font_size * part,
                    Length::Vw(part) => width * (part / 100.0),
                    Length::Vh(part) => height * (part / 100.0),
                    Length::Vmin(part) => width.min(height) * (part / 100.0),
                    Length::Vmax(part) => width.max(height) * (part / 100.0),
                    _ => return 0.0,
                },
                Op::Scalar(value) => value,
                Op::Operator(Negate) => {
                    let Some(operand) = stack.pop() else {
                        return 0.0;
                    };
                    -operand
                }
                Op::Operator(Clamp) => {
                    let (Some(upper), Some(preferred), Some(lower)) =
                        (stack.pop(), stack.pop(), stack.pop())
                    else {
                        return 0.0;
                    };
                    if lower > upper {
                        return 0.0;
                    }
                    preferred.clamp(lower, upper)
                }
                Op::Operator(operator) => {
                    let (Some(right), Some(left)) = (stack.pop(), stack.pop()) else {
                        return 0.0;
                    };
                    match operator {
                        Add => left + right,
                        Subtract => left - right,
                        Multiply => left * right,
                        Divide => left / right,
                        Min => left.min(right),
                        Max => left.max(right),
                        Negate | Clamp => unreachable!(),
                    }
                }
            };
            if !value.is_finite() {
                return 0.0;
            }
            stack.push(value);
        }
        stack.pop().unwrap_or(0.0)
    }
}

fn write_node(
    ops: &[Op],
    starts: &[usize],
    index: usize,
    precedence: u8,
    text: &mut String,
) -> fmt::Result {
    use Operator::*;
    let operator = match ops[index] {
        Op::Length(length) => {
            let (amount, unit) = match length {
                Length::Px(amount) => (amount, "px"),
                Length::Percent(amount) => (amount, "%"),
                Length::Rem(amount) => (amount, "rem"),
                Length::Vw(amount) => (amount, "vw"),
                Length::Vh(amount) => (amount, "vh"),
                Length::Vmin(amount) => (amount, "vmin"),
                Length::Vmax(amount) => (amount, "vmax"),
                _ => return Err(fmt::Error),
            };
            return write!(text, "{amount}{unit}");
        }
        Op::Scalar(value) => return write!(text, "{value}"),
        Op::Operator(operator) => operator,
    };
    let power = operator.precedence();
    let parens = power < precedence;
    if parens {
        text.push('(');
    }
    let name = Operator::TABLE[operator as usize].0;
    let last = index - 1;
    match operator {
        Negate => {
            text.push('-');
            write_node(ops, starts, last, power, text)?;
        }
        Add | Subtract | Multiply | Divide => {
            write_node(ops, starts, starts[last] - 1, power, text)?;
            write!(text, " {name} ")?;
            write_node(ops, starts, last, power + 1, text)?;
        }
        Min | Max | Clamp => {
            write!(text, "{name}(")?;
            let left = starts[last] - 1;
            if operator == Clamp {
                write_node(ops, starts, starts[left] - 1, 0, text)?;
                text.push_str(", ");
            }
            write_node(ops, starts, left, 0, text)?;
            text.push_str(", ");
            write_node(ops, starts, last, 0, text)?;
            text.push(')');
        }
    }
    if parens {
        text.push(')');
    }
    Ok(())
}

struct Parser<'a> {
    rest: &'a str,
    ops: Ops,
}

impl Parser<'_> {
    fn take(&mut self, prefix: &str) -> bool {
        self.rest = self.rest.trim_start();
        let Some(rest) = self.rest.strip_prefix(prefix) else {
            return false;
        };
        self.rest = rest;
        true
    }

    fn push(&mut self, op: Op) -> Option<()> {
        (self.ops.len() < MAX_OPS).then(|| self.ops.push(op))
    }

    fn expression(&mut self, depth: u8, precedence: u8) -> Option<()> {
        self.primary(depth)?;
        loop {
            let op = match self.rest.trim_start().as_bytes().first() {
                Some(b'+') => Operator::Add,
                Some(b'-') => Operator::Subtract,
                Some(b'*') => Operator::Multiply,
                Some(b'/') => Operator::Divide,
                _ => return Some(()),
            };
            let next = op.precedence();
            if next < precedence {
                return Some(());
            }
            self.rest = &self.rest.trim_start()[1..];
            self.expression(depth + 1, next + 1)?;
            self.push(Op::Operator(op))?;
        }
    }

    fn primary(&mut self, depth: u8) -> Option<()> {
        (depth < 32).then_some(())?;
        if self.take("+") {
            return self.primary(depth + 1);
        }
        if self.take("-") {
            self.primary(depth + 1)?;
            return self.push(Op::Operator(Operator::Negate));
        }
        if self.take("calc(") || self.take("(") {
            self.expression(depth + 1, 0)?;
            return self.take(")").then_some(());
        }
        for (prefix, op) in [
            ("min(", Operator::Min),
            ("max(", Operator::Max),
            ("clamp(", Operator::Clamp),
        ] {
            if !self.take(prefix) {
                continue;
            }
            self.expression(depth + 1, 0)?;
            if op == Operator::Clamp {
                for _ in 0..2 {
                    self.take(",").then_some(())?;
                    self.expression(depth + 1, 0)?;
                }
                self.push(Op::Operator(op))?;
            } else {
                while self.take(",") {
                    self.expression(depth + 1, 0)?;
                    self.push(Op::Operator(op))?;
                }
            }
            return self.take(")").then_some(());
        }
        let (number, unit, rest) = number_unit(self.rest)?;
        self.rest = rest;
        self.push(if unit.is_empty() {
            Op::Scalar(number)
        } else {
            Op::Length(numeric_length(number, unit)?)
        })
    }
}

pub(super) fn number_unit(text: &str) -> Option<(f32, &str, &str)> {
    let mut end = text
        .bytes()
        .take_while(|byte| byte.is_ascii_digit() || *byte == b'.')
        .count();
    if matches!(text.as_bytes().get(end), Some(b'e' | b'E')) {
        end += 1;
        if matches!(text.as_bytes().get(end), Some(b'+' | b'-')) {
            end += 1;
        }
        end += text[end..].bytes().take_while(u8::is_ascii_digit).count();
    }
    let number = text[..end]
        .parse::<f32>()
        .ok()
        .filter(|number| number.is_finite())?;
    let rest = &text[end..];
    let unit_end = rest
        .bytes()
        .take_while(|byte| byte.is_ascii_alphabetic() || *byte == b'%')
        .count();
    Some((number, &rest[..unit_end], &rest[unit_end..]))
}

pub(super) fn numeric_length(number: f32, unit: &str) -> Option<Length> {
    Some(match unit {
        "" | "px" => Length::Px(number),
        "%" => Length::Percent(number),
        "rem" => Length::Rem(number),
        "vw" => Length::Vw(number),
        "vh" => Length::Vh(number),
        "vmin" => Length::Vmin(number),
        "vmax" => Length::Vmax(number),
        _ => return None,
    })
}
