//! Static dependencies and reusable evaluation for binding expressions.

use crate::{
    i18n::{L10nRequest, Localizer},
    macros::{accessors, data_records},
    value::{PathId, UiValue, ValueKey, ValueSlots, value_at},
};
use CompiledExpr::{Direct, Format, Localize, StackOps};
use ExprOp::*;
use UiValue::{Bool, F64, I64, Null, Str};
use smallvec::{SmallVec, smallvec};
use smol_str::SmolStr;
use std::{
    borrow::Cow,
    fmt::{self, Write},
    mem, slice,
    sync::Arc,
};
use thiserror::Error;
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
        fn stack(ops: Ops) -> Self = match ops.as_slice() {
            [Path(path)] => Direct(*path),
            [Literal(value), op @ Field(_)] => Self::literal(op.evaluate(slice::from_ref(value))),
            _ => StackOps(ExprCode(Program::pack(ops, (), false))),
        };
        /// Compiles a single bare or brace-wrapped expression, ignoring outer whitespace.
        pub fn compile_expr(source: &str, resolve: impl FnMut(&str) -> PathId) -> Parsed<Self> = Parser::compile(source, resolve, false);
        /// Interpolates `{expr}` segments and preserves surrounding text verbatim.
        pub fn compile_template(source: &str, resolve: impl FnMut(&str) -> PathId) -> Parsed<Self> = Parser::compile(source, resolve, true);
        /// Lists each static path once, including the locale revision for translations.
        pub fn dependencies(&self) -> impl Iterator<Item = PathId> + '_ = self.paths().iter().copied();
        /// Evaluates against dense path slots. Missing paths and invalid operations yield `Null`.
        pub fn evaluate(&self, values: &[UiValue], localizer: Option<&dyn Localizer>, scratch: &mut EvalScratch,
            previous: Option<&UiValue>) -> UiValue = self.evaluate_limited(ValueSlots::dense(values), localizer, scratch, previous, usize::MAX).unwrap_or(Null);
    }
    /// Sets the fallback for translations in a template or a bare localization expression.
    pub fn set_fallback(&mut self, fallback: Option<&str>) {
        if let Localize { fallback: text, .. } = self {
            *text = fallback.map(SmolStr::new);
        } else if let Format(code) = self {
            for op in &mut code.0.ops {
                let Nested(expr) = op else { continue };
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
        match code.0.ops.as_slice() {
            [Nested(expr), fallback, LengthOr(_)] => {
                let (path, value) = expr.selector()?;
                (!fallback.reads(path)).then_some((path, value))
            }
            [Path(id), Literal(value), Eq | Ne, tail @ ..]
            | [Literal(value), Path(id), Eq | Ne, tail @ ..]
                if tail.is_empty()
                    || matches!(tail, [a, b, Select] if !a.reads(*id) && !b.reads(*id)) =>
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
    accessors! {
        fn eval(&mut self, expr: &CompiledExpr, inputs: &EvalInputs<'_>, append_end: Option<usize>) -> Result<UiValue, fmt::Error> = {
            let text_base = self.text.len();
            let end = append_end.unwrap_or(text_base.saturating_add(inputs.max_bytes));
            let stack_base = self.stack.len();
            match expr {
                Direct(path) => return Ok(value_at(inputs.values, *path).clone()),
                StackOps(code) => {
                    self.run(&code.0.ops, inputs, None)?;
                    return Ok(self.stack.drain(stack_base..).next().unwrap_or(Null));
                }
                Format(code) => self.run(&code.0.ops, inputs, Some(end))?,
                Localize { key, attr, args, fallback } => {
                    let mut text = fallback.as_deref().unwrap_or(key);
                    if let Some(host) = inputs.localizer {
                        self.run(&args.0.ops, inputs, None)?;
                        let values = &self.stack[stack_base..];
                        if values.iter().any(|value| {
                            value.as_str().is_some_and(|text| text.len() > inputs.max_bytes)
                        }) {
                            return Err(fmt::Error);
                        }
                        let out = &mut self.localized;
                        out.clear();
                        let request = L10nRequest {
                            key, attr: attr.as_deref(), args: &args.0.names, values,
                        };
                        if host.format(&request, out) {
                            text = out;
                        }
                        self.stack.truncate(stack_base);
                    }
                    let result = BoundedText { text: &mut self.text, end }.write_str(text);
                    if self.localized.len() > inputs.max_bytes {
                        self.localized = String::new();
                    }
                    result?;
                }
            }
            // Nested text can flow straight into the caller's output.
            if append_end.is_some() {
                return Ok(Null);
            }
            let text = &self.text[text_base..];
            let value = match inputs.previous {
                Some(Str(previous)) if previous.as_ref() == text => Arc::clone(previous),
                _ => Arc::from(text),
            };
            self.text.truncate(text_base);
            Ok(Str(value))
        };
        fn run(&mut self, ops: &[ExprOp], inputs: &EvalInputs<'_>, output: Option<usize>) -> fmt::Result = {
            // The compiler balances each expression above the caller's stack frame.
            for op in ops {
                let stack = &mut self.stack;
                let value = match op {
                    Path(path) => Cow::Borrowed(value_at(inputs.values, *path)),
                    Literal(value) => Cow::Borrowed(value),
                    Nested(expr) => Cow::Owned(self.eval(expr, inputs, output)?),
                    op => {
                        let start = stack.len() - op.arity();
                        let value = op.evaluate(&stack[start..]);
                        stack.truncate(start);
                        Cow::Owned(value)
                    }
                };
                if let Some(end) = output {
                    let mut out = BoundedText { text: &mut self.text, end };
                    match value.as_ref() {
                        Str(value) => out.write_str(value),
                        Bool(value) => write!(out, "{value}"),
                        I64(value) => write!(out, "{value}"),
                        F64(value) => write!(out, "{value}"),
                        _ => Ok(()),
                    }?;
                } else {
                    self.stack.push(value.into_owned());
                }
            }
            Ok(())
        };
    }
}

// Numeric instructions share checked integer and finite float operand decoding.
macro_rules! numeric {
    ($args:expr, ([$($operand:ident),+] => $integer:expr, $float:expr)) => {
        match $args {
            [$(I64($operand)),+] => $integer,
            [$($operand),+] => {
                $(let Some($operand) = number($operand) else { return Null };)+
                $float
            }
            _ => Null,
        }
    };
}

// The instruction table supplies the parser's spelling, precedence, and arity.
macro_rules! instructions {
    ($($power:literal [$($token:literal => $binary:ident $(= $binary_eval:tt)?),+]),+;
     $($name:literal => $call:ident($args:literal) $(= $call_eval:tt)?),+;
     $($prefix:literal => $unary:ident $(= $unary_eval:tt)?),+;
     $($special:tt)+) => {
        #[derive(Debug, Clone, PartialEq)]
        enum ExprOp {
            Path(PathId), Literal(UiValue), Nested(Arc<CompiledExpr>), Field(SmolStr), LengthOr(bool),
            $($($binary,)+)+ $($call,)+ $($unary,)+
        }
        static BINARY: &[(&str, ExprOp, usize)] = &[$($(($token, ExprOp::$binary, $power),)+)+];
        static PREFIX: &[(&str, ExprOp)] = &[$(($prefix, ExprOp::$unary)),+];
        impl ExprOp {
            fn paths(&self) -> &[PathId] {
                match self {
                    Path(path) => slice::from_ref(path),
                    Nested(expr) => expr.paths(),
                    _ => &[],
                }
            }
            fn reads(&self, path: PathId) -> bool { self.paths().contains(&path) }
            fn named(name: &str) -> Syntax<Self> {
                match name { $($name => Ok(Self::$call),)+ _ => Err("unknown function") }
            }
            fn arity(&self) -> usize {
                match self { $(Self::$call => $args,)+ $(Self::$unary => 1,)+ Field(_) => 1, Select => 3, _ => 2 }
            }
            fn evaluate(&self, args: &[UiValue]) -> UiValue {
                match (self, args) {
                    $($($((Self::$binary, args) => numeric!(args, $binary_eval),)?)+)+
                    $($((Self::$call, args) => numeric!(args, $call_eval),)?)+
                    $($((Self::$unary, args) => numeric!(args, $unary_eval),)?)+
                    $($special)+
                    _ => Null,
                }
            }
        }
    };
}
instructions!(
    0 ["?" => Select], 1 ["||" => Or], 2 ["&&" => And], 3 ["==" => Eq, "!=" => Ne],
    4 ["<=" => Le = ([a, b] => Bool(a <= b), Bool(a <= b)),
     ">=" => Ge = ([a, b] => Bool(a >= b), Bool(a >= b)),
     "<" => Lt = ([a, b] => Bool(a < b), Bool(a < b)),
     ">" => Gt = ([a, b] => Bool(a > b), Bool(a > b))],
    5 ["+" => Add = ([a, b] => a.checked_add(*b).map_or(Null, I64), finite(a + b)),
     "-" => Sub = ([a, b] => a.checked_sub(*b).map_or(Null, I64), finite(a - b))],
    6 ["*" => Mul = ([a, b] => a.checked_mul(*b).map_or(Null, I64), finite(a * b)),
     "/" => Div = ([a, b] => finite(*a as f64 / *b as f64), finite(a / b)),
     "%" => Rem = ([a, b] => a.checked_rem(*b).map_or(Null, I64), finite(a % b))];
    "clamp" => Clamp(3) = ([a, low, high] =>
        if low <= high { I64((*a).clamp(*low, *high)) } else { Null },
        if low <= high { finite(a.clamp(low, high)) } else { Null }),
    "min" => Min(2) = ([a, b] => I64(*a.min(b)), finite(a.min(b))),
    "max" => Max(2) = ([a, b] => I64(*a.max(b)), finite(a.max(b))),
    "round" => Round(1) = ([a] => I64(*a), finite(a.round()));
    "-" => Neg = ([a] => a.checked_neg().map_or(Null, I64), finite(-a)), "!" => Not;
    (Field(path), [object]) => {
        let mut value = object;
        for key in path.split('.') {
            let UiValue::Object(fields) = value else { return Null };
            value = fields.get(key).unwrap_or(&Null);
        }
        value.clone()
    },
    (Not, [Bool(value)]) => Bool(!value),
    (Select, [Bool(test), yes, no]) => (if *test { yes } else { no }).clone(),
    (op @ (And | Or), [Bool(value), _]) if *value == matches!(op, Or) => Bool(*value),
    (And | Or, [Bool(_), Bool(rhs)]) => Bool(*rhs),
    (op @ (Eq | Ne), [I64(integer), float @ F64(_)] | [float @ F64(_), I64(integer)]) => Bool(
        (ValueKey::try_from(float) == Ok(ValueKey::I64(*integer))) == matches!(op, Eq),
    ),
    (op @ (Eq | Ne), [lhs, rhs]) => Bool((lhs == rhs) == matches!(op, Eq)),
    (LengthOr(clear), [primary, fallback]) => match primary.length() {
        Some(_) if *clear => Null,
        Some(_) => primary.clone(),
        None => fallback.clone(),
    },
);
accessors! {
    fn number(value: &UiValue) -> Option<f64> = match value {
        I64(value) => Some(*value as f64), F64(value) if value.is_finite() => Some(*value), _ => None,
    };
    fn finite(value: f64) -> UiValue = if value.is_finite() { F64(value) } else { Null };
    fn text_operand(text: &str) -> Option<ExprOp> = (!text.is_empty()).then(|| Literal(Str(text.into())));
}
type Syntax<T> = Result<T, &'static str>;

struct Parser<'a, R> {
    rest: &'a str,
    resolve: R,
}
impl<'a, R: FnMut(&str) -> PathId> Parser<'a, R> {
    fn compile(rest: &'a str, resolve: R, template: bool) -> Parsed<CompiledExpr> {
        let mut parser = Self { rest, resolve };
        parser.source(template).map_err(|message| ExprError {
            offset: rest.len() - parser.rest.len(),
            message,
        })
    }
    fn source(&mut self, template: bool) -> Syntax<CompiledExpr> {
        if !template {
            self.rest = self.rest.trim_start();
            let expr = self.segment()?;
            self.rest = self.rest.trim_start();
            return self
                .rest
                .is_empty()
                .then_some(expr)
                .ok_or("trailing expression input");
        }
        let mut segments = Ops::new();
        while let Some(at) = self.rest.find(['{', '}']) {
            let prefix = self.advance(&self.rest[at..]);
            if self.rest.starts_with('}') {
                return Err("unexpected `}`");
            }
            segments.extend(text_operand(prefix));
            let expr = self.segment()?;
            if segments.is_empty() && self.rest.is_empty() {
                return Ok(expr);
            }
            segments.push(expr.into_operand());
        }
        if segments.is_empty() {
            return Ok(CompiledExpr::literal(Str(self.rest.into())));
        }
        segments.extend(text_operand(self.rest));
        Ok(Format(ExprCode(Program::pack(segments, (), false))))
    }
    fn segment(&mut self) -> Syntax<CompiledExpr> {
        let wrapped = self.eat("{").is_some();
        let call = self
            .rest
            .strip_prefix('t')
            .and_then(|tail| tail.trim_start().strip_prefix('('));
        let expr = if let Some(tail) = call {
            self.advance(tail);
            self.localize()?
        } else {
            let mut ops = Ops::new();
            self.expression(&mut ops, 0, 0)?;
            CompiledExpr::stack(ops)
        };
        if wrapped {
            self.rest = self.rest.strip_prefix('}').ok_or("expected `}`")?;
        }
        Ok(expr)
    }
    accessors! {
        fn advance(&mut self, rest: &'a str) -> &'a str = {
            let source = mem::replace(&mut self.rest, rest.trim_start());
            &source[..source.len() - rest.len()]
        };
        fn eat(&mut self, text: &str) -> Option<()> = { self.advance(self.rest.strip_prefix(text)?); Some(()) };
    }
    fn expression(&mut self, ops: &mut Ops, min: usize, depth: u8) -> Syntax<()> {
        if depth == 64 {
            return Err("expression nesting is too deep");
        }
        let depth = depth + 1;
        let prefix = if let Some(value) = self.number()? {
            Some(Literal(value))
        } else if let Some((_, op)) = PREFIX.iter().find(|(text, _)| self.eat(text).is_some()) {
            self.expression(ops, usize::MAX, depth)?;
            Some(op.clone())
        } else if self.rest.starts_with(['\'', '"']) {
            Some(Literal(Str(self.quoted(false)?.into())))
        } else {
            self.group_or_path(ops, depth)?
        };
        ops.extend(prefix);
        while let Some((_, operator, precedence)) = BINARY
            .iter()
            .find(|(text, _, power)| *power >= min && self.eat(text).is_some())
        {
            let right = if matches!(operator, Select) {
                self.expression(ops, 0, depth)?;
                self.eat(":").ok_or("expected `:`")?;
                *precedence
            } else {
                precedence + 1
            };
            self.expression(ops, right, depth)?;
            ops.push(operator.clone());
        }
        Ok(())
    }
    fn group_or_path(&mut self, ops: &mut Ops, depth: u8) -> Syntax<Option<ExprOp>> {
        let name = self.name();
        if self.eat("(").is_none() {
            return Ok(Some(match name.ok_or("expected an expression")? {
                "true" => Literal(Bool(true)),
                "false" => Literal(Bool(false)),
                "null" => Literal(Null),
                path => Path((self.resolve)(path)),
            }));
        }
        let op = name.map(ExprOp::named).transpose()?;
        self.expression(ops, 0, depth)?;
        for _ in 1..op.as_ref().map_or(1, ExprOp::arity) {
            self.eat(",").ok_or("expected `,`")?;
            self.expression(ops, 0, depth)?;
        }
        self.eat(")").ok_or("expected `)`")?;
        Ok(op)
    }
    fn localize(&mut self) -> Syntax<CompiledExpr> {
        let key = self.quoted(true)?;
        let mut attr = None;
        let mut names = NamedSlots::new();
        let mut ops = Ops::new();
        while self.eat(",").is_some() {
            let name = self.name().ok_or("expected a localization argument name")?;
            self.eat("=").ok_or("expected `=`")?;
            if name == "attr" && attr.is_none() && self.rest.starts_with(['\'', '"']) {
                attr = Some(self.quoted(false)?.into());
                continue;
            }
            if names.iter().any(|(existing, _)| existing == name) {
                return Err("duplicate localization argument");
            }
            let path = self.name().ok_or("expected a named path or `attr='...'`")?;
            names.push((name.into(), PathId(names.len() as u32)));
            ops.push(Path((self.resolve)(path)));
        }
        self.eat(")").ok_or("expected `)`")?;
        Ok(Localize {
            key: key.into(),
            attr,
            args: Box::new(LocalizeArgs(Program::pack(ops, names, true))),
            fallback: None,
        })
    }
    fn quoted(&mut self, key: bool) -> Syntax<String> {
        let mut chars = self.rest.chars();
        let Some(quote @ ('\'' | '"')) = chars.next() else {
            return Err("expected a quoted string");
        };
        let mut text = String::new();
        loop {
            match chars.next().ok_or("unterminated string")? {
                ch if ch == quote => break,
                '\\' => text.push(match chars.next() {
                    Some('n') => '\n',
                    Some('r') => '\r',
                    Some('t') => '\t',
                    Some(ch @ ('\\' | '\'' | '"')) => ch,
                    _ => return Err("unknown string escape"),
                }),
                ch => text.push(ch),
            }
        }
        if key && text.trim().is_empty() {
            return Err("expected a nonempty localization key");
        }
        self.advance(chars.as_str());
        Ok(text)
    }
    fn name(&mut self) -> Option<&'a str> {
        let part = |ch: char| ch == '_' || ch.is_alphanumeric();
        let token = self.rest.starts_with('$');
        let start = |ch: char| ch == '_' || ch.is_alphabetic() || token && ch.is_ascii_digit();
        let name = &self.rest[usize::from(token)..];
        let segment = |text: &'a str| Some(text.strip_prefix(start)?.trim_start_matches(part));
        let mut rest = segment(name)?;
        let separators = if token { &['.', '-'][..] } else { &['.'] };
        let after_sep = |tail: &'a str| {
            tail.strip_prefix("::")
                .or_else(|| tail.strip_prefix(separators))
        };
        while let Some(next) = after_sep(rest).and_then(segment) {
            rest = next;
        }
        Some(self.advance(rest))
    }
    fn number(&mut self) -> Syntax<Option<UiValue>> {
        let negative = self.rest.strip_prefix('-');
        let input = negative.map_or(self.rest, str::trim_start);
        let digit = |ch: char| ch.is_ascii_digit();
        if !input.strip_prefix('.').unwrap_or(input).starts_with(digit) {
            return Ok(None);
        }
        let digits = |text: &'a str| text.trim_start_matches(digit);
        let whole = digits(input);
        let mut tail = digits(whole.strip_prefix('.').unwrap_or(whole));
        if let Some(exp) = tail.strip_prefix(['e', 'E']) {
            tail = digits(exp.strip_prefix(['+', '-']).unwrap_or(exp));
        }
        let number = &input[..input.len() - tail.len()];
        let invalid = "invalid or out-of-range number";
        let sign = if negative.is_some() { -1 } else { 1 };
        let value = if number.contains(['.', 'e', 'E']) {
            let value = number.parse::<f64>().map_err(|_| invalid)? * sign as f64;
            value.is_finite().then_some(F64(value))
        } else {
            let value = number.parse::<i128>().map_err(|_| invalid)? * sign;
            i64::try_from(value).ok().map(I64)
        }
        .ok_or(invalid)?;
        self.advance(tail);
        Ok(Some(value))
    }
}
