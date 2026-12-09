use std::fmt::{self, Write};

use serde::Deserialize;

use crate::{
    expr::{CompiledExpr, EvalError, wire},
    schema::canonical_json::{executable_to_string, parse_json},
    value::{PathId, PathInterner, UiValue, ValueSlots},
};

#[derive(Debug, PartialEq)]
pub(super) struct BufferedFormat(Box<[Part]>);

#[derive(Debug, PartialEq)]
struct Part {
    operand: Operand,
    precision: Option<usize>,
}

#[derive(Debug, PartialEq)]
enum Operand {
    Read(PathId),
    Literal(UiValue),
}

// Use the compiler's span-free export at install time to recognize straight-line
// formats. Complex interpolations retain the full expression evaluator.
#[derive(Deserialize)]
struct Segment {
    expression: wire::Expression,
    precision: Option<u8>,
}

impl BufferedFormat {
    pub(super) fn compile(expr: &CompiledExpr) -> Option<Self> {
        if !matches!(expr, CompiledExpr::Format(_)) {
            return None;
        }
        let mut symbols = PathInterner::default();
        // Author-local anonymous paths have no wire name. Temporary names here
        // preserve their identities without consulting the host path table.
        let expr =
            expr.substitute(&mut |path| CompiledExpr::Direct(symbols.intern(&path.0.to_string())));
        let mut parts = Vec::new();
        Self::lower(
            wire::Expression::encode(&expr, &|path| symbols.resolve(path).map(str::to_owned))?,
            None,
            &mut parts,
        )?;
        Some(Self(parts.into_boxed_slice()))
    }

    fn lower(
        expr: wire::Expression,
        precision: Option<usize>,
        parts: &mut Vec<Part>,
    ) -> Option<()> {
        let operand = match expr {
            wire::Expression::Read(path) => Operand::Read(PathId(path.parse().ok()?)),
            wire::Expression::Stack(mut ops) if ops.len() == 1 => match ops.pop()? {
                wire::Instruction::Read(path) => Operand::Read(PathId(path.parse().ok()?)),
                wire::Instruction::Literal(value) => Operand::Literal(value),
                wire::Instruction::Eval(expr) if !matches!(*expr, wire::Expression::Format(_)) => {
                    return Self::lower(*expr, precision, parts);
                }
                _ => return None,
            },
            wire::Expression::Format(segments) if precision.is_none() => {
                for segment in segments {
                    let encoded = executable_to_string(&segment).ok()?;
                    let segment = Segment::deserialize(parse_json(&encoded).ok()?).ok()?;
                    Self::lower(
                        segment.expression,
                        segment.precision.map(usize::from),
                        parts,
                    )?;
                }
                return Some(());
            }
            _ => return None,
        };
        parts.push(Part { operand, precision });
        Some(())
    }

    pub(super) fn write(
        &self,
        values: ValueSlots<'_>,
        text: &mut String,
        limit: usize,
    ) -> Result<(), EvalError> {
        text.clear();
        let mut out = BoundedOutput { text, limit };
        for part in &self.0 {
            match &part.operand {
                Operand::Read(path) => {
                    if part.precision.is_none()
                        && let Some(text) = values.read_text(*path)?
                    {
                        out.write_str(text)?;
                    } else {
                        out.write_value(&values.read_owned(*path)?, part.precision)?;
                    }
                }
                Operand::Literal(value) => out.write_value(value, part.precision)?,
            }
        }
        Ok(())
    }
}

struct BoundedOutput<'a> {
    text: &'a mut String,
    limit: usize,
}

impl Write for BoundedOutput<'_> {
    fn write_str(&mut self, text: &str) -> fmt::Result {
        if text.len() > self.limit.saturating_sub(self.text.len()) {
            return Err(fmt::Error);
        }
        self.text.push_str(text);
        Ok(())
    }
}

impl BoundedOutput<'_> {
    fn write_value(&mut self, value: &UiValue, precision: Option<usize>) -> Result<(), EvalError> {
        match (value, precision) {
            (UiValue::I64(value), Some(precision)) if precision != 0 => {
                write!(self, "{value}.{:0>precision$}", "")
            }
            (UiValue::I64(value), _) => write!(self, "{value}"),
            (UiValue::U64(value), Some(precision)) if precision != 0 => {
                write!(self, "{value}.{:0>precision$}", "")
            }
            (UiValue::U64(value), _) => write!(self, "{value}"),
            (UiValue::F64(value), Some(precision)) if value.is_finite() => {
                write!(self, "{value:.precision$}")
            }
            (UiValue::F64(value), None) if value.is_finite() => write!(self, "{value}"),
            (UiValue::Str(value), None) => self.write_str(value),
            _ => return Err(EvalError::InvalidOperand),
        }?;
        Ok(())
    }
}
