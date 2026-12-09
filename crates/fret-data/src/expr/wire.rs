//! Portable expression instructions. Cached dependencies and stack metadata are rebuilt on load.

use std::sync::Arc;

use serde::{Deserialize, Serialize};

use super::{
    CompiledExpr, ExprCode, ExprOp, ExpressionScope, Ops, PathId, Program, ScanCost, SelfMetric,
    UiValue,
    compiler::{ColorSpace, Intrinsic, MatchTable, PortablePattern},
};
use crate::value::PathInterner;

const METRIC_READS: [&str; 6] = [
    "$self.width",
    "$self.height",
    "$self.content-width",
    "$self.content-height",
    "$self.available-width",
    "$self.available-height",
];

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
#[serde(deny_unknown_fields)]
pub(crate) struct ScopedExpression {
    keep: Vec<bool>,
    bindings: Vec<(bool, Expression)>,
    tail: Expression,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct MatchExpression {
    arity: usize,
    arms: Vec<(PortablePattern, Expression)>,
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
    ListSpread(Vec<bool>),
    RecordSpread(Vec<Option<String>>),
    GridTracks,
    RichSpans,
    FilterContains,
    Local(usize),
    Match(Box<MatchExpression>),
    Scope(Box<ScopedExpression>),
    Channel(fret_core::value::VectorChannel),
    Field(String),
    JumpIfFalse(usize),
    JumpIfNotNull(usize),
    Jump(usize),
    Recover(usize),
    RequireBool,
}

impl Expression {
    pub(crate) fn encode(
        expression: &CompiledExpr,
        name: &impl Fn(PathId) -> Option<String>,
    ) -> Option<Self> {
        Some(match expression {
            CompiledExpr::Direct(path) => Self::Read(name(*path)?),
            CompiledExpr::StackOps(code) => Self::Stack(
                code.0
                    .ops
                    .iter()
                    .map(|op| {
                        Some(match op {
                            ExprOp::Path(path) => Instruction::Read(name(*path)?),
                            ExprOp::Metric(metric) => {
                                Instruction::Read(METRIC_READS[*metric as usize].into())
                            }
                            ExprOp::Literal(value) => Instruction::Literal(value.clone()),
                            ExprOp::Nested(expression) => {
                                Instruction::Eval(Box::new(Self::encode(expression, name)?))
                            }
                            ExprOp::IntrinsicCall(Intrinsic::Checked(op)) => {
                                Instruction::Checked(op.portable_name()?.into())
                            }
                            ExprOp::IntrinsicCall(Intrinsic::FilterContains { .. }) => {
                                Instruction::FilterContains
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
                                | Intrinsic::Span(_)
                                | Intrinsic::Polygon(_)
                                | Intrinsic::Gradient { .. }
                                | Intrinsic::TextEffect { .. }),
                            ) => {
                                let name = match intrinsic {
                                    Intrinsic::Repeat => "repeat",
                                    Intrinsic::Minmax => "minmax",
                                    Intrinsic::Span(_) => "span",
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
                            ExprOp::IntrinsicCall(Intrinsic::GridTracks) => Instruction::GridTracks,
                            ExprOp::RichSpans => Instruction::RichSpans,
                            ExprOp::IntrinsicCall(Intrinsic::Record(names)) => {
                                Instruction::Record(names.iter().map(ToString::to_string).collect())
                            }
                            ExprOp::ListSpread(items) => Instruction::ListSpread(items.to_vec()),
                            ExprOp::RecordSpread(fields) => Instruction::RecordSpread(
                                fields
                                    .iter()
                                    .map(|field| field.as_ref().map(ToString::to_string))
                                    .collect(),
                            ),
                            ExprOp::MatchPayload(index, _) => Instruction::Local(*index),
                            ExprOp::Match(table) => Instruction::Match(Box::new(MatchExpression {
                                arity: table.arity,
                                arms: table
                                    .program
                                    .names
                                    .iter()
                                    .zip(table.branches())
                                    .map(|(pattern, branch)| {
                                        Some((
                                            PortablePattern::encode(pattern),
                                            Self::encode(branch, name)?,
                                        ))
                                    })
                                    .collect::<Option<_>>()?,
                            })),
                            ExprOp::Scope(scope, _)
                                if scope.pure_cost.is_none_or(|cost| cost <= 4096) =>
                            {
                                Instruction::Scope(Box::new(ScopedExpression {
                                    keep: scope.keep.to_vec(),
                                    bindings: scope
                                        .bindings
                                        .iter()
                                        .map(|(keep, expr)| {
                                            Some((*keep, Self::encode(expr, name)?))
                                        })
                                        .collect::<Option<_>>()?,
                                    tail: Self::encode(&scope.tail, name)?,
                                }))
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
                        ExprOp::Metric(metric) => Self::Read(METRIC_READS[*metric as usize].into()),
                        ExprOp::Literal(value) => {
                            Self::Stack(vec![Instruction::Literal(value.clone())])
                        }
                        ExprOp::Nested(expression) => Self::encode(expression, name)?,
                        ExprOp::MatchPayload(index, _) => {
                            Self::Stack(vec![Instruction::Local(*index)])
                        }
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
        max_for_items: usize,
    ) -> Option<CompiledExpr> {
        let limits = ScanCost {
            bytes: max_string_bytes,
            items: max_for_items,
        };
        self.decode_inner(symbols, &mut limit.min(4096), limits, 0, 0)
    }

    fn decode_inner(
        &self,
        symbols: &mut PathInterner,
        remaining: &mut usize,
        limits: ScanCost,
        depth: usize,
        locals: usize,
    ) -> Option<CompiledExpr> {
        if depth > 32 {
            return None;
        }
        let max_string_bytes = limits.bytes;
        let read = |symbols: &mut PathInterner, name: &str| {
            if let Some(metric) = SelfMetric::parse(name) {
                return Some(ExprOp::Metric(metric));
            }
            (name.len() <= 1024.min(max_string_bytes)
                && crate::expr::resolve_path_access(name, |_| None).is_ok())
            .then(|| ExprOp::Path(symbols.intern(name)))
        };
        let instructions = match self {
            Self::Read(name) => {
                *remaining = remaining.checked_sub(1)?;
                return Some(match read(symbols, name)? {
                    ExprOp::Path(path) => CompiledExpr::Direct(path),
                    metric => CompiledExpr::stack(smallvec::smallvec![metric]),
                });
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
                        limits,
                        depth + 1,
                        locals,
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
                Instruction::Read(name) => read(symbols, name)?,
                Instruction::Literal(value) => {
                    admit_value(value, remaining, limits.items, limits.bytes, depth)?;
                    ExprOp::Literal(value.clone())
                }
                Instruction::Eval(expression) => ExprOp::Nested(
                    expression
                        .decode_inner(symbols, remaining, limits, depth + 1, locals)?
                        .into(),
                ),
                Instruction::Apply(name) => match ExprOp::portable_opcode(name)? {
                    op @ (ExprOp::Eq | ExprOp::Ne) => op.clone(),
                    _ => return None,
                },
                Instruction::Checked(name) => {
                    ExprOp::IntrinsicCall(Intrinsic::Checked(ExprOp::portable_opcode(name)?))
                }
                Instruction::FilterContains => ExprOp::IntrinsicCall(Intrinsic::FilterContains {
                    max_items: limits.items,
                    max_bytes: limits.bytes,
                }),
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
                            | Intrinsic::Span(_)
                            | Intrinsic::Polygon(_)
                            | Intrinsic::Gradient { .. }
                            | Intrinsic::TextEffect { .. }
                    ) {
                        return None;
                    }
                    ExprOp::IntrinsicCall(intrinsic)
                }
                Instruction::GridTracks => ExprOp::IntrinsicCall(Intrinsic::GridTracks),
                Instruction::RichSpans => ExprOp::RichSpans,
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
                Instruction::ListSpread(items) if !items.is_empty() && items.len() <= 1024 => {
                    ExprOp::ListSpread(items.clone().into())
                }
                Instruction::RecordSpread(fields) if !fields.is_empty() && fields.len() <= 1024 => {
                    let mut names = std::collections::BTreeSet::new();
                    if fields.iter().flatten().any(|field| {
                        field.is_empty() || field.len() > max_string_bytes || !names.insert(field)
                    }) {
                        return None;
                    }
                    ExprOp::RecordSpread(
                        fields
                            .iter()
                            .map(|field| field.as_deref().map(Into::into))
                            .collect(),
                    )
                }
                Instruction::Local(index) if *index < locals => ExprOp::MatchPayload(*index, None),
                Instruction::Match(table) => {
                    let MatchExpression { arity, arms } = table.as_ref();
                    if !(1..=1024).contains(&arms.len()) {
                        return None;
                    }
                    *remaining = remaining.checked_sub(arms.len())?;
                    let mut patterns = Vec::with_capacity(arms.len());
                    let mut branches = Ops::new();
                    for (pattern, branch) in arms {
                        let pattern = pattern.decode(*arity, remaining, max_string_bytes)?;
                        let branch = branch.decode_inner(
                            symbols,
                            remaining,
                            limits,
                            depth + 1,
                            locals + pattern.bindings().len(),
                        )?;
                        patterns.push(pattern);
                        branches.push(ExprOp::Nested(branch.into()));
                    }
                    ExprOp::Match(Arc::new(MatchTable {
                        program: Program::pack(branches, patterns.into(), false),
                        arity: *arity,
                        result: None,
                    }))
                }
                Instruction::Scope(scope)
                    if scope.keep.len() <= 1024 && scope.bindings.len() <= 1024 =>
                {
                    let ScopedExpression {
                        keep,
                        bindings,
                        tail,
                    } = scope.as_ref();
                    *remaining = remaining.checked_sub(keep.len() + bindings.len())?;
                    let mut locals = locals + keep.iter().filter(|keep| **keep).count();
                    let bindings = bindings
                        .iter()
                        .map(|(keep, expression)| {
                            let expr = expression.decode_inner(
                                symbols,
                                remaining,
                                limits,
                                depth + 1,
                                locals,
                            )?;
                            locals += usize::from(*keep);
                            Some((*keep, expr))
                        })
                        .collect::<Option<_>>()?;
                    let tail = tail.decode_inner(symbols, remaining, limits, depth + 1, locals)?;
                    ExprOp::Scope(
                        Arc::new(ExpressionScope::new(
                            keep.clone().into(),
                            bindings,
                            tail,
                            None,
                            false,
                        )),
                        limits,
                    )
                }
                Instruction::ListSpread(_)
                | Instruction::RecordSpread(_)
                | Instruction::Local(_)
                | Instruction::Scope(_) => return None,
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

pub(crate) fn admit_value(
    value: &UiValue,
    remaining: &mut usize,
    max_items: usize,
    max_bytes: usize,
    depth: usize,
) -> Option<()> {
    if depth > 32 {
        return None;
    }
    if fret_core::layout::CalcLengths::has_expression_tag(value) {
        let ops = fret_core::layout::CalcLengths::expression_op_count(value)?;
        *remaining = remaining.checked_sub(ops)?;
        return Some(());
    }
    match value {
        UiValue::List(items) if items.len() <= max_items => {
            *remaining = remaining.checked_sub(items.len())?;
            for item in items.iter() {
                admit_value(item, remaining, max_items, max_bytes, depth + 1)?;
            }
        }
        UiValue::Object(fields) if fields.len() <= max_items => {
            *remaining = remaining.checked_sub(fields.len())?;
            for (field, value) in fields.iter() {
                (field.len() <= max_bytes).then_some(())?;
                admit_value(value, remaining, max_items, max_bytes, depth + 1)?;
            }
        }
        value => {
            (portable_literal(value) && value.as_str().is_none_or(|text| text.len() <= max_bytes))
                .then_some(())?;
        }
    }
    Some(())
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
            Path(_) | Metric(_) | Literal(_) | Nested(_) | MatchPayload(..) => {
                assign(index + 1, height + 1)?
            }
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
                if !matches!(
                    ops.get(index + 1),
                    Some(Path(_) | Metric(_) | Literal(_) | Nested(_) | MatchPayload(..))
                ) {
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
