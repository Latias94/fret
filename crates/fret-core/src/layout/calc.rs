use std::{cell::Cell, sync::Arc};

use slotmap::Key;
use smallvec::SmallVec;
use taffy::style::{CalcHandle, LengthPercentage};

use super::{Direction, Length, UnitFlags, ViewportMetrics};
use crate::NodeId;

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
    pub(super) fn calc(self, id: CalcId) -> LengthPercentage {
        let Some((node, calcs)) = self.calcs else {
            return LengthPercentage::length(0.0);
        };
        let Some(expr) = calcs.get(id) else {
            return LengthPercentage::length(0.0);
        };
        self.units.set(self.units.get() | expr.units);
        if expr.percent {
            LengthPercentage::calc(CalcHandle::from_bits(
                (u64::from(node_index(node)) << 32) | (u64::from(id.0 + 1) << 3),
            ))
        } else {
            LengthPercentage::length(expr.resolve(self.viewport, 0.0))
        }
    }
}

pub(super) fn node_index(node: NodeId) -> u32 {
    node.data().as_ffi() as u32
}

pub(super) fn decode(handle: CalcHandle) -> Option<(u32, CalcId)> {
    let bits = handle.to_bits();
    let index = ((bits as u32) >> 3).checked_sub(1)?;
    Some(((bits >> 32) as u32, CalcId(index)))
}

impl CalcLengths {
    pub(crate) fn read(&mut self, value: &crate::UiValue) -> Option<Length> {
        value.length().or_else(|| self.parse(value.as_str()?))
    }

    pub(crate) fn parse(&mut self, text: &str) -> Option<Length> {
        let expr = Expression::parse(text)?;
        let index = if let Some(index) = self
            .0
            .iter()
            .position(|entry| entry.as_deref() == Some(&expr))
        {
            index
        } else if let Some(index) = self.0.iter().position(Option::is_none) {
            self.0[index] = Some(Arc::new(expr));
            index
        } else {
            let index = self.0.len();
            if index >= (u32::MAX >> 3) as usize {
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
    Value(Length),
    Add,
    Subtract,
    Multiply,
    Divide,
    Negate,
    Min,
    Max,
    Clamp,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Dimension {
    Scalar,
    Length,
}

impl Expression {
    fn parse(text: &str) -> Option<Self> {
        let text = text.trim();
        let function = ["calc(", "min(", "max(", "clamp("]
            .iter()
            .any(|prefix| text.starts_with(prefix));
        let mut parser = Parser {
            rest: text,
            ops: Vec::new(),
            units: UnitFlags::empty(),
            percent: false,
        };
        parser.expression(0, 0)?;
        (parser.rest.trim().is_empty() && (function || parser.ops.len() > 1)).then(|| Self {
            ops: parser.ops.into_boxed_slice(),
            units: parser.units,
            percent: parser.percent,
        })
    }

    fn resolve(&self, viewport: ViewportMetrics, basis: f32) -> f32 {
        let [width, height] = viewport.size;
        let mut stack = SmallVec::<[f32; 16]>::new();
        for &op in &self.ops {
            let value = match op {
                Op::Value(length) => match length {
                    Length::Px(value) => value,
                    Length::Percent(part) => basis * (part / 100.0),
                    Length::Rem(part) => viewport.root_font_size * part,
                    Length::Vw(part) => width * (part / 100.0),
                    Length::Vh(part) => height * (part / 100.0),
                    Length::Vmin(part) => width.min(height) * (part / 100.0),
                    Length::Vmax(part) => width.max(height) * (part / 100.0),
                    _ => return 0.0,
                },
                Op::Negate => -stack.pop().expect("compiled operand"),
                Op::Clamp => {
                    let upper = stack.pop().expect("compiled upper bound");
                    let preferred = stack.pop().expect("compiled preferred value");
                    let lower = stack.pop().expect("compiled lower bound");
                    if lower > upper {
                        return 0.0;
                    }
                    preferred.clamp(lower, upper)
                }
                _ => {
                    let right = stack.pop().expect("compiled right operand");
                    let left = stack.pop().expect("compiled left operand");
                    match op {
                        Op::Add => left + right,
                        Op::Subtract => left - right,
                        Op::Multiply => left * right,
                        Op::Divide => left / right,
                        Op::Min => left.min(right),
                        Op::Max => left.max(right),
                        _ => unreachable!(),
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

struct Parser<'a> {
    rest: &'a str,
    ops: Vec<Op>,
    units: UnitFlags,
    percent: bool,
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
        (self.ops.len() < 128).then(|| self.ops.push(op))
    }

    fn expression(&mut self, depth: u8, precedence: u8) -> Option<Dimension> {
        use Dimension::Scalar;
        let mut left = self.primary(depth)?;
        loop {
            let (op, next) = match self.rest.trim_start().as_bytes().first() {
                Some(b'+') => (Op::Add, 1),
                Some(b'-') => (Op::Subtract, 1),
                Some(b'*') => (Op::Multiply, 2),
                Some(b'/') => (Op::Divide, 2),
                _ => return Some(left),
            };
            if next < precedence {
                return Some(left);
            }
            self.rest = &self.rest.trim_start()[1..];
            let right = self.expression(depth + 1, next + 1)?;
            left = match (op, left, right) {
                (Op::Add | Op::Subtract, left, right) if left == right => left,
                (Op::Multiply, Scalar, operand) | (Op::Multiply | Op::Divide, operand, Scalar) => {
                    operand
                }
                _ => return None,
            };
            self.push(op)?;
        }
    }

    fn primary(&mut self, depth: u8) -> Option<Dimension> {
        (depth < 32).then_some(())?;
        if self.take("+") {
            return self.primary(depth + 1);
        }
        if self.take("-") {
            let dimension = self.primary(depth + 1)?;
            self.push(Op::Negate)?;
            return Some(dimension);
        }
        if self.take("calc(") || self.take("(") {
            let dimension = self.expression(depth + 1, 0)?;
            return self.take(")").then_some(dimension);
        }
        for (prefix, op) in [("min(", Op::Min), ("max(", Op::Max), ("clamp(", Op::Clamp)] {
            if !self.take(prefix) {
                continue;
            }
            let dimension = self.expression(depth + 1, 0)?;
            if matches!(op, Op::Clamp) {
                for _ in 0..2 {
                    self.take(",").then_some(())?;
                    (self.expression(depth + 1, 0)? == dimension).then_some(())?;
                }
                self.push(op)?;
            } else {
                while self.take(",") {
                    (self.expression(depth + 1, 0)? == dimension).then_some(())?;
                    self.push(op)?;
                }
            }
            return self.take(")").then_some(dimension);
        }
        let (number, unit, rest) = number_unit(self.rest)?;
        let length = numeric_length(number, unit)?;
        match length {
            Length::Percent(_) => self.percent = true,
            Length::Rem(_) => self.units |= UnitFlags::ROOT_FONT,
            Length::Vw(_) | Length::Vh(_) | Length::Vmin(_) | Length::Vmax(_) => {
                self.units |= UnitFlags::VIEWPORT
            }
            _ => {}
        }
        self.rest = rest;
        self.push(Op::Value(length))?;
        Some(if unit.is_empty() {
            Dimension::Scalar
        } else {
            Dimension::Length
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
