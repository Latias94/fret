//! Portable expression instructions. Cached dependencies and stack metadata are rebuilt on load.

use std::sync::Arc;

use serde::{Deserialize, Serialize};

use super::{
    CompiledExpr, ExprCode, ExprOp, Ops, Program, UiValue,
    compiler::{ColorSpace, Intrinsic},
};
use crate::value::PathInterner;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub(crate) enum Expression {
    Read(String),
    Stack(Vec<Instruction>),
    Format(Vec<FormatSegment>),
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct FormatSegment {
    expression: Expression,
    precision: Option<u8>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub(crate) enum Instruction {
    Read(String),
    Literal(UiValue),
    Eval(Box<Expression>),
    Apply(String),
    Checked(String),
    Color(String, usize),
    Constructor(String, usize),
    List(usize),
    Record(Vec<String>),
    Channel(fret_core::value::VectorChannel),
    Field(String),
    JumpIfFalse(usize),
    JumpIfNotNull(usize),
    Jump(usize),
    Recover(usize),
    RequireBool,
}

impl Expression {
    pub(crate) fn encode(expression: &CompiledExpr, symbols: &PathInterner) -> Option<Self> {
        let name = |id| symbols.resolve(id).map(str::to_owned);
        Some(match expression {
            CompiledExpr::Direct(path) => Self::Read(name(*path)?),
            CompiledExpr::StackOps(code) => Self::Stack(
                code.0
                    .ops
                    .iter()
                    .map(|op| {
                        Some(match op {
                            ExprOp::Path(path) => Instruction::Read(name(*path)?),
                            ExprOp::Literal(value) => Instruction::Literal(value.clone()),
                            ExprOp::Nested(expression) => {
                                Instruction::Eval(Box::new(Self::encode(expression, symbols)?))
                            }
                            ExprOp::IntrinsicCall(Intrinsic::Checked(op)) => {
                                Instruction::Checked(op.portable_name()?.into())
                            }
                            ExprOp::IntrinsicCall(Intrinsic::Color(space, count)) => {
                                Instruction::Color(
                                    match space {
                                        ColorSpace::Linear => "linear_rgba",
                                        ColorSpace::P3 => "display_p3",
                                        ColorSpace::Lab => "oklab",
                                        ColorSpace::Lch { radians: false } => "oklch",
                                        ColorSpace::Lch { radians: true } => "oklch_rad",
                                    }
                                    .into(),
                                    *count,
                                )
                            }
                            ExprOp::IntrinsicCall(
                                intrinsic @ (Intrinsic::Repeat
                                | Intrinsic::Minmax
                                | Intrinsic::Polygon(_)
                                | Intrinsic::Gradient { .. }
                                | Intrinsic::TextEffect { .. }),
                            ) => {
                                let name = match intrinsic {
                                    Intrinsic::Repeat => "repeat",
                                    Intrinsic::Minmax => "minmax",
                                    Intrinsic::Polygon(_) => "polygon",
                                    Intrinsic::Gradient { linear: true, .. } => "linear_gradient",
                                    Intrinsic::Gradient { linear: false, .. } => "radial_gradient",
                                    Intrinsic::TextEffect { name, .. } => name,
                                    _ => unreachable!("matched portable constructor"),
                                };
                                Instruction::Constructor(name.into(), intrinsic.arity())
                            }
                            ExprOp::IntrinsicCall(Intrinsic::List(count)) => {
                                Instruction::List(*count)
                            }
                            ExprOp::IntrinsicCall(Intrinsic::Record(names)) => {
                                Instruction::Record(names.iter().map(ToString::to_string).collect())
                            }
                            ExprOp::Channel(channel) => Instruction::Channel(*channel),
                            ExprOp::Field(field) => Instruction::Field(field.to_string()),
                            ExprOp::JumpIfFalse(target) => Instruction::JumpIfFalse(*target),
                            ExprOp::JumpIfNotNull(target) => Instruction::JumpIfNotNull(*target),
                            ExprOp::Jump(target) => Instruction::Jump(*target),
                            ExprOp::Try(target) => Instruction::Recover(*target),
                            ExprOp::RequireBool => Instruction::RequireBool,
                            op => Instruction::Apply(op.portable_name()?.into()),
                        })
                    })
                    .collect::<Option<_>>()?,
            ),
            CompiledExpr::Format(code) => {
                let mut segments = Vec::new();
                let mut ops = code.0.ops.iter();
                while let Some(op) = ops.next() {
                    let (operand, precision) = match op {
                        ExprOp::FormatPrecision(precision) => (ops.next()?, Some(*precision)),
                        operand => (operand, None),
                    };
                    let expression = match operand {
                        ExprOp::Path(path) => Self::Read(name(*path)?),
                        ExprOp::Literal(value) => {
                            Self::Stack(vec![Instruction::Literal(value.clone())])
                        }
                        ExprOp::Nested(expression) => Self::encode(expression, symbols)?,
                        _ => return None,
                    };
                    segments.push(FormatSegment {
                        expression,
                        precision,
                    });
                }
                Self::Format(segments)
            }
            CompiledExpr::Localize { .. } => return None,
        })
    }

    pub(crate) fn decode(
        &self,
        symbols: &mut PathInterner,
        limit: usize,
        max_string_bytes: usize,
    ) -> Option<CompiledExpr> {
        self.decode_inner(symbols, &mut limit.min(4096), max_string_bytes, 0)
    }

    fn decode_inner(
        &self,
        symbols: &mut PathInterner,
        remaining: &mut usize,
        max_string_bytes: usize,
        depth: usize,
    ) -> Option<CompiledExpr> {
        if depth > 32 {
            return None;
        }
        let read = |symbols: &mut PathInterner, name: &str| {
            (name.len() <= 1024.min(max_string_bytes)
                && crate::expr::resolve_path_access(name, |_| None).is_ok())
            .then(|| symbols.intern(name))
        };
        let instructions = match self {
            Self::Read(name) => {
                *remaining = remaining.checked_sub(1)?;
                return Some(CompiledExpr::Direct(read(symbols, name)?));
            }
            Self::Stack(instructions) => instructions,
            Self::Format(segments) => {
                *remaining = remaining.checked_sub(1 + segments.len())?;
                let mut ops = Ops::new();
                for segment in segments {
                    if let Some(precision) = segment.precision {
                        if precision > 18 {
                            return None;
                        }
                        *remaining = remaining.checked_sub(1)?;
                        ops.push(ExprOp::FormatPrecision(precision));
                    }
                    let operand = segment.expression.decode_inner(
                        symbols,
                        remaining,
                        max_string_bytes,
                        depth + 1,
                    )?;
                    ops.push(ExprOp::Nested(Arc::new(operand)));
                }
                return Some(CompiledExpr::Format(ExprCode(Program::pack(
                    ops,
                    (),
                    false,
                ))));
            }
        };
        *remaining = remaining.checked_sub(instructions.len())?;
        let mut ops = Ops::new();
        for instruction in instructions {
            let op = match instruction {
                Instruction::Read(name) => ExprOp::Path(read(symbols, name)?),
                Instruction::Literal(value)
                    if portable_literal(value)
                        && value
                            .as_str()
                            .is_none_or(|text| text.len() <= max_string_bytes) =>
                {
                    ExprOp::Literal(value.clone())
                }
                Instruction::Literal(_) => return None,
                Instruction::Eval(expression) => ExprOp::Nested(
                    expression
                        .decode_inner(symbols, remaining, max_string_bytes, depth + 1)?
                        .into(),
                ),
                Instruction::Apply(name) => match ExprOp::portable_opcode(name)? {
                    op @ (ExprOp::Eq | ExprOp::Ne) => op.clone(),
                    _ => return None,
                },
                Instruction::Checked(name) => {
                    ExprOp::IntrinsicCall(Intrinsic::Checked(ExprOp::portable_opcode(name)?))
                }
                Instruction::Color(name, count) => {
                    let mut intrinsic = Intrinsic::named(
                        if name == "oklch_rad" { "oklch" } else { name },
                        *count,
                        Default::default(),
                    )
                    .ok()?;
                    if let Intrinsic::Color(ColorSpace::Lch { radians }, _) = &mut intrinsic {
                        *radians = name == "oklch_rad";
                    }
                    if !matches!(intrinsic, Intrinsic::Color(..)) {
                        return None;
                    }
                    ExprOp::IntrinsicCall(intrinsic)
                }
                Instruction::Constructor(name, count) => {
                    let intrinsic = Intrinsic::named(name, *count, Default::default()).ok()?;
                    if !matches!(
                        intrinsic,
                        Intrinsic::Repeat
                            | Intrinsic::Minmax
                            | Intrinsic::Polygon(_)
                            | Intrinsic::Gradient { .. }
                            | Intrinsic::TextEffect { .. }
                    ) {
                        return None;
                    }
                    ExprOp::IntrinsicCall(intrinsic)
                }
                Instruction::List(count) if *count <= 1024 => {
                    ExprOp::IntrinsicCall(Intrinsic::List(*count))
                }
                Instruction::Record(fields) if fields.len() <= 1024 => {
                    let mut unique = std::collections::BTreeSet::new();
                    for field in fields {
                        if field.is_empty()
                            || field.len() > max_string_bytes
                            || !unique.insert(field)
                        {
                            return None;
                        }
                    }
                    ExprOp::IntrinsicCall(Intrinsic::Record(
                        fields.iter().map(Into::into).collect(),
                    ))
                }
                Instruction::List(_) | Instruction::Record(_) => return None,
                Instruction::Channel(channel) => ExprOp::Channel(*channel),
                Instruction::Field(field)
                    if !field.is_empty() && field.len() <= 1024.min(max_string_bytes) =>
                {
                    ExprOp::Field(field.into())
                }
                Instruction::Field(_) => return None,
                Instruction::JumpIfFalse(target) => ExprOp::JumpIfFalse(*target),
                Instruction::JumpIfNotNull(target) => ExprOp::JumpIfNotNull(*target),
                Instruction::Jump(target) => ExprOp::Jump(*target),
                Instruction::Recover(target) => ExprOp::Try(*target),
                Instruction::RequireBool => ExprOp::RequireBool,
            };
            ops.push(op);
        }
        verify_stack(&ops)?;
        Some(CompiledExpr::StackOps(ExprCode(Program::pack(
            ops,
            (),
            false,
        ))))
    }
}

pub(crate) fn portable_literal(value: &UiValue) -> bool {
    use fret_core::layout::Length;
    match value {
        UiValue::Null | UiValue::Bool(_) | UiValue::I64(_) | UiValue::U64(_) | UiValue::Str(_) => {
            true
        }
        UiValue::F64(value) => value.is_finite(),
        UiValue::Color(color) => [color.r, color.g, color.b, color.a]
            .iter()
            .all(|v| v.is_finite()),
        UiValue::Length(Length::Auto | Length::MinContent | Length::MaxContent) => true,
        UiValue::Length(Length::Calc(_)) => false,
        UiValue::Length(
            Length::Px(value)
            | Length::Percent(value)
            | Length::Rem(value)
            | Length::Vw(value)
            | Length::Vh(value)
            | Length::Vmin(value)
            | Length::Vmax(value)
            | Length::SafeInset(_, value),
        ) => value.is_finite(),
        _ => value
            .as_vector()
            .is_some_and(|channels| channels.iter().all(|channel| channel.is_finite())),
    }
}

fn verify_stack(ops: &[ExprOp]) -> Option<()> {
    use ExprOp::*;
    let mut heights = vec![None; ops.len() + 1];
    heights[0] = Some(0usize);
    for (index, op) in ops.iter().enumerate() {
        let Some(height) = heights[index] else {
            // Recover evaluates its immediately following operand itself.
            if index != 0 && matches!(ops[index - 1], Try(_)) {
                continue;
            }
            return None;
        };
        let mut assign = |target: usize, value: usize| {
            if target <= index
                || target > ops.len()
                || target < ops.len() && target > 0 && matches!(ops[target - 1], Try(_))
            {
                return None;
            }
            let slot = &mut heights[target];
            if slot.is_some_and(|before| before != value) {
                return None;
            }
            *slot = Some(value);
            Some(())
        };
        match op {
            Path(_) | Literal(_) | Nested(_) => assign(index + 1, height + 1)?,
            Jump(target) => assign(*target, height)?,
            JumpIfFalse(target) => {
                let height = height.checked_sub(1)?;
                assign(*target, height)?;
                assign(index + 1, height)?;
            }
            JumpIfNotNull(target) => {
                assign(index + 1, height.checked_sub(1)?)?;
                assign(*target, height)?;
            }
            Try(target) => {
                if !matches!(ops.get(index + 1), Some(Path(_) | Literal(_) | Nested(_))) {
                    return None;
                }
                assign(index + 2, height + 1)?;
                assign(*target, height)?;
            }
            op => assign(index + 1, height.checked_sub(op.arity())? + 1)?,
        }
    }
    (heights[ops.len()] == Some(1)).then_some(())
}
