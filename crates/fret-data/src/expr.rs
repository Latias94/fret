//! Static dependencies and reusable evaluation for binding expressions.

use std::borrow::Cow;
use std::fmt::Write;
use std::sync::Arc;

use smallvec::{SmallVec, smallvec};
use smol_str::SmolStr;
use thiserror::Error;

use crate::i18n::{L10nRequest, Localizer};
use crate::value::{PathId, UiValue, ValueKey, value_at};

type Dependencies = SmallVec<[PathId; 4]>;

#[derive(Debug, Clone, PartialEq)]
pub enum CompiledExpr {
    Direct(PathId),
    Format {
        segments: Vec<FormatSegment>,
        args: Dependencies,
    },
    StackOps {
        ops: SmallVec<[ExprOp; 8]>,
        deps: Dependencies,
    },
    Localize {
        key: SmolStr,
        attr: Option<SmolStr>,
        args: SmallVec<[(SmolStr, PathId); 4]>,
        fallback: Option<SmolStr>,
    },
}

#[derive(Debug, Clone, PartialEq)]
pub enum FormatSegment {
    Text(SmolStr),
    Expr(Box<CompiledExpr>),
}

#[derive(Debug, Clone, PartialEq)]
pub enum ExprOp {
    Path(PathId),
    Literal(UiValue),
    Apply(Operator),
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

impl ExprError {
    fn new(offset: usize, message: &'static str) -> Self {
        Self { offset, message }
    }
}

impl CompiledExpr {
    /// Wraps a value as an expression with no dependencies.
    pub fn literal(value: UiValue) -> Self {
        Self::StackOps {
            ops: smallvec![ExprOp::Literal(value)],
            deps: Dependencies::new(),
        }
    }

    /// Compiles a bare expression, a wrapped expression, or text with interpolations.
    /// Translation expressions accept `t('message', attr='label', count=items.count)`.
    pub fn compile(
        source: &str,
        mut resolve: impl FnMut(&str) -> PathId,
    ) -> Result<Self, ExprError> {
        let Some(first_brace) = source.find(['{', '}']) else {
            return parse_expression(source, 0, Token::End, &mut resolve).map(|(expr, _)| expr);
        };
        // A complete bare expression takes precedence over braces in its quoted literals.
        if source[..first_brace].contains(['\'', '"'])
            && parse_expression(source, 0, Token::End, &mut |_| PathId::LOCALE_REV).is_ok()
        {
            return parse_expression(source, 0, Token::End, &mut resolve).map(|(expr, _)| expr);
        }

        let mut segments = Vec::new();
        let mut args = Dependencies::new();
        let mut start = 0;
        while let Some(brace) = source[start..].find(['{', '}']) {
            let open = start + brace;
            if source.as_bytes()[open] == b'}' {
                return Err(ExprError::new(open, "unexpected `}`"));
            }
            let (expr, close) = parse_expression(
                &source[open + 1..],
                open + 1,
                Token::Punct(b'}'),
                &mut resolve,
            )?;
            let prefix = &source[start..open];
            let suffix = &source[close + 1..];
            if start == 0 && prefix.trim().is_empty() && suffix.trim().is_empty() {
                return Ok(expr);
            }
            if !prefix.is_empty() {
                segments.push(FormatSegment::Text(SmolStr::new(prefix)));
            }
            for path in expr.dependencies() {
                add_dependency(&mut args, path);
            }
            segments.push(FormatSegment::Expr(Box::new(expr)));
            start = close + 1;
        }
        if start < source.len() {
            segments.push(FormatSegment::Text(SmolStr::new(&source[start..])));
        }
        Ok(Self::Format { segments, args })
    }

    /// Lists each statically read path once, including the locale revision for translations.
    pub fn dependencies(&self) -> impl Iterator<Item = PathId> + '_ {
        let (paths, args): (&[PathId], &[(SmolStr, PathId)]) = match self {
            Self::Direct(path) => (std::slice::from_ref(path), &[]),
            Self::Format { args, .. } | Self::StackOps { deps: args, .. } => (args, &[]),
            Self::Localize { args, .. } => (&[PathId::LOCALE_REV], args),
        };
        paths
            .iter()
            .copied()
            .chain(args.iter().enumerate().filter_map(|(index, (_, path))| {
                (*path != PathId::LOCALE_REV && !args[..index].iter().any(|(_, p)| p == path))
                    .then_some(*path)
            }))
    }

    pub(crate) fn fold_selector_key(&mut self, mut resolve: impl FnMut(PathId) -> Option<UiValue>) {
        if let Self::StackOps { ops, .. } = self
            && is_selector(ops)
        {
            for operand in &mut ops[..2] {
                if let ExprOp::Path(id) = operand
                    && let Some(value) = resolve(*id)
                {
                    *operand = ExprOp::Literal(value);
                }
            }
        }
    }

    pub(crate) fn selector(&self) -> Option<(PathId, ValueKey)> {
        let Self::StackOps { ops, .. } = self else {
            return None;
        };
        if !is_selector(ops) {
            return None;
        }
        let (id, value) = match (&ops[0], &ops[1]) {
            (ExprOp::Path(id), ExprOp::Literal(value))
            | (ExprOp::Literal(value), ExprOp::Path(id)) => (*id, value),
            _ => return None,
        };
        if ops[3..].contains(&ExprOp::Path(id)) {
            return None;
        }
        Some((id, ValueKey::try_from(value).ok()?))
    }

    /// Remaps explicit path operands and refreshes the static dependencies.
    /// The implicit locale dependency of `Localize` always uses [`PathId::LOCALE_REV`].
    pub fn remap_paths(&mut self, mut map: impl FnMut(PathId) -> PathId) {
        self.remap(&mut map);
    }

    fn remap(&mut self, map: &mut dyn FnMut(PathId) -> PathId) {
        match self {
            Self::Direct(path) => *path = map(*path),
            Self::StackOps { ops, deps } => {
                deps.clear();
                for op in ops {
                    if let ExprOp::Path(path) = op {
                        *path = map(*path);
                        add_dependency(deps, *path);
                    }
                }
            }
            Self::Format { segments, args } => {
                args.clear();
                for segment in segments {
                    if let FormatSegment::Expr(expr) = segment {
                        expr.remap(map);
                        for path in expr.dependencies() {
                            add_dependency(args, path);
                        }
                    }
                }
            }
            Self::Localize { args, .. } => {
                for (_, path) in args {
                    *path = map(*path);
                }
            }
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
        match self {
            Self::Direct(path) => return value_at(values, *path).clone(),
            Self::StackOps { ops, .. } => return run(ops, values, &mut scratch.stack),
            _ => {}
        }
        scratch.text.clear();
        self.write_text(
            values,
            localizer,
            &mut scratch.text,
            &mut scratch.stack,
            &mut scratch.localized,
        );
        let text = scratch.text.as_str();
        if let Some(UiValue::Str(previous)) = previous
            && previous.as_ref() == text
        {
            return UiValue::Str(Arc::clone(previous));
        }
        UiValue::Str(Arc::from(text))
    }

    fn write_text(
        &self,
        values: &[UiValue],
        localizer: Option<&dyn Localizer>,
        out: &mut String,
        stack: &mut SmallVec<[UiValue; 8]>,
        localized: &mut String,
    ) {
        match self {
            Self::Direct(path) => write_value(out, value_at(values, *path)),
            Self::StackOps { ops, .. } => write_value(out, &run(ops, values, stack)),
            Self::Format { segments, .. } => {
                for segment in segments {
                    match segment {
                        FormatSegment::Text(text) => out.push_str(text),
                        FormatSegment::Expr(expr) => {
                            expr.write_text(values, localizer, out, stack, localized);
                        }
                    }
                }
            }
            Self::Localize {
                key,
                attr,
                args,
                fallback,
            } => {
                localized.clear();
                let request = L10nRequest {
                    key,
                    attr: attr.as_deref(),
                    args,
                    values,
                };
                if localizer.is_some_and(|host| host.format(&request, localized)) {
                    out.push_str(localized);
                } else {
                    out.push_str(fallback.as_deref().unwrap_or(key));
                }
            }
        }
    }
}

fn is_selector(ops: &[ExprOp]) -> bool {
    use ExprOp::{Apply, Literal, Path};
    use Operator::{Eq, Ne, Select};
    matches!(
        ops,
        [_, _, Apply(Eq | Ne)]
            | [
                _,
                _,
                Apply(Eq | Ne),
                Literal(_) | Path(_),
                Literal(_) | Path(_),
                Apply(Select)
            ]
    )
}

fn add_dependency(deps: &mut Dependencies, path: PathId) {
    if !deps.contains(&path) {
        deps.push(path);
    }
}

fn write_value(out: &mut String, value: &UiValue) {
    let _ = match value {
        UiValue::Str(value) => out.write_str(value),
        UiValue::Bool(value) => write!(out, "{value}"),
        UiValue::I64(value) => write!(out, "{value}"),
        UiValue::F64(value) => write!(out, "{value}"),
        _ => Ok(()),
    };
}

fn run(ops: &[ExprOp], values: &[UiValue], stack: &mut SmallVec<[UiValue; 8]>) -> UiValue {
    for op in ops {
        match op {
            ExprOp::Path(path) => stack.push(value_at(values, *path).clone()),
            ExprOp::Literal(value) => stack.push(value.clone()),
            ExprOp::Apply(op) => {
                let Some(start) = stack.len().checked_sub(op.arity()) else {
                    stack.clear();
                    return UiValue::Null;
                };
                let value = op.evaluate(&stack[start..]);
                stack.truncate(start);
                stack.push(value);
            }
        }
    }
    if stack.len() == 1 {
        return stack.pop().unwrap_or(UiValue::Null);
    }
    stack.clear();
    UiValue::Null
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Operator {
    Add,
    Sub,
    Mul,
    Div,
    Rem,
    Eq,
    Ne,
    Lt,
    Le,
    Gt,
    Ge,
    And,
    Or,
    Neg,
    Not,
    Select,
    Clamp,
    Min,
    Max,
    Round,
}

impl Operator {
    fn arity(self) -> usize {
        match self {
            Self::Neg | Self::Not | Self::Round => 1,
            Self::Select | Self::Clamp => 3,
            _ => 2,
        }
    }

    fn precedence(self) -> u8 {
        match self {
            Self::Or => 1,
            Self::And => 2,
            Self::Eq | Self::Ne => 3,
            Self::Lt | Self::Le | Self::Gt | Self::Ge => 4,
            Self::Add | Self::Sub => 5,
            Self::Mul | Self::Div | Self::Rem => 6,
            _ => 0,
        }
    }

    fn evaluate(self, args: &[UiValue]) -> UiValue {
        use Operator::*;
        use UiValue::{Bool, F64, I64, Null};

        match (self, args) {
            (Not, [Bool(value)]) => Bool(!value),
            (Neg, [I64(value)]) => value.checked_neg().map_or(Null, I64),
            (Neg, [F64(value)]) => finite(-value),
            (Round, [I64(value)]) => I64(*value),
            (Round, [F64(value)]) => finite(value.round()),
            (Select, [Bool(test), yes, no]) => (if *test { yes } else { no }).clone(),
            (And, [Bool(false), _]) => Bool(false),
            (Or, [Bool(true), _]) => Bool(true),
            (And | Or, [Bool(_), Bool(rhs)]) => Bool(*rhs),
            (Eq | Ne, [I64(integer), float @ F64(_)] | [float @ F64(_), I64(integer)]) => {
                Bool((ValueKey::try_from(float) == Ok(ValueKey::I64(*integer))) == (self == Eq))
            }
            (Eq | Ne, [lhs, rhs]) => Bool((lhs == rhs) == (self == Eq)),
            (Clamp, [I64(value), I64(low), I64(high)]) => {
                if low <= high {
                    I64((*value).clamp(*low, *high))
                } else {
                    Null
                }
            }
            (Clamp, [value, low, high]) => {
                let (value, low, high) = (number(value), number(low), number(high));
                if value.is_finite() && low.is_finite() && high.is_finite() && low <= high {
                    F64(value.clamp(low, high))
                } else {
                    Null
                }
            }
            (op, [I64(lhs), I64(rhs)]) if op != Div => match op {
                Add => lhs.checked_add(*rhs).map_or(Null, I64),
                Sub => lhs.checked_sub(*rhs).map_or(Null, I64),
                Mul => lhs.checked_mul(*rhs).map_or(Null, I64),
                Rem => lhs.checked_rem(*rhs).map_or(Null, I64),
                Min => I64(*lhs.min(rhs)),
                Max => I64(*lhs.max(rhs)),
                Lt => Bool(lhs < rhs),
                Le => Bool(lhs <= rhs),
                Gt => Bool(lhs > rhs),
                Ge => Bool(lhs >= rhs),
                _ => Null,
            },
            (op, [lhs, rhs]) => {
                let (lhs, rhs) = (number(lhs), number(rhs));
                if !lhs.is_finite() || !rhs.is_finite() {
                    return Null;
                }
                match op {
                    Add => finite(lhs + rhs),
                    Sub => finite(lhs - rhs),
                    Mul => finite(lhs * rhs),
                    Div => finite(lhs / rhs),
                    Rem => finite(lhs % rhs),
                    Min => F64(lhs.min(rhs)),
                    Max => F64(lhs.max(rhs)),
                    Lt => Bool(lhs < rhs),
                    Le => Bool(lhs <= rhs),
                    Gt => Bool(lhs > rhs),
                    Ge => Bool(lhs >= rhs),
                    _ => Null,
                }
            }
            _ => Null,
        }
    }
}

fn number(value: &UiValue) -> f64 {
    match value {
        UiValue::I64(value) => *value as f64,
        UiValue::F64(value) => *value,
        _ => f64::NAN,
    }
}

fn finite(value: f64) -> UiValue {
    if value.is_finite() {
        UiValue::F64(value)
    } else {
        UiValue::Null
    }
}

#[derive(Debug, PartialEq)]
enum Token<'a> {
    End,
    Name(&'a str),
    Number(&'a str),
    Text(Cow<'a, str>),
    Op(Operator),
    Punct(u8),
}

fn lex(source: &str) -> Result<(Token<'_>, &str), &'static str> {
    use Operator::*;
    use Token::*;

    let Some(&first) = source.as_bytes().first() else {
        return Ok((End, source));
    };
    if matches!(first, b'\'' | b'"') {
        let end = quoted_end(source).ok_or("unterminated string")?;
        return Ok((Text(unescape(&source[1..end])?), &source[end + 1..]));
    }
    if first.is_ascii_digit()
        || first == b'.' && source.as_bytes().get(1).is_some_and(u8::is_ascii_digit)
    {
        let end = number_end(source);
        return Ok((Number(&source[..end]), &source[end..]));
    }
    if first == b'$' || source.starts_with(path_start) {
        let end = path_end(source).ok_or("expected a path name")?;
        return Ok((Name(&source[..end]), &source[end..]));
    }
    let (token, len) = match source.as_bytes() {
        [b'=', b'=', ..] => (Op(Eq), 2),
        [b'!', b'=', ..] => (Op(Ne), 2),
        [b'<', b'=', ..] => (Op(Le), 2),
        [b'>', b'=', ..] => (Op(Ge), 2),
        [b'&', b'&', ..] => (Op(And), 2),
        [b'|', b'|', ..] => (Op(Or), 2),
        _ => (
            match first {
                b'+' => Op(Add),
                b'-' => Op(Sub),
                b'*' => Op(Mul),
                b'/' => Op(Div),
                b'%' => Op(Rem),
                b'<' => Op(Lt),
                b'>' => Op(Gt),
                b'!' => Op(Not),
                b'(' | b')' | b',' | b'=' | b'?' | b':' | b'}' => Punct(first),
                _ => return Err("unexpected character"),
            },
            1,
        ),
    };
    Ok((token, &source[len..]))
}

fn quoted_end(source: &str) -> Option<usize> {
    let quote = source.as_bytes()[0];
    let mut bytes = source.bytes().enumerate().skip(1);
    while let Some((index, byte)) = bytes.next() {
        if byte == quote {
            return Some(index);
        }
        if byte == b'\\' {
            bytes.next();
        }
    }
    None
}

fn unescape(source: &str) -> Result<Cow<'_, str>, &'static str> {
    if !source.contains('\\') {
        return Ok(Cow::Borrowed(source));
    }
    let mut text = String::with_capacity(source.len());
    let mut chars = source.chars();
    while let Some(ch) = chars.next() {
        text.push(if ch == '\\' {
            match chars.next() {
                Some('n') => '\n',
                Some('r') => '\r',
                Some('t') => '\t',
                Some(ch @ ('\\' | '\'' | '"')) => ch,
                _ => return Err("unknown string escape"),
            }
        } else {
            ch
        });
    }
    Ok(Cow::Owned(text))
}

fn path_start(ch: char) -> bool {
    ch == '_' || ch.is_alphabetic()
}

fn path_end(source: &str) -> Option<usize> {
    let token = source.starts_with('$');
    let mut end = usize::from(token);
    loop {
        let part = &source[end..];
        if !part.starts_with(path_start) {
            return None;
        }
        end += part
            .find(|ch: char| ch != '_' && !ch.is_alphanumeric())
            .unwrap_or(part.len());
        let rest = &source[end..];
        let delimiter = if rest.starts_with("::") {
            2
        } else if rest.starts_with('.') || token && rest.starts_with('-') {
            1
        } else {
            break;
        };
        if !rest[delimiter..].starts_with(path_start) {
            break;
        }
        end += delimiter;
    }
    Some(end)
}

fn number_end(source: &str) -> usize {
    let digits = |s: &str| s.bytes().take_while(u8::is_ascii_digit).count();
    let mut end = digits(source);
    if source[end..].starts_with('.') {
        end += 1 + digits(&source[end + 1..]);
    }
    if source[end..].starts_with(['e', 'E']) {
        end += 1;
        end += usize::from(source[end..].starts_with(['+', '-']));
        end += digits(&source[end..]);
    }
    end
}

struct Parser<'a, 'r> {
    rest: &'a str,
    end: usize,
    offset: usize,
    token: Token<'a>,
    resolve: &'r mut dyn FnMut(&str) -> PathId,
    ops: SmallVec<[ExprOp; 8]>,
    deps: Dependencies,
}

fn parse_expression(
    source: &str,
    base: usize,
    end: Token<'_>,
    resolve: &mut dyn FnMut(&str) -> PathId,
) -> Result<(CompiledExpr, usize), ExprError> {
    let mut parser = Parser {
        rest: source,
        end: base + source.len(),
        offset: base,
        token: Token::End,
        resolve,
        ops: SmallVec::new(),
        deps: Dependencies::new(),
    };
    parser.advance()?;
    let localized = if parser.token == Token::Name("t") && parser.rest.trim_start().starts_with('(')
    {
        Some(parser.localize()?)
    } else {
        parser.expression(0, 0)?;
        None
    };
    if parser.token != end {
        let message = if end == Token::Punct(b'}') {
            "expected `}`"
        } else {
            "expected end of expression"
        };
        return Err(parser.error(message));
    }
    let expr = localized.unwrap_or_else(|| match parser.ops.as_slice() {
        [ExprOp::Path(path)] => CompiledExpr::Direct(*path),
        _ => CompiledExpr::StackOps {
            ops: parser.ops,
            deps: parser.deps,
        },
    });
    Ok((expr, parser.offset))
}

impl<'a> Parser<'a, '_> {
    fn error(&self, message: &'static str) -> ExprError {
        ExprError::new(self.offset, message)
    }

    fn advance(&mut self) -> Result<Token<'a>, ExprError> {
        let input = self.rest.trim_start();
        self.offset = self.end - input.len();
        let (token, rest) = lex(input).map_err(|message| self.error(message))?;
        self.rest = rest;
        Ok(std::mem::replace(&mut self.token, token))
    }

    fn expect(&mut self, punct: u8, message: &'static str) -> Result<(), ExprError> {
        if self.token != Token::Punct(punct) {
            return Err(self.error(message));
        }
        self.advance()?;
        Ok(())
    }

    fn localize(&mut self) -> Result<CompiledExpr, ExprError> {
        self.advance()?;
        self.expect(b'(', "expected `(`")?;
        let Token::Text(key) = &self.token else {
            return Err(self.error("expected a quoted localization key"));
        };
        let key = SmolStr::new(key.as_ref());
        self.advance()?;
        let mut attr = None;
        let mut args = SmallVec::<[(SmolStr, PathId); 4]>::new();
        while self.token == Token::Punct(b',') {
            self.advance()?;
            let Token::Name(name) = self.token else {
                return Err(self.error("expected a localization argument name"));
            };
            self.advance()?;
            self.expect(b'=', "expected `=`")?;
            match &self.token {
                Token::Text(value) if name == "attr" && attr.is_none() => {
                    attr = Some(SmolStr::new(value.as_ref()));
                }
                Token::Name(path) if !args.iter().any(|(existing, _)| existing == name) => {
                    args.push((SmolStr::new(name), (self.resolve)(path)));
                }
                _ => return Err(self.error("expected a unique named path or `attr='...'`")),
            }
            self.advance()?;
        }
        self.expect(b')', "expected `)`")?;
        Ok(CompiledExpr::Localize {
            key,
            attr,
            args,
            fallback: None,
        })
    }

    fn expression(&mut self, min: u8, depth: u8) -> Result<(), ExprError> {
        if depth == 64 {
            return Err(self.error("expression nesting is too deep"));
        }
        self.prefix(depth)?;
        loop {
            if self.token == Token::Punct(b'?') && min == 0 {
                self.advance()?;
                self.expression(0, depth + 1)?;
                self.expect(b':', "expected `:`")?;
                self.expression(0, depth + 1)?;
                self.ops.push(ExprOp::Apply(Operator::Select));
                break;
            }
            let Token::Op(op) = self.token else {
                break;
            };
            let precedence = op.precedence();
            if precedence == 0 || precedence < min {
                break;
            }
            self.advance()?;
            self.expression(precedence + 1, depth + 1)?;
            self.ops.push(ExprOp::Apply(op));
        }
        Ok(())
    }

    fn prefix(&mut self, depth: u8) -> Result<(), ExprError> {
        let offset = self.offset;
        let literal = match self.advance()? {
            Token::Punct(b'(') => {
                self.expression(0, depth + 1)?;
                return self.expect(b')', "expected `)`");
            }
            Token::Op(op @ (Operator::Not | Operator::Sub)) => {
                if op == Operator::Sub
                    && let Token::Number(number) = self.token
                {
                    self.advance()?;
                    parse_number(number, true, offset)?
                } else {
                    self.expression(7, depth + 1)?;
                    let op = if op == Operator::Not {
                        op
                    } else {
                        Operator::Neg
                    };
                    self.ops.push(ExprOp::Apply(op));
                    return Ok(());
                }
            }
            Token::Number(number) => parse_number(number, false, offset)?,
            Token::Text(text) => UiValue::Str(Arc::from(text.as_ref())),
            Token::Name(name) if self.token == Token::Punct(b'(') => return self.call(name, depth),
            Token::Name("true") => UiValue::Bool(true),
            Token::Name("false") => UiValue::Bool(false),
            Token::Name("null") => UiValue::Null,
            Token::Name(path) => {
                let path = (self.resolve)(path);
                self.ops.push(ExprOp::Path(path));
                add_dependency(&mut self.deps, path);
                return Ok(());
            }
            _ => return Err(ExprError::new(offset, "expected an expression")),
        };
        self.ops.push(ExprOp::Literal(literal));
        Ok(())
    }

    fn call(&mut self, name: &str, depth: u8) -> Result<(), ExprError> {
        let op = match name {
            "clamp" => Operator::Clamp,
            "min" => Operator::Min,
            "max" => Operator::Max,
            "round" => Operator::Round,
            _ => return Err(self.error("unknown function")),
        };
        self.advance()?;
        for index in 0..op.arity() {
            if index > 0 {
                self.expect(b',', "expected `,`")?;
            }
            self.expression(0, depth + 1)?;
        }
        self.expect(b')', "expected `)`")?;
        self.ops.push(ExprOp::Apply(op));
        Ok(())
    }
}

fn parse_number(source: &str, negative: bool, offset: usize) -> Result<UiValue, ExprError> {
    if !source.contains(['.', 'e', 'E']) {
        if let Ok(value) = source.parse::<i128>()
            && let Ok(value) = i64::try_from(if negative { -value } else { value })
        {
            return Ok(UiValue::I64(value));
        }
    } else if let Ok(value) = source.parse::<f64>()
        && value.is_finite()
    {
        return Ok(UiValue::F64(if negative { -value } else { value }));
    }
    Err(ExprError::new(offset, "invalid or out-of-range number"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use fret_core::layout::Direction;

    fn compile(source: &str) -> CompiledExpr {
        CompiledExpr::compile(source, |path| match path {
            "a" | "player.count" => PathId(1),
            "b" | "$env.safe-top" => PathId(2),
            _ => panic!("unexpected path {path}"),
        })
        .unwrap()
    }

    fn evaluate(expr: &CompiledExpr, values: &[UiValue]) -> UiValue {
        expr.evaluate(values, None, &mut EvalScratch::default(), None)
    }

    #[test]
    fn compiles_direct_paths_and_evaluates_rpn_with_static_dependencies() {
        use UiValue::{F64, I64, Null};

        assert_eq!(compile("$env.safe-top"), CompiledExpr::Direct(PathId(2)));
        let expr =
            compile("{ !(2 * a + a < b) && a != b ? clamp(max(a, 4), 1, 5) : round(b / 2) }");
        assert!(matches!(expr, CompiledExpr::StackOps { .. }));
        assert!(expr.dependencies().eq([PathId(1), PathId(2)]));
        assert_eq!(evaluate(&expr, &[Null, I64(2), I64(6)]), I64(4));
        assert_eq!(evaluate(&expr, &[Null, I64(2), I64(9)]), F64(5.0));
        assert_eq!(evaluate(&compile("1 / 0"), &[]), Null);

        let literal = CompiledExpr::literal(UiValue::Bool(true));
        assert_eq!(literal.dependencies().count(), 0);
        assert_eq!(evaluate(&literal, &[]), UiValue::Bool(true));
    }

    #[test]
    fn remaps_interpolated_operands_and_reuses_unchanged_text() {
        let mut expr = compile("It's {a+b}, {a}, {t('inv.items', count=b)}");
        expr.remap_paths(|path| {
            assert_ne!(path, PathId::LOCALE_REV);
            PathId(3)
        });
        assert!(expr.dependencies().eq([PathId(3), PathId::LOCALE_REV]));
        let values = [UiValue::Null, UiValue::Null, UiValue::Null, UiValue::I64(5)];
        let previous = UiValue::Str(Arc::from("It's 10, 5, inv.items"));
        let next = expr.evaluate(&values, None, &mut EvalScratch::default(), Some(&previous));
        let (UiValue::Str(previous), UiValue::Str(next)) = (previous, next) else {
            panic!("expected interpolated text");
        };
        assert!(Arc::ptr_eq(&previous, &next));
    }

    struct Messages;

    impl Localizer for Messages {
        fn revision(&self) -> u64 {
            1
        }
        fn locale(&self) -> &str {
            "en"
        }
        fn direction(&self) -> Direction {
            Direction::Ltr
        }

        fn format(&self, req: &L10nRequest<'_>, out: &mut String) -> bool {
            assert!(out.is_empty());
            assert_eq!((req.key, req.attr), ("inv.items", Some("short")));
            let Some(("count", UiValue::I64(count))) = req.args().next() else {
                out.push_str("partial format");
                return false;
            };
            write!(out, "{count} items").is_ok()
        }
    }

    #[test]
    fn localizes_borrowed_arguments_and_falls_back_on_missing_translation() {
        let mut expr =
            compile("{t('inv.items', count=player.count, attr='short', alias=player.count)}");
        let CompiledExpr::Localize { fallback, .. } = &mut expr else {
            panic!("expected a localized expression");
        };
        *fallback = Some(SmolStr::new("no items"));
        assert!(expr.dependencies().eq([PathId::LOCALE_REV, PathId(1)]));
        let mut scratch = EvalScratch::default();
        let mut localize =
            |values: &[UiValue]| expr.evaluate(values, Some(&Messages), &mut scratch, None);
        let values = [UiValue::Null, UiValue::I64(2)];
        assert_eq!(localize(&values), UiValue::Str(Arc::from("2 items")));
        assert_eq!(localize(&[]), UiValue::Str(Arc::from("no items")));
    }

    #[test]
    fn reports_source_offsets_and_keeps_quoted_braces_literal() {
        for (source, offset) in [("é {a + }", 8), ("{a", 2), ("a }", 2), ("round(,)", 6)] {
            let error = CompiledExpr::compile(source, |_| PathId(1)).unwrap_err();
            assert_eq!(error.offset, offset, "{source}");
        }
        let expr = compile("'a {literal}'");
        assert_eq!(expr.dependencies().count(), 0);
        assert_eq!(evaluate(&expr, &[]), UiValue::Str(Arc::from("a {literal}")));
    }
}
