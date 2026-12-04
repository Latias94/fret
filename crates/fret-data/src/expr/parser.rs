use super::{
    ArgNames, CompiledExpr, ExprCode, ExprError, LocalizeArgs, Ops, Parsed, Program, SelfMetric,
    Syntax,
    ops::{BINARY, ExprOp, PREFIX},
    path::{PathAccess, PathAccessError, literal_index, name_part, path_tail},
};
use crate::value::{PathId, UiValue};
use ExprOp::*;
use UiValue::{Bool, F64, I64, Null, Str};
use smallvec::smallvec;
use smol_str::format_smolstr;
use std::mem;

#[derive(Clone, Copy)]
enum Control {
    Select,
    Coalesce,
    Or,
    And,
}

const CONTROL: &[(&str, Control, usize)] = &[
    ("??", Control::Coalesce, 1),
    ("?", Control::Select, 0),
    ("||", Control::Or, 2),
    ("&&", Control::And, 3),
];

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Mode {
    Expression,
    Template,
}

pub(super) struct Parser<'a, R> {
    rest: &'a str,
    resolve: R,
}

impl<'a, R: FnMut(&str) -> Result<PathAccess<PathId>, PathAccessError>> Parser<'a, R> {
    pub(super) fn compile(rest: &'a str, resolve: R, mode: Mode) -> Parsed<CompiledExpr> {
        let mut parser = Self { rest, resolve };
        let result = if mode == Mode::Template {
            parser.template()
        } else {
            parser.source()
        };
        result.map_err(|message| ExprError {
            offset: rest.len() - parser.rest.len(),
            message,
        })
    }

    fn source(&mut self) -> Syntax<CompiledExpr> {
        self.rest = self.rest.trim_start();
        let expr = if self.eat("{") {
            let (expr, precision) = self.segment()?;
            match precision {
                Some(precision) => format(smallvec![Precision(precision), expr.into_operand()]),
                None => expr,
            }
        } else {
            self.compiled(0)?
        };
        if !self.rest.trim_start().is_empty() {
            self.rest = self.rest.trim_start();
            return Err("trailing expression input");
        }
        Ok(expr)
    }

    fn template(&mut self) -> Syntax<CompiledExpr> {
        if !self.rest.contains(['{', '}']) {
            return Ok(CompiledExpr::literal(Str(self.rest.into())));
        }
        let mut segments = Ops::new();
        let mut escaped = String::new();
        let mut text_start = self.rest;
        while let Some(at) = self.rest.find(['{', '}']) {
            let tail = &self.rest[at..];
            self.rest = tail;
            let prefix = &text_start[..text_start.len() - tail.len()];
            if tail.starts_with("{{") || tail.starts_with("}}") {
                escaped.push_str(prefix);
                escaped.push_str(&tail[..1]);
                self.rest = &tail[2..];
            } else if self.eat("{") {
                let (expr, precision) = self.segment()?;
                segments.extend(template_text(&mut escaped, prefix));
                if precision.is_none() && segments.is_empty() && self.rest.is_empty() {
                    return Ok(expr);
                }
                segments.extend(precision.map(Precision));
                segments.push(expr.into_operand());
            } else {
                return Err("unexpected `}`");
            }
            text_start = self.rest;
        }
        let trailing = template_text(&mut escaped, self.rest);
        if segments.is_empty() {
            Ok(CompiledExpr::stack(smallvec![
                trailing.unwrap_or_else(|| Literal(Str("".into())))
            ]))
        } else {
            segments.extend(trailing);
            Ok(format(segments))
        }
    }

    fn segment(&mut self) -> Syntax<(CompiledExpr, Option<u8>)> {
        let expr = self.compiled(0)?;
        let precision = if self.eat(":") {
            let spec = self.rest.strip_prefix('.').ok_or("expected `.precision`")?;
            let tail = spec.trim_start_matches(|ch: char| ch.is_ascii_digit());
            let precision: u8 = spec[..spec.len() - tail.len()]
                .parse()
                .ok()
                .filter(|precision| *precision <= 64)
                .ok_or("expected decimal precision between 0 and 64")?;
            self.advance(tail);
            Some(precision)
        } else {
            None
        };
        self.rest = self.rest.strip_prefix('}').ok_or("expected `}`")?;
        Ok((expr, precision))
    }

    fn advance(&mut self, rest: &'a str) -> &'a str {
        let source = mem::replace(&mut self.rest, rest.trim_start());
        &source[..source.len() - rest.len()]
    }

    fn eat(&mut self, text: &str) -> bool {
        let Some(rest) = self.rest.strip_prefix(text) else {
            return false;
        };
        self.advance(rest);
        true
    }

    fn expect(&mut self, text: &str, error: &'static str) -> Syntax<()> {
        self.eat(text).then_some(()).ok_or(error)
    }

    fn compiled(&mut self, depth: u8) -> Syntax<CompiledExpr> {
        let mut ops = Ops::new();
        self.expression(&mut ops, 0, depth)?;
        Ok(CompiledExpr::stack(ops))
    }

    fn expression(&mut self, ops: &mut Ops, min: usize, depth: u8) -> Syntax<()> {
        if depth == 64 {
            return Err("expression nesting is too deep");
        }
        let depth = depth + 1;
        let placement = SelfMetric::PLACEMENT_NAMES.into_iter().find_map(|name| {
            let tail = self.rest.strip_prefix(name)?;
            (!tail.starts_with(|ch: char| ch.is_alphanumeric() || ch == '_'))
                .then_some((name, tail))
        });
        let prefix = if let Some((name, tail)) = placement {
            self.advance(tail);
            SelfMetric::parse(name).map(Metric)
        } else if let Some(value) = self.number()? {
            Some(Literal(value))
        } else if let Some((_, op)) = PREFIX.iter().find(|(text, _)| self.eat(text)) {
            self.expression(ops, usize::MAX, depth)?;
            Some(op.clone())
        } else if self.rest.starts_with(['\'', '"']) {
            Some(Literal(Str(self.quoted()?.into())))
        } else {
            self.group_or_path(ops, depth)?
        };
        ops.extend(prefix);
        loop {
            if self.eat("[") {
                self.expression(ops, 0, depth)?;
                self.expect("]", "expected `]`")?;
                ops.push(Index);
            } else if self.eat(".") {
                let field = self.identifier().ok_or("expected a field name")?;
                ops.push(Field(field.into()));
            } else {
                break;
            }
        }
        loop {
            if let Some((_, op, precedence)) = CONTROL
                .iter()
                .find(|(text, _, precedence)| *precedence >= min && self.eat(text))
            {
                self.control(ops, *op, *precedence, depth)?;
            } else if let Some((_, op, precedence)) = BINARY
                .iter()
                .find(|(text, _, precedence)| *precedence >= min && self.eat(text))
            {
                self.expression(ops, precedence + 1, depth)?;
                ops.push(op.clone());
            } else {
                break;
            }
        }
        Ok(())
    }

    fn control(&mut self, ops: &mut Ops, op: Control, precedence: usize, depth: u8) -> Syntax<()> {
        let before_first = ops.len();
        if matches!(op, Control::Coalesce) {
            ops.push(JumpIfNotNull(0));
            self.expression(ops, precedence, depth)?;
            ops[before_first] = JumpIfNotNull(ops.len());
            return Ok(());
        }
        ops.push(JumpIfFalse(0));
        match op {
            Control::Select => {
                self.expression(ops, 0, depth)?;
                self.expect(":", "expected `:`")?;
            }
            Control::And => {
                self.expression(ops, precedence + 1, depth)?;
                ops.push(Truthy);
            }
            Control::Or => ops.push(Literal(Bool(true))),
            Control::Coalesce => unreachable!(),
        }
        let before_second = ops.len();
        ops.push(Jump(0));
        ops[before_first] = JumpIfFalse(ops.len());
        match op {
            Control::Select => self.expression(ops, precedence, depth)?,
            Control::And => ops.push(Literal(Bool(false))),
            Control::Or => {
                self.expression(ops, precedence + 1, depth)?;
                ops.push(Truthy);
            }
            Control::Coalesce => unreachable!(),
        }
        ops[before_second] = Jump(ops.len());
        Ok(())
    }

    fn group_or_path(&mut self, ops: &mut Ops, depth: u8) -> Syntax<Option<ExprOp>> {
        let start = self.rest;
        let name = self.name();
        if !self.eat("(") {
            return Ok(Some(match name.ok_or("expected an expression")? {
                "true" => Literal(Bool(true)),
                "false" => Literal(Bool(false)),
                "null" => Literal(Null),
                path if let Some(metric) = SelfMetric::parse(path) => Metric(metric),
                path => path_operand(ops, self.access(start, path)?),
            }));
        }
        if name == Some("t") {
            return Ok(Some(self.localize(depth)?.into_operand()));
        }
        if name == Some("has_slot") {
            let slot = self.quoted()?;
            if slot.trim().is_empty() {
                return Err("expected a nonempty slot name");
            }
            self.expect(")", "expected `)`")?;
            let access = (self.resolve)(&format_smolstr!("@slot:{slot}"))
                .map_err(PathAccessError::message)?;
            return Ok(Some(path_operand(ops, access)));
        }
        let op = name.map(ExprOp::named).transpose()?;
        self.expression(ops, 0, depth)?;
        for _ in 1..op.map_or(1, ExprOp::arity) {
            self.expect(",", "expected `,`")?;
            self.expression(ops, 0, depth)?;
        }
        self.expect(")", "expected `)`")?;
        Ok(op.cloned())
    }

    fn access(&mut self, start: &'a str, name: &str) -> Syntax<PathAccess<PathId>> {
        if let Some((_, rest)) = literal_index(self.rest) {
            let source = &start[..start.len() - rest.len()];
            match (self.resolve)(source) {
                Ok(access) => {
                    self.advance(rest);
                    return Ok(access);
                }
                Err(PathAccessError::NotVector) => {}
                Err(error) => return Err(error.message()),
            }
        }
        (self.resolve)(name).map_err(PathAccessError::message)
    }

    fn localize(&mut self, depth: u8) -> Syntax<CompiledExpr> {
        let key = self.nonempty_quoted("expected a nonempty localization key")?;
        let mut attr = None;
        let mut domain = None;
        let mut context = None;
        let mut plural = None;
        let mut fallback = None;
        let mut names = ArgNames::new();
        let mut ops = Ops::new();
        while self.eat(",") {
            let name = self
                .identifier()
                .ok_or("expected a localization argument name")?;
            self.expect("=", "expected `=`")?;
            match name {
                "attr" if attr.is_none() => attr = Some(self.quoted()?.into()),
                "domain" if domain.is_none() => {
                    domain = Some(
                        self.nonempty_quoted("expected a nonempty localization domain")?
                            .into(),
                    );
                }
                "context" if context.is_none() => {
                    context = Some(
                        self.nonempty_quoted("expected a nonempty localization context")?
                            .into(),
                    );
                }
                "plural" if plural.is_none() => plural = Some(self.compiled(depth)?.into_operand()),
                "fallback" if fallback.is_none() => {
                    fallback = Some(self.compiled(depth)?.into_operand())
                }
                "attr" | "domain" | "context" | "plural" | "fallback" => {
                    return Err("duplicate localization argument");
                }
                _ if names.iter().any(|existing| existing == name) => {
                    return Err("duplicate localization argument");
                }
                _ => {
                    names.push(name.into());
                    ops.push(self.compiled(depth)?.into_operand());
                }
            }
        }
        self.expect(")", "expected `)`")?;
        let has_plural = plural.is_some();
        ops.extend(plural);
        ops.extend(fallback);
        Ok(CompiledExpr::Localize {
            key: key.into(),
            attr,
            args: Box::new(LocalizeArgs {
                program: Program::pack(ops, names, true),
                domain,
                context,
                has_plural,
                inline_count: 0,
                native_range: None,
            }),
            fallback: None,
        })
    }

    fn nonempty_quoted(&mut self, error: &'static str) -> Syntax<String> {
        let start = self.rest;
        let text = self.quoted()?;
        if text.trim().is_empty() {
            self.rest = start;
            return Err(error);
        }
        Ok(text)
    }

    fn quoted(&mut self) -> Syntax<String> {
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
        self.advance(chars.as_str());
        Ok(text)
    }

    fn identifier(&mut self) -> Option<&'a str> {
        let rest = name_part(self.rest, false)?;
        Some(self.advance(rest))
    }

    fn name(&mut self) -> Option<&'a str> {
        let tail = path_tail(self.rest)?;
        Some(self.advance(tail))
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
            i64::try_from(value)
                .ok()
                .map(I64)
                .or_else(|| u64::try_from(value).ok().map(UiValue::U64))
        }
        .ok_or(invalid)?;
        self.advance(tail);
        Ok(Some(value))
    }
}

fn path_operand(ops: &mut Ops, access: PathAccess<PathId>) -> ExprOp {
    let base = Path(access.base);
    match access.channel {
        Some(channel) => {
            ops.push(base);
            Channel(channel)
        }
        None => base,
    }
}

fn format(ops: Ops) -> CompiledExpr {
    CompiledExpr::Format(ExprCode(Program::pack(ops, (), false)))
}

fn template_text(escaped: &mut String, text: &str) -> Option<ExprOp> {
    let value = if escaped.is_empty() {
        (!text.is_empty()).then(|| Str(text.into()))?
    } else {
        escaped.push_str(text);
        let value = Str(escaped.as_str().into());
        escaped.clear();
        value
    };
    Some(Literal(value))
}
