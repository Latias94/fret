//! Static dependencies and reusable evaluation for binding expressions.

use crate::{
    i18n::{L10nRequest, Localizer},
    macros::{accessors, data_records},
    value::{PathId, UiValue, ValueKey, ValueKind, ValueSlots, value_at},
};
use CompiledExpr::{Direct, Format, Localize, StackOps};
use UiValue::{Bool, F64, I64, Null, Str};
use ops::{ExprOp, ExprOp::*, truthy};
use parser::{Mode, Parser};
use smallvec::{SmallVec, smallvec};
use smol_str::SmolStr;
use std::{
    borrow::Cow,
    fmt::{self, Write},
    slice,
    sync::Arc,
};
use thiserror::Error;

mod ops;
mod parser;

type NamedSlots = SmallVec<[(SmolStr, PathId); 4]>;
type Ops = SmallVec<[ExprOp; 8]>;
data_records! {
    [Clone, PartialEq] pub enum CompiledExpr {
        Direct(PathId), Format(ExprCode), StackOps(ExprCode),
        Localize { key: SmolStr, attr: Option<SmolStr>, args: Box<LocalizeArgs>, fallback: Option<SmolStr> },
    }
    /// Buffers retained across evaluations by the data store.
    [Default] pub struct EvalScratch { text: String, localized: String, stack: SmallVec<[UiValue; 8]>, }
}
/// Named localization operands and their dense request slots.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct LocalizeArgs(Program<NamedSlots>);
impl LocalizeArgs {
    fn split(&self) -> (&[ExprOp], Option<&ExprOp>) {
        let (args, fallback) = self.0.ops.split_at(self.0.names.len());
        (args, fallback.first())
    }
}
/// Compiled operations and their static store dependencies.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ExprCode(Program<()>);

#[derive(Debug, Default, Clone, PartialEq)]
struct Program<A> {
    ops: Ops,
    deps: SmallVec<[PathId; 4]>,
    names: A,
}
impl<A> Program<A> {
    accessors! {
        fn pack(ops: Ops, names: A, locale: bool) -> Self = {
            let include_locale = locale && !ops.is_empty();
            let mut deps = SmallVec::from_iter(include_locale.then_some(PathId::LOCALE_REV));
            for &path in ops.iter().flat_map(ExprOp::paths) {
                deps.extend((!deps.contains(&path)).then_some(path));
            }
            Self { ops, deps, names }
        };
        fn operands(&self, map: &mut impl FnMut(PathId) -> CompiledExpr) -> Ops =
            Ops::from_iter(self.ops.iter().map(|op| match op {
                Path(path) => map(*path).into_operand(),
                Nested(expr) => expr.substitute(map).into_operand(),
                op => op.clone(),
            }));
    }
}
#[derive(Debug, Clone, PartialEq, Eq, Error)]
#[error("expression at byte {offset}: {message}")]
pub struct ExprError {
    pub offset: usize,
    pub message: &'static str,
}

type Parsed<T> = Result<T, ExprError>;
type Syntax<T> = Result<T, &'static str>;

impl CompiledExpr {
    accessors! {
        pub fn literal(value: UiValue) -> Self = Self::stack(smallvec![Literal(value)]);
        pub(crate) fn constant(&self) -> Option<&UiValue> = {
            let StackOps(code) = self else { return None };
            let [Literal(value)] = code.0.ops.as_slice() else { return None };
            Some(value)
        };
        pub(crate) fn direct_path(&self) -> Option<PathId> = match self {
            Direct(path) => Some(*path),
            _ => None,
        };
        pub(crate) fn project(&self, fields: &str) -> Self =
            Self::stack(smallvec![self.clone().into_operand(), Field(fields.into())]);
        fn paths(&self) -> &[PathId] = match self {
            Direct(path) => slice::from_ref(path),
            Format(code) | StackOps(code) => &code.0.deps,
            Localize { args, .. } if !args.0.deps.is_empty() => &args.0.deps,
            Localize { .. } => &[PathId::LOCALE_REV],
        };
        fn into_operand(self) -> ExprOp = match self {
            Direct(path) => Path(path),
            StackOps(mut code) if code.0.ops.len() == 1 => code.0.ops.remove(0),
            _ => Nested(Arc::new(self)),
        };
        pub(crate) fn length_or(primary: &Arc<Self>, fallback: Option<Arc<Self>>, seed: &UiValue, clear: bool) -> Arc<Self> =
            Arc::new(Self::stack(smallvec![Nested(primary.clone()), fallback.map_or_else(|| Literal(seed.clone()), Nested), LengthOr(clear)]));
        fn stack(mut ops: Ops) -> Self = {
            if matches!(ops.as_slice(), [Nested(_)]) && let Some(Nested(expr)) = ops.pop() {
                return Arc::unwrap_or_clone(expr);
            }
            match ops.as_slice() {
                [Path(path)] => Direct(*path),
                [Literal(value), op @ Field(_)] => Self::literal(op.evaluate(slice::from_ref(value))),
                _ => StackOps(ExprCode(Program::pack(ops, (), false))),
            }
        };
        /// Compiles a single bare or brace-wrapped expression, ignoring outer whitespace.
        pub fn compile_expr(source: &str, resolve: impl FnMut(&str) -> PathId) -> Parsed<Self> = Parser::compile(source, resolve, Mode::Expression);
        /// Interpolates `{expr}` segments and decodes doubled braces as text.
        pub fn compile_template(source: &str, resolve: impl FnMut(&str) -> PathId) -> Parsed<Self> = Parser::compile(source, resolve, Mode::Template);
        /// Preserves complete dotted paths for two-way writes, including vector-like suffixes.
        pub(crate) fn compile_binding_target(source: &str, resolve: impl FnMut(&str) -> PathId) -> Parsed<Self> =
            Parser::compile(source, resolve, Mode::BindingTarget);
        /// Lists each static path once, including the locale revision for translations.
        pub fn dependencies(&self) -> impl Iterator<Item = PathId> + '_ = self.paths().iter().copied();
        /// Evaluates against dense path slots. Missing paths and invalid operations yield `Null`.
        pub fn evaluate(&self, values: &[UiValue], localizer: Option<&dyn Localizer>, scratch: &mut EvalScratch,
            previous: Option<&UiValue>) -> UiValue = self.evaluate_limited(ValueSlots::dense(values), localizer, scratch, previous, usize::MAX).unwrap_or(Null);
    }

    pub(crate) fn coalesce(primary: Self, fallback: Self) -> Self {
        Self::stack(smallvec![
            primary.into_operand(),
            JumpIfNotNull(3),
            fallback.into_operand()
        ])
    }

    pub(crate) fn coerce(mut self, kind: ValueKind) -> Self {
        if !matches!(kind, ValueKind::Color | ValueKind::Length) {
            return self;
        }
        if let StackOps(code) = &mut self {
            code.0.ops.push(Coerce(kind));
            return self;
        }
        Self::stack(smallvec![self.into_operand(), Coerce(kind)])
    }

    pub(crate) fn source_path(&self) -> Option<PathId> {
        match self {
            Direct(path) => Some(*path),
            StackOps(code) => match code.0.ops.as_slice() {
                [Path(path), Coerce(_)] => Some(*path),
                _ => None,
            },
            _ => None,
        }
    }

    /// Sets the node-level fallback for translations anywhere in the expression.
    pub fn set_fallback(&mut self, fallback: Option<&str>) {
        let ops = match self {
            Direct(_) => return,
            Format(code) | StackOps(code) => &mut code.0.ops,
            Localize {
                args,
                fallback: text,
                ..
            } => {
                *text = fallback.map(SmolStr::new);
                &mut args.0.ops
            }
        };
        for op in ops {
            if let Nested(expr) = op
                && expr.paths().contains(&PathId::LOCALE_REV)
            {
                Arc::make_mut(expr).set_fallback(fallback);
            }
        }
    }
    pub(crate) fn op_count(&self, path_cost: &mut impl FnMut(PathId) -> usize) -> usize {
        let (ops, base) = match self {
            Direct(path) => return path_cost(*path),
            Format(code) | StackOps(code) => (&code.0.ops, 0usize),
            Localize { args, .. } => (&args.0.ops, 1),
        };
        ops.iter().fold(base, |sum, op| {
            sum.saturating_add(match op {
                Path(path) => path_cost(*path),
                Nested(expr) => expr.op_count(path_cost),
                _ => 1,
            })
        })
    }
    pub(crate) fn substitute(&self, map: &mut impl FnMut(PathId) -> CompiledExpr) -> CompiledExpr {
        match self {
            Direct(path) => map(*path),
            Format(code) => Format(ExprCode(Program::pack(code.0.operands(map), (), false))),
            StackOps(code) => Self::stack(code.0.operands(map)),
            Localize {
                key,
                attr,
                args,
                fallback,
            } => Localize {
                key: key.clone(),
                attr: attr.clone(),
                args: Box::new(LocalizeArgs(Program::pack(
                    args.0.operands(map),
                    args.0.names.clone(),
                    true,
                ))),
                fallback: fallback.clone(),
            },
        }
    }
    pub(crate) fn selector(&self) -> Option<(PathId, ValueKey)> {
        let StackOps(code) = self else { return None };
        let mut ops = code.0.ops.as_slice();
        while let [rest @ .., Coerce(_)] = ops {
            ops = rest;
        }
        match ops {
            [Nested(expr), fallback, LengthOr(_)] => {
                let (path, value) = expr.selector()?;
                (!fallback.reads(path)).then_some((path, value))
            }
            [Path(id), Literal(value), Eq | Ne, tail @ ..]
            | [Literal(value), Path(id), Eq | Ne, tail @ ..]
                if tail.is_empty() || selects(ops, *id) =>
            {
                Some((*id, ValueKey::try_from(value).ok()?))
            }
            _ => None,
        }
    }
    accessors! {
        pub(crate) fn evaluate_limited(&self, values: ValueSlots<'_>, localizer: Option<&dyn Localizer>,
            scratch: &mut EvalScratch, previous: Option<&UiValue>, max_bytes: usize) -> Result<UiValue, fmt::Error> = {
            let value = scratch.eval(self, &EvalInputs { values, localizer, previous, max_bytes }, None);
            if value.is_err() { scratch.text.clear(); scratch.stack.clear(); }
            let value = value?;
            if value.as_str().is_some_and(|text| text.len() > max_bytes) { return Err(fmt::Error); }
            Ok(value)
        };
    }
}

fn selects(ops: &[ExprOp], path: PathId) -> bool {
    let Some(JumpIfFalse(otherwise)) = ops.get(3) else {
        return false;
    };
    if *otherwise <= 5 || *otherwise >= ops.len() {
        return false;
    }
    let jump = otherwise - 1;
    matches!(ops[jump], Jump(end) if end == ops.len())
        && !ops[4..jump]
            .iter()
            .chain(&ops[*otherwise..])
            .any(|op| op.reads(path))
}
struct EvalInputs<'a> {
    values: ValueSlots<'a>,
    localizer: Option<&'a dyn Localizer>,
    previous: Option<&'a UiValue>,
    max_bytes: usize,
}
struct BoundedText<'a> {
    text: &'a mut String,
    end: usize,
}
impl Write for BoundedText<'_> {
    fn write_str(&mut self, text: &str) -> fmt::Result {
        if text.len() > self.end.saturating_sub(self.text.len()) {
            return Err(fmt::Error);
        }
        self.text.push_str(text);
        Ok(())
    }
}

impl EvalScratch {
    fn eval(
        &mut self,
        expr: &CompiledExpr,
        inputs: &EvalInputs<'_>,
        append_end: Option<usize>,
    ) -> Result<UiValue, fmt::Error> {
        let text_base = self.text.len();
        let end = append_end.unwrap_or(text_base.saturating_add(inputs.max_bytes));
        match expr {
            Direct(path) => return Ok(value_at(inputs.values, *path).clone()),
            StackOps(code) => {
                let stack_base = self.stack.len();
                self.run(&code.0.ops, inputs)?;
                return Ok(self.stack.drain(stack_base..).next().unwrap_or(Null));
            }
            Format(code) => self.write_segments(&code.0.ops, inputs, end)?,
            Localize {
                key,
                attr,
                args,
                fallback,
            } => {
                let (operands, explicit) = args.split();
                if let Some(host) = inputs.localizer {
                    let stack_base = self.stack.len();
                    self.run(operands, inputs)?;
                    let values = &self.stack[stack_base..];
                    if values.iter().any(|value| {
                        value
                            .as_str()
                            .is_some_and(|text| text.len() > inputs.max_bytes)
                    }) {
                        return Err(fmt::Error);
                    }
                    self.localized.clear();
                    let request = L10nRequest {
                        key,
                        attr: attr.as_deref(),
                        args: &args.0.names,
                        values,
                    };
                    let translated = host.format(&request, &mut self.localized);
                    self.stack.truncate(stack_base);
                    let result = translated.then(|| {
                        BoundedText {
                            text: &mut self.text,
                            end,
                        }
                        .write_str(&self.localized)
                    });
                    if self.localized.len() > inputs.max_bytes {
                        self.localized = String::new();
                    }
                    if let Some(result) = result {
                        result?;
                        return Ok(self.finish_text(text_base, append_end, inputs.previous));
                    }
                }
                let value = explicit
                    .map(|op| self.operand(op, inputs, None))
                    .transpose()?;
                let text = value
                    .as_deref()
                    .and_then(UiValue::as_str)
                    .or(fallback.as_deref())
                    .unwrap_or(key);
                BoundedText {
                    text: &mut self.text,
                    end,
                }
                .write_str(text)?;
            }
        }
        Ok(self.finish_text(text_base, append_end, inputs.previous))
    }

    fn finish_text(
        &mut self,
        base: usize,
        append_end: Option<usize>,
        previous: Option<&UiValue>,
    ) -> UiValue {
        // Nested text can flow straight into the caller's output.
        if append_end.is_some() {
            return Null;
        }
        let text = &self.text[base..];
        let value = match previous {
            Some(Str(previous)) if previous.as_ref() == text => Arc::clone(previous),
            _ => Arc::from(text),
        };
        self.text.truncate(base);
        Str(value)
    }

    fn operand<'source>(
        &mut self,
        op: &'source ExprOp,
        inputs: &EvalInputs<'source>,
        append_end: Option<usize>,
    ) -> Result<Cow<'source, UiValue>, fmt::Error> {
        Ok(match op {
            Path(path) => Cow::Borrowed(value_at(inputs.values, *path)),
            Literal(value) => Cow::Borrowed(value),
            Nested(expr) => Cow::Owned(self.eval(expr, inputs, append_end)?),
            _ => return Err(fmt::Error),
        })
    }

    fn write_segments(
        &mut self,
        ops: &[ExprOp],
        inputs: &EvalInputs<'_>,
        end: usize,
    ) -> fmt::Result {
        let mut segments = ops.iter();
        while let Some(segment) = segments.next() {
            let (op, precision) = match segment {
                Precision(precision) => (
                    segments.next().ok_or(fmt::Error)?,
                    Some(usize::from(*precision)),
                ),
                op => (op, None),
            };
            let value = self.operand(op, inputs, precision.is_none().then_some(end))?;
            let mut out = BoundedText {
                text: &mut self.text,
                end,
            };
            match (value.as_ref(), precision) {
                (I64(value), Some(precision)) if precision != 0 => {
                    write!(out, "{value}.{:0>precision$}", "")
                }
                (I64(value), _) => write!(out, "{value}"),
                (F64(value), Some(precision)) => write!(out, "{value:.precision$}"),
                (F64(value), None) => write!(out, "{value}"),
                (Str(value), None) => out.write_str(value),
                (Bool(value), None) => write!(out, "{value}"),
                _ => Ok(()),
            }?;
        }
        Ok(())
    }

    fn run(&mut self, ops: &[ExprOp], inputs: &EvalInputs<'_>) -> fmt::Result {
        let mut cursor = 0;
        while let Some(op) = ops.get(cursor) {
            cursor += 1;
            let value = match op {
                JumpIfFalse(target) => {
                    if !self.stack.pop().as_ref().is_some_and(truthy) {
                        cursor = *target;
                    }
                    continue;
                }
                JumpIfNotNull(target) => {
                    if matches!(self.stack.last(), Some(Null)) {
                        self.stack.pop();
                    } else {
                        cursor = *target;
                    }
                    continue;
                }
                Jump(target) => {
                    cursor = *target;
                    continue;
                }
                Path(path) => value_at(inputs.values, *path).clone(),
                Literal(value) => value.clone(),
                Nested(expr) => self.eval(expr, inputs, None)?,
                op => {
                    let start = self.stack.len() - op.arity();
                    let value = op.evaluate(&self.stack[start..]);
                    self.stack.truncate(start);
                    value
                }
            };
            self.stack.push(value);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use fret_core::layout::Length;
    use fret_render::Color;

    #[test]
    fn coerces_dynamic_color_and_length_and_keeps_null_for_reset() {
        let path = PathId(1);
        let mut scratch = EvalScratch::default();
        let length = Direct(path).coerce(ValueKind::Length);
        let color = Direct(path).coerce(ValueKind::Color);
        assert!(length.dependencies().eq([path]));
        assert!(color.dependencies().eq([path]));
        for (expr, value, expected) in [
            (&length, F64(6.0), UiValue::Length(Length::Px(6.0))),
            (
                &length,
                Str("12%".into()),
                UiValue::Length(Length::Percent(12.0)),
            ),
            (&color, Str("#ffffff".into()), UiValue::Color(Color::WHITE)),
            (&length, Null, Null),
            (&color, Null, Null),
        ] {
            assert_eq!(
                expr.evaluate(&[Null, value], None, &mut scratch, None),
                expected
            );
        }
    }

    #[test]
    fn retains_selector_after_result_coercion_unless_a_branch_reads_its_path() {
        let path = PathId(1);
        let expr = CompiledExpr::compile_expr("1 == selected ? '#ffffff' : '#000000'", |_| path)
            .unwrap()
            .coerce(ValueKind::Color);
        assert_eq!(expr.selector(), Some((path, ValueKey::I64(1))));
        let mut scratch = EvalScratch::default();
        assert_eq!(
            expr.evaluate(&[Null, I64(1)], None, &mut scratch, None),
            UiValue::Color(Color::WHITE)
        );
        assert_eq!(
            expr.evaluate(&[Null, I64(2)], None, &mut scratch, None),
            UiValue::Color(Color::BLACK)
        );
        let expr =
            CompiledExpr::compile_expr("selected == 1 ? 0 : selected + 1", |_| path).unwrap();
        assert!(expr.selector().is_none());
    }

    #[test]
    fn coalesces_lexical_paths_and_keeps_both_dependencies() {
        let expr = CompiledExpr::coalesce(Direct(PathId(1)), Direct(PathId(2)));
        let mut scratch = EvalScratch::default();
        assert!(expr.dependencies().eq([PathId(1), PathId(2)]));
        assert_eq!(
            expr.evaluate(&[Null, Null, I64(4)], None, &mut scratch, None),
            I64(4)
        );
        assert_eq!(
            expr.evaluate(&[Null, I64(0), I64(4)], None, &mut scratch, None),
            I64(0)
        );
    }

    #[test]
    fn preserves_dotted_write_target_as_one_lexical_path() {
        let target = CompiledExpr::compile_binding_target("{transform.pos.x}", |path| {
            assert_eq!(path, "transform.pos.x");
            PathId(1)
        })
        .unwrap();
        assert_eq!(target.direct_path(), Some(PathId(1)));
    }
}
