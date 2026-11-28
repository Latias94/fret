//! Static dependencies and reusable evaluation for binding expressions.

use crate::{
    i18n::{L10nRequest, Localizer},
    value::{PathId, UiValue, ValueKey, value_at},
};
use CompiledExpr::{Direct, Format, Localize, StackOps};
use ExprOp::{Apply, Field, Literal, Nested, Path};
use Operator::{ClearLengthOr, LengthOr};
use UiValue::{Bool, F64, I64, Null, Str};
use smallvec::{SmallVec, smallvec};
use smol_str::SmolStr;
use std::cmp::Ordering::{Equal, Greater, Less};
use std::{fmt::Write, slice, sync::Arc};
use thiserror::Error;
type Dependencies = SmallVec<[PathId; 4]>;
type Ops = SmallVec<[ExprOp; 8]>;
const LOCALE: PathId = PathId::LOCALE_REV;
#[derive(Debug, Clone, PartialEq)]
pub enum CompiledExpr {
    Direct(PathId),
    Format(ExprCode),
    StackOps(ExprCode),
    Localize {
        key: SmolStr,
        attr: Option<SmolStr>,
        args: Box<LocalizeArgs>,
        fallback: Option<SmolStr>,
    },
}
#[derive(Debug, Clone, PartialEq)]
enum ExprOp {
    Path(PathId),
    Literal(UiValue),
    Nested(Arc<CompiledExpr>),
    Field(SmolStr),
    Apply(Operator),
}
/// Compiled operations and their static store dependencies.
#[derive(Debug, Default, Clone, PartialEq)]
pub struct ExprCode {
    ops: Ops,
    deps: Dependencies,
}
impl ExprCode {
    fn new(ops: Ops, locale: bool) -> Self {
        let mut deps = Dependencies::from_iter((locale && !ops.is_empty()).then_some(LOCALE));
        for &path in ops.iter().flat_map(ExprOp::paths) {
            deps.extend((!deps.contains(&path)).then_some(path));
        }
        Self { ops, deps }
    }
}
/// Named localization operands and their dense request slots.
#[derive(Debug, Default, Clone, PartialEq)]
pub struct LocalizeArgs {
    names: SmallVec<[(SmolStr, PathId); 4]>,
    code: ExprCode,
}
/// Buffers retained across evaluations by the data store.
#[derive(Debug, Default)]
pub struct EvalScratch {
    text: String,
    localized: String,
    stack: SmallVec<[UiValue; 8]>,
}
#[derive(Debug, Clone, PartialEq, Eq, Error)]
#[error("expression at byte {offset}: {message}")]
pub struct ExprError {
    pub offset: usize,
    pub message: &'static str,
}

type Parsed<T> = Result<T, ExprError>;
fn error(offset: usize, message: &'static str) -> ExprError {
    ExprError { offset, message }
}
impl CompiledExpr {
    pub fn literal(value: UiValue) -> Self {
        Self::stack(smallvec![Literal(value)])
    }
    pub(crate) fn constant(&self) -> Option<&UiValue> {
        let StackOps(code) = self else { return None };
        match &code.ops[..] {
            [Literal(value)] => Some(value),
            _ => None,
        }
    }
    pub(crate) fn direct_path(&self) -> Option<PathId> {
        match self {
            Direct(path) => Some(*path),
            _ => None,
        }
    }
    pub(crate) fn length_or(
        primary: &Arc<Self>,
        fallback: Option<Arc<Self>>,
        seed: &UiValue,
        clear: bool,
    ) -> Arc<Self> {
        Arc::new(Self::stack(smallvec![
            Nested(primary.clone()),
            fallback.map_or_else(|| Literal(seed.clone()), Nested),
            Apply(if clear { ClearLengthOr } else { LengthOr }),
        ]))
    }
    /// Compiles a single bare or brace-wrapped expression, ignoring outer whitespace.
    pub fn compile_expr(source: &str, mut resolve: impl FnMut(&str) -> PathId) -> Parsed<Self> {
        let (expr, tail) = parse_expression(source, source.len(), &mut resolve)?;
        let offset = source.len() - tail.trim_start().len();
        let complete = (offset == source.len()).then_some(expr);
        complete.ok_or(error(offset, "trailing expression input"))
    }
    /// Interpolates `{expr}` segments and preserves surrounding text verbatim.
    pub fn compile_template(source: &str, mut resolve: impl FnMut(&str) -> PathId) -> Parsed<Self> {
        let mut segments = Ops::new();
        let mut rest = source;
        while let Some(open) = rest.find(['{', '}']) {
            let (prefix, inner) = rest.split_at(open);
            if inner.starts_with('}') {
                return Err(error(source.len() - inner.len(), "unexpected `}`"));
            }
            let (expr, tail) = parse_expression(inner, source.len(), &mut resolve)?;
            if segments.is_empty() && prefix.is_empty() && tail.is_empty() {
                return Ok(expr);
            }
            segments.extend((!prefix.is_empty()).then(|| Literal(Str(prefix.into()))));
            segments.push(expr.into_operand());
            rest = tail;
        }
        if segments.is_empty() {
            return Ok(Self::literal(Str(source.into())));
        }
        segments.extend((!rest.is_empty()).then(|| Literal(Str(rest.into()))));
        Ok(Self::Format(ExprCode::new(segments, false)))
    }
    /// Sets the fallback for translations in a template or a bare localization expression.
    pub fn set_fallback(&mut self, fallback: Option<&str>) {
        match self {
            Self::Localize { fallback: text, .. } => *text = fallback.map(SmolStr::new),
            Self::Format(code) => {
                for op in &mut code.ops {
                    if let Nested(expr) = op {
                        Arc::make_mut(expr).set_fallback(fallback);
                    }
                }
            }
            _ => {}
        }
    }
    /// Lists each statically read path once, including the locale revision for translations.
    pub fn dependencies(&self) -> impl Iterator<Item = PathId> + '_ {
        self.paths().iter().copied()
    }
    fn paths(&self) -> &[PathId] {
        match self {
            Self::Direct(path) => slice::from_ref(path),
            Self::Format(code) | Self::StackOps(code) => &code.deps,
            Self::Localize { args, .. } if !args.code.deps.is_empty() => &args.code.deps,
            Self::Localize { .. } => &[LOCALE],
        }
    }
    pub(crate) fn substitute(&self, map: &mut impl FnMut(PathId) -> CompiledExpr) -> CompiledExpr {
        let mut result = self.clone();
        let code = match &mut result {
            Direct(path) => return map(*path),
            Format(code) | StackOps(code) => code,
            Localize { args, .. } => &mut args.code,
        };
        for op in &mut code.ops {
            *op = match op {
                Path(path) => map(*path).into_operand(),
                Nested(expr) => expr.substitute(map).into_operand(),
                _ => continue,
            };
        }
        let ops = std::mem::take(&mut code.ops);
        if matches!(self, StackOps(_)) {
            return Self::stack(ops);
        }
        *code = ExprCode::new(ops, matches!(self, Localize { .. }));
        result
    }
    /// Reads a dotted object field while retaining the object's dependencies.
    pub(crate) fn project(&self, fields: &str) -> CompiledExpr {
        Self::stack(smallvec![self.clone().into_operand(), Field(fields.into())])
    }
    pub(crate) fn selector(&self) -> Option<(PathId, ValueKey)> {
        let StackOps(code) = self else { return None };
        use Operator::{Eq, Ne, Select};
        let (lhs, rhs, rest) = match &code.ops[..] {
            [Nested(expr), fallback, Apply(LengthOr | ClearLengthOr)] => {
                let (path, value) = expr.selector()?;
                return (!fallback.paths().contains(&path)).then_some((path, value));
            }
            [lhs, rhs, Apply(Eq | Ne), rest @ ..] => (lhs, rhs, rest),
            _ => return None,
        };
        let (id, value) = match (lhs, rhs) {
            (Path(id), Literal(value)) | (Literal(value), Path(id)) => (*id, value),
            _ => return None,
        };
        let independent = |op: &ExprOp| !op.paths().contains(&id);
        match rest {
            [] => {}
            [yes, no, Apply(Select)] if independent(yes) && independent(no) => {}
            _ => return None,
        }
        Some((id, ValueKey::try_from(value).ok()?))
    }
    fn stack(ops: Ops) -> Self {
        match ops.as_slice() {
            [Path(path)] => Self::Direct(*path),
            [Literal(object), Field(fields)] => Self::literal(field(object, fields).clone()),
            _ => Self::StackOps(ExprCode::new(ops, false)),
        }
    }
    fn into_operand(self) -> ExprOp {
        match self {
            Direct(path) => Path(path),
            StackOps(mut code) if code.ops.len() == 1 => code.ops.remove(0),
            _ => Nested(Arc::new(self)),
        }
    }
    /// Evaluates against dense path slots. Missing paths and invalid operations yield `Null`.
    pub fn evaluate(
        &self,
        values: &[UiValue],
        localizer: Option<&dyn Localizer>,
        scratch: &mut EvalScratch,
        previous: Option<&UiValue>,
    ) -> UiValue {
        Eval {
            values,
            localizer,
            scratch,
            previous,
        }
        .value(self)
    }
}
impl ExprOp {
    fn paths(&self) -> &[PathId] {
        match self {
            Path(path) => slice::from_ref(path),
            Nested(expr) => expr.paths(),
            _ => &[],
        }
    }
}
fn field<'a>(object: &'a UiValue, fields: &str) -> &'a UiValue {
    fields
        .split('.')
        .try_fold(object, |value, field| match value {
            UiValue::Object(fields) => fields.get(field),
            _ => None,
        })
        .unwrap_or(&Null)
}

struct Eval<'a> {
    values: &'a [UiValue],
    localizer: Option<&'a dyn Localizer>,
    scratch: &'a mut EvalScratch,
    previous: Option<&'a UiValue>,
}
impl Eval<'_> {
    fn value(&mut self, expr: &CompiledExpr) -> UiValue {
        let base = self.scratch.text.len();
        if let Some(value) = self.append(expr) {
            return value;
        }
        let text = &self.scratch.text[base..];
        let value = match self.previous {
            Some(Str(previous)) if previous.as_ref() == text => Arc::clone(previous),
            _ => Arc::from(text),
        };
        self.scratch.text.truncate(base);
        Str(value)
    }
    fn append(&mut self, expr: &CompiledExpr) -> Option<UiValue> {
        match expr {
            Direct(path) => return Some(value_at(self.values, *path).clone()),
            StackOps(code) => {
                let base = self.run(&code.ops);
                return Some(self.scratch.stack.drain(base..).next().unwrap_or(Null));
            }
            Format(code) => {
                for op in &code.ops {
                    let out = &mut self.scratch.text;
                    match op {
                        Path(path) => write_value(out, value_at(self.values, *path)),
                        Literal(value) => write_value(out, value),
                        Nested(expr) => {
                            if let Some(value) = self.append(expr) {
                                write_value(&mut self.scratch.text, &value);
                            }
                        }
                        _ => unreachable!("formats contain operands"),
                    }
                }
            }
            Localize {
                key,
                attr,
                args,
                fallback,
            } => {
                let mut text = fallback.as_deref().unwrap_or(key);
                if let Some(host) = self.localizer {
                    let base = self.run(&args.code.ops);
                    let out = &mut self.scratch.localized;
                    out.clear();
                    let request = L10nRequest {
                        key,
                        attr: attr.as_deref(),
                        args: &args.names,
                        values: &self.scratch.stack[base..],
                    };
                    if host.format(&request, out) {
                        text = out;
                    }
                    self.scratch.stack.truncate(base);
                }
                self.scratch.text.push_str(text);
            }
        }
        None
    }
    fn run(&mut self, ops: &[ExprOp]) -> usize {
        // The compiler balances each expression above the caller's stack frame.
        let base = self.scratch.stack.len();
        for op in ops {
            let stack = &mut self.scratch.stack;
            let value = match op {
                Path(path) => value_at(self.values, *path).clone(),
                Literal(value) => value.clone(),
                Nested(expr) => self.value(expr),
                Field(fields) => field(&stack.pop().unwrap_or(Null), fields).clone(),
                Apply(op) => {
                    let start = stack.len() - op.arity();
                    let value = op.evaluate(&stack[start..]);
                    stack.truncate(start);
                    value
                }
            };
            self.scratch.stack.push(value);
        }
        base
    }
}
fn write_value(out: &mut String, value: &UiValue) {
    let _ = match value {
        Str(value) => out.write_str(value),
        Bool(value) => write!(out, "{value}"),
        I64(value) => write!(out, "{value}"),
        F64(value) => write!(out, "{value}"),
        _ => Ok(()),
    };
}

// Operator spelling and precedence are shared by the parser and the bytecode.
macro_rules! operators {
    ($([$($symbol:literal => $binary:ident),+]),+;
     $($function:literal => $call:ident($args:literal)),+;
     $($other:ident($arity:literal)),+) => {
        #[derive(Debug, Clone, Copy, PartialEq, Eq)]
        enum Operator { $($($binary,)+)+ $($call,)+ $($other,)+ }
        const BINARY: &[&[(&str, Operator)]] = &[$(&[$(($symbol, Operator::$binary)),+]),+];
        impl Operator {
            fn named(name: &str) -> Option<Self> {
                match name { $($function => Some(Self::$call),)+ _ => None }
            }
            fn arity(self) -> usize {
                match self { $(Self::$call => $args,)+ $(Self::$other => $arity,)+ Self::Select => 3, _ => 2 }
            }
        }
    };
}
operators!(
    ["?" => Select], ["||" => Or], ["&&" => And], ["==" => Eq, "!=" => Ne],
    ["<=" => Le, ">=" => Ge, "<" => Lt, ">" => Gt], ["+" => Add, "-" => Sub],
    ["*" => Mul, "/" => Div, "%" => Rem];
    "clamp" => Clamp(3), "min" => Min(2), "max" => Max(2), "round" => Round(1);
    Neg(1), Not(1), LengthOr(2), ClearLengthOr(2)
);
impl Operator {
    fn evaluate(self, args: &[UiValue]) -> UiValue {
        use Operator::*;
        match (self, args) {
            (Not, [Bool(value)]) => Bool(!value),
            (Neg, [I64(value)]) => value.checked_neg().map_or(Null, I64),
            (Round, [I64(value)]) => I64(*value),
            (Neg, [F64(value)]) => finite(-value),
            (Round, [F64(value)]) => finite(value.round()),
            (Select, [Bool(test), yes, no]) => (if *test { yes } else { no }).clone(),
            (And | Or, [Bool(value), _]) if *value == (self == Or) => Bool(*value),
            (And | Or, [Bool(_), Bool(rhs)]) => Bool(*rhs),
            (Eq | Ne, [I64(integer), float @ F64(_)] | [float @ F64(_), I64(integer)]) => {
                Bool((ValueKey::try_from(float) == Ok(ValueKey::I64(*integer))) == (self == Eq))
            }
            (Eq | Ne, [lhs, rhs]) => Bool((lhs == rhs) == (self == Eq)),
            (Clamp, [I64(value), I64(low), I64(high)]) => {
                let clamped = (low <= high).then(|| (*value).clamp(*low, *high));
                clamped.map_or(Null, I64)
            }
            (Clamp, [value, low, high]) => match (number(value), number(low), number(high)) {
                (v, a, b) if a <= b => finite(v.clamp(a, b)),
                _ => Null,
            },
            (LengthOr | ClearLengthOr, [primary, fallback]) => match primary.length() {
                Some(_) if self == ClearLengthOr => Null,
                Some(_) => primary.clone(),
                None => fallback.clone(),
            },
            (Add, [a, b]) => arithmetic(a, b, i64::checked_add, |a, b| a + b),
            (Sub, [a, b]) => arithmetic(a, b, i64::checked_sub, |a, b| a - b),
            (Mul, [a, b]) => arithmetic(a, b, i64::checked_mul, |a, b| a * b),
            (Rem, [a, b]) => arithmetic(a, b, i64::checked_rem, |a, b| a % b),
            (Min, [a, b]) => arithmetic(a, b, |a, b| Some(a.min(b)), f64::min),
            (Max, [a, b]) => arithmetic(a, b, |a, b| Some(a.max(b)), f64::max),
            (Div, [a, b]) => finite(number(a) / number(b)),
            (Lt | Le | Gt | Ge, [a, b]) => {
                let order = match (a, b) {
                    (I64(a), I64(b)) => Some(a.cmp(b)),
                    _ => number(a).partial_cmp(&number(b)),
                };
                match order {
                    Some(Less) => Bool(matches!(self, Lt | Le)),
                    Some(Greater) => Bool(matches!(self, Gt | Ge)),
                    Some(Equal) => Bool(matches!(self, Le | Ge)),
                    None => Null,
                }
            }
            _ => Null,
        }
    }
}
fn arithmetic(
    a: &UiValue,
    b: &UiValue,
    int: impl FnOnce(i64, i64) -> Option<i64>,
    float: impl FnOnce(f64, f64) -> f64,
) -> UiValue {
    if let (I64(a), I64(b)) = (a, b) {
        return int(*a, *b).map_or(Null, I64);
    }
    match (number(a), number(b)) {
        (a, b) if a.is_finite() && b.is_finite() => finite(float(a, b)),
        _ => Null,
    }
}
fn number(value: &UiValue) -> f64 {
    match value {
        I64(value) => *value as f64,
        F64(value) if value.is_finite() => *value,
        _ => f64::NAN,
    }
}
fn finite(value: f64) -> UiValue {
    if value.is_finite() { F64(value) } else { Null }
}
type Syntax<T> = Result<T, &'static str>;

struct Parser<'a, 'r> {
    rest: &'a str,
    resolve: &'r mut dyn FnMut(&str) -> PathId,
    ops: Ops,
}
fn parse_expression<'a>(
    source: &'a str,
    end: usize,
    resolve: &mut dyn FnMut(&str) -> PathId,
) -> Parsed<(CompiledExpr, &'a str)> {
    let rest = source.trim_start();
    let ops = Ops::new();
    let mut parser = Parser { rest, resolve, ops };
    let wrapped = parser.eat("{").is_some();
    let translate = parser.rest.strip_prefix('t').map(str::trim_start);
    let expr = if let Some(rest) = translate.and_then(|text| text.strip_prefix('(')) {
        parser.advance(rest);
        parser.localize()
    } else {
        parser
            .expression(0, 0)
            .map(|()| CompiledExpr::stack(parser.ops))
    }
    .map_err(|message| error(end - parser.rest.len(), message))?;
    let mut tail = parser.rest;
    if wrapped {
        tail = tail
            .strip_prefix('}')
            .ok_or(error(end - tail.len(), "expected `}`"))?;
    }
    Ok((expr, tail))
}
impl<'a> Parser<'a, '_> {
    fn advance(&mut self, rest: &'a str) -> &'a str {
        let source = std::mem::replace(&mut self.rest, rest.trim_start());
        &source[..source.len() - rest.len()]
    }
    fn eat(&mut self, text: &str) -> Option<()> {
        self.advance(self.rest.strip_prefix(text)?);
        Some(())
    }
    fn expression(&mut self, min: usize, depth: u8) -> Syntax<()> {
        use Operator::Select;
        if depth == 64 {
            return Err("expression nesting is too deep");
        }
        let depth = depth + 1;
        self.prefix(depth)?;
        while let Some((operator, precedence)) = self.infix(min) {
            if operator == Select {
                self.expression(0, depth)?;
                self.eat(":").ok_or("expected `:`")?;
            }
            self.expression(precedence + usize::from(operator != Select), depth)?;
            self.ops.push(Apply(operator));
        }
        Ok(())
    }
    fn infix(&mut self, min: usize) -> Option<(Operator, usize)> {
        for (precedence, group) in BINARY.iter().enumerate().skip(min) {
            if let Some(&(_, op)) = group.iter().find(|(text, _)| self.eat(text).is_some()) {
                return Some((op, precedence));
            }
        }
        None
    }
    fn prefix(&mut self, depth: u8) -> Syntax<()> {
        use Operator::{Neg, Not};
        let op = if let Some(value) = self.number()? {
            Literal(value)
        } else if let Some(ch @ ('!' | '-')) = self.rest.chars().next() {
            self.advance(&self.rest[1..]);
            self.expression(BINARY.len(), depth)?;
            Apply(if ch == '!' { Not } else { Neg })
        } else if self.rest.starts_with(['\'', '"']) {
            Literal(Str(self.quoted(None)?.into()))
        } else {
            let name = self.name();
            if self.eat("(").is_some() {
                let op = name.map(|name| Operator::named(name).ok_or("unknown function"));
                return self.group(op.transpose()?, depth);
            }
            match name.ok_or("expected an expression")? {
                "true" => Literal(Bool(true)),
                "false" => Literal(Bool(false)),
                "null" => Literal(Null),
                path => Path((self.resolve)(path)),
            }
        };
        self.ops.push(op);
        Ok(())
    }
    fn group(&mut self, op: Option<Operator>, depth: u8) -> Syntax<()> {
        self.expression(0, depth)?;
        for _ in 1..op.map_or(1, Operator::arity) {
            self.eat(",").ok_or("expected `,`")?;
            self.expression(0, depth)?;
        }
        self.eat(")").ok_or("expected `)`")?;
        self.ops.extend(op.map(Apply));
        Ok(())
    }
    fn localize(&mut self) -> Syntax<CompiledExpr> {
        let key = self.quoted(Some("expected a nonempty localization key"))?;
        let mut attr = None;
        let mut args = LocalizeArgs::default();
        while self.eat(",").is_some() {
            let name = self.name().ok_or("expected a localization argument name")?;
            self.eat("=").ok_or("expected `=`")?;
            if name == "attr" && attr.is_none() && self.rest.starts_with(['\'', '"']) {
                attr = Some(self.quoted(None)?.into());
                continue;
            }
            if args.names.iter().any(|(existing, _)| existing == name) {
                return Err("duplicate localization argument");
            }
            let path = self.name().ok_or("expected a named path or `attr='...'`")?;
            args.names
                .push((name.into(), PathId(args.names.len() as u32)));
            args.code.ops.push(Path((self.resolve)(path)));
        }
        self.eat(")").ok_or("expected `)`")?;
        args.code = ExprCode::new(args.code.ops, true);
        Ok(Localize {
            key: key.into(),
            attr,
            args: Box::new(args),
            fallback: None,
        })
    }
    fn quoted(&mut self, empty_error: Option<&'static str>) -> Syntax<String> {
        let mut chars = self.rest.chars();
        let Some(quote @ ('\'' | '"')) = chars.next() else {
            return Err("expected a quoted string");
        };
        let mut text = String::new();
        while let Some(ch) = chars.next() {
            if ch == quote {
                if let Some(error) = empty_error.filter(|_| text.trim().is_empty()) {
                    return Err(error);
                }
                self.advance(chars.as_str());
                return Ok(text);
            }
            text.push(match ch {
                '\\' => match chars.next() {
                    Some('n') => '\n',
                    Some('r') => '\r',
                    Some('t') => '\t',
                    Some(ch @ ('\\' | '\'' | '"')) => ch,
                    _ => return Err("unknown string escape"),
                },
                ch => ch,
            });
        }
        Err("unterminated string")
    }
    fn name(&mut self) -> Option<&'a str> {
        let part = |ch: char| ch == '_' || ch.is_alphanumeric();
        let token = self.rest.starts_with('$');
        let start = |ch: char| ch == '_' || ch.is_alphabetic() || token && ch.is_ascii_digit();
        let name = &self.rest[usize::from(token)..];
        let mut rest = name.strip_prefix(start)?.trim_start_matches(part);
        let separator = if token { ['.', '-'].as_slice() } else { &['.'] };
        while let Some(next) = rest
            .strip_prefix("::")
            .or_else(|| rest.strip_prefix(separator))
            .and_then(|segment| segment.strip_prefix(start))
        {
            rest = next.trim_start_matches(part);
        }
        Some(self.advance(rest))
    }
    fn number(&mut self) -> Syntax<Option<UiValue>> {
        let negative = self.rest.starts_with('-');
        let input = self.rest[usize::from(negative)..].trim_start();
        let digit = |ch: char| ch.is_ascii_digit();
        if !input.strip_prefix('.').unwrap_or(input).starts_with(digit) {
            return Ok(None);
        }
        let whole = input.trim_start_matches(digit);
        let fraction = whole.strip_prefix('.').unwrap_or(whole);
        let mut tail = fraction.trim_start_matches(digit);
        if let Some(exp) = tail.strip_prefix(['e', 'E']) {
            let exp = exp.strip_prefix(['+', '-']).unwrap_or(exp);
            tail = exp.trim_start_matches(digit);
        }
        let number = &input[..input.len() - tail.len()];
        let invalid = "invalid or out-of-range number";
        let value = if number.contains(['.', 'e', 'E']) {
            let value: f64 = number.parse().map_err(|_| invalid)?;
            finite(if negative { -value } else { value })
        } else {
            let value: i128 = number.parse().map_err(|_| invalid)?;
            i64::try_from(if negative { -value } else { value }).map_or(Null, I64)
        };
        if matches!(value, Null) {
            return Err(invalid);
        }
        self.advance(tail);
        Ok(Some(value))
    }
}
