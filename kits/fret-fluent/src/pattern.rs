use std::{fmt::Write as _, io::Write as _};

use fluent_bundle::{FluentValue, types::FluentNumber};
use fluent_syntax::{ast, unicode::unescape_unicode_to_string};
use fret_data::{UiValue, i18n::L10nRequest};
use intl_pluralrules::{PluralCategory, PluralRules, operands::PluralOperands};

use crate::FormatError;

#[derive(Clone, Copy)]
pub(crate) enum Argument<'a> {
    Text(&'a str),
    Number(f64),
}

impl<'a> Argument<'a> {
    pub(crate) fn from_ui(value: &'a UiValue) -> Option<Self> {
        match value {
            UiValue::Str(text) => Some(Self::Text(text)),
            UiValue::Bool(true) => Some(Self::Text("true")),
            UiValue::Bool(false) => Some(Self::Text("false")),
            UiValue::I64(number) => Some(Self::Number(*number as f64)),
            UiValue::F64(number) if number.is_finite() => Some(Self::Number(*number)),
            _ => None,
        }
    }

    pub(crate) fn into_fluent(self) -> FluentValue<'a> {
        match self {
            Self::Text(text) => text.into(),
            Self::Number(number) => number.into(),
        }
    }

    fn get<'name>(req: &L10nRequest<'a>, name: &'name str) -> Result<Self, FormatError<'name>> {
        req.args()
            .find(|(key, _)| *key == name)
            .and_then(|(_, value)| Self::from_ui(value))
            .ok_or(FormatError::MissingArgument(name))
    }
}

pub(crate) struct Pattern(Box<[Element]>);

enum Element {
    Text(Box<str>),
    Placeable {
        expression: Expression,
        isolate: bool,
    },
}

enum Expression {
    Literal(Box<str>),
    Variable(Box<str>),
    Select {
        name: Box<str>,
        variants: Box<[Variant]>,
        default: usize,
    },
}

struct Variant {
    key: VariantKey,
    value: Pattern,
}

enum VariantKey {
    Number(FluentNumber),
    Identifier(Box<str>, Option<PluralCategory>),
}

impl Pattern {
    pub(crate) fn compile(pattern: &ast::Pattern<&str>) -> Option<Self> {
        // Keep the resolver's 100-placeable limit across any selected branch.
        let mut budget = 100;
        Self::compile_with_budget(pattern, &mut budget)
    }

    fn compile_with_budget(pattern: &ast::Pattern<&str>, budget: &mut usize) -> Option<Self> {
        let isolate = pattern.elements.len() > 1;
        let elements = pattern
            .elements
            .iter()
            .map(|element| match element {
                ast::PatternElement::TextElement { value } => Some(Element::Text((*value).into())),
                ast::PatternElement::Placeable { expression } => {
                    *budget = budget.checked_sub(1)?;
                    let isolate = isolate
                        && !matches!(
                            expression,
                            ast::Expression::Inline(ast::InlineExpression::StringLiteral { .. })
                        );
                    Some(Element::Placeable {
                        expression: Expression::compile(expression, budget)?,
                        isolate,
                    })
                }
            })
            .collect::<Option<Box<[_]>>>()?;
        Some(Self(elements))
    }

    pub(crate) fn write<'a>(
        &'a self,
        req: &L10nRequest<'_>,
        out: &mut String,
        rules: &PluralRules,
    ) -> Result<(), FormatError<'a>> {
        for element in self.0.iter() {
            match element {
                Element::Text(text) => out.push_str(text),
                Element::Placeable {
                    expression,
                    isolate,
                } => {
                    if *isolate {
                        out.push('\u{2068}');
                    }
                    expression.write(req, out, rules)?;
                    if *isolate {
                        out.push('\u{2069}');
                    }
                }
            }
        }
        Ok(())
    }
}

impl Expression {
    fn compile(mut expression: &ast::Expression<&str>, budget: &mut usize) -> Option<Self> {
        use ast::{Expression, InlineExpression};

        while let Expression::Inline(InlineExpression::Placeable { expression: inner }) = expression
        {
            expression = inner;
        }
        match expression {
            Expression::Inline(InlineExpression::StringLiteral { value }) => Some(Self::Literal(
                unescape_unicode_to_string(value)
                    .into_owned()
                    .into_boxed_str(),
            )),
            Expression::Inline(InlineExpression::NumberLiteral { value }) => Some(Self::Literal(
                value
                    .parse::<FluentNumber>()
                    .ok()?
                    .as_string()
                    .into_owned()
                    .into_boxed_str(),
            )),
            Expression::Inline(InlineExpression::VariableReference { id }) => {
                Some(Self::Variable(id.name.into()))
            }
            Expression::Select {
                selector: InlineExpression::VariableReference { id },
                variants,
            } => {
                let default = variants.iter().position(|variant| variant.default)?;
                let variants = variants
                    .iter()
                    .map(|variant| {
                        let key = match variant.key {
                            ast::VariantKey::Identifier { name } => {
                                VariantKey::Identifier(name.into(), plural_keyword(name))
                            }
                            ast::VariantKey::NumberLiteral { value } => {
                                VariantKey::Number(value.parse().ok()?)
                            }
                        };
                        Some(Variant {
                            key,
                            value: Pattern::compile_with_budget(&variant.value, budget)?,
                        })
                    })
                    .collect::<Option<Box<[_]>>>()?;
                Some(Self::Select {
                    name: id.name.into(),
                    variants,
                    default,
                })
            }
            _ => None,
        }
    }

    fn write<'a>(
        &'a self,
        req: &L10nRequest<'_>,
        out: &mut String,
        rules: &PluralRules,
    ) -> Result<(), FormatError<'a>> {
        match self {
            Self::Literal(text) => out.push_str(text),
            Self::Variable(name) => match Argument::get(req, name)? {
                Argument::Text(text) => out.push_str(text),
                Argument::Number(number) => write!(out, "{number}")?,
            },
            Self::Select {
                name,
                variants,
                default,
            } => {
                let matched = match Argument::get(req, name)? {
                    Argument::Text(text) => variants.iter().find(|variant| {
                        matches!(&variant.key, VariantKey::Identifier(name, _) if name.as_ref() == text)
                    }),
                    Argument::Number(number) => {
                        let number = FluentNumber::from(number);
                        let mut category = None;
                        variants.iter().find(|variant| match &variant.key {
                            VariantKey::Number(key) => key == &number,
                            VariantKey::Identifier(_, Some(key)) => category
                                .get_or_insert_with(|| select_cardinal(rules, number.value))
                                .as_ref() == Some(key),
                            VariantKey::Identifier(_, None) => false,
                        })
                    }
                };
                matched
                    .unwrap_or(&variants[*default])
                    .value
                    .write(req, out, rules)?;
            }
        }
        Ok(())
    }
}

fn plural_keyword(name: &str) -> Option<PluralCategory> {
    use PluralCategory::*;
    match name {
        "zero" => Some(ZERO),
        "one" => Some(ONE),
        "two" => Some(TWO),
        "few" => Some(FEW),
        "many" => Some(MANY),
        "other" => Some(OTHER),
        _ => None,
    }
}

fn select_cardinal(rules: &PluralRules, number: f64) -> Option<PluralCategory> {
    let absolute = number.abs();
    if absolute.fract() == 0.0 {
        return rules
            .select(PluralOperands {
                n: absolute,
                i: absolute as u64,
                v: 0,
                w: 0,
                f: 0,
                t: 0,
            })
            .ok();
    }

    // Rust's decimal f64 Display fits in this buffer, including leading zeros for subnormals.
    // intl_pluralrules uses the same representation via to_string() for its f64 conversion.
    const DISPLAY_CAPACITY: usize = 384;
    let mut bytes = [0; DISPLAY_CAPACITY];
    let mut remaining = bytes.as_mut_slice();
    write!(&mut remaining, "{number}").ok()?;
    let len = DISPLAY_CAPACITY - remaining.len();
    rules.select(str::from_utf8(&bytes[..len]).ok()?).ok()
}
