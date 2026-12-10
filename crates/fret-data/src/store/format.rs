use std::fmt::{self, Write};

use crate::{
    expr::{CompiledExpr, EvalError, FormatOperand, write_format_segment},
    value::{PathId, UiValue, ValueSlots},
};

#[derive(Debug, PartialEq)]
pub(super) struct BufferedFormat(Box<[Operand]>);

#[derive(Debug, PartialEq)]
enum Operand {
    Read(PathId),
    Literal(UiValue),
}

impl BufferedFormat {
    pub(super) fn compile(expr: &CompiledExpr) -> Option<Self> {
        let mut parts = Vec::new();
        expr.visit_simple_format(|operand| {
            parts.push(match operand {
                FormatOperand::Path(path) => Operand::Read(path),
                FormatOperand::Literal(value) => Operand::Literal(value.clone()),
            });
        })?;
        Some(Self(parts.into_boxed_slice()))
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
            match part {
                Operand::Read(path) => {
                    if let Some(text) = values.read_text(*path)? {
                        out.write_str(text)?;
                    } else {
                        write_format_segment(&mut out, &values.read_owned(*path)?)?;
                    }
                }
                Operand::Literal(value) => write_format_segment(&mut out, value)?,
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
