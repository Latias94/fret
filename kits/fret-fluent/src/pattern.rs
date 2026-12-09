use fluent_bundle::{
    FluentArgs, FluentResource, FluentValue, concurrent::FluentBundle, resolver::Scope,
    types::FluentNumberOptions,
};
use fluent_syntax::{ast, unicode::unescape_unicode_to_string};
use fret_data::{UiValue, i18n::L10nRequest};
use intl_pluralrules::PluralCategory;

use crate::{
    FormatError,
    number::{MAX_FRACTION_DIGITS, Number, NumberRules, NumericLiteral, bound_fraction_options},
};

pub(crate) fn invalid_fraction_option(pattern: &ast::Pattern<&str>) -> Option<&'static str> {
    pattern.elements.iter().find_map(|element| match element {
        ast::PatternElement::Placeable { expression } => invalid_expression_option(expression),
        ast::PatternElement::TextElement { .. } => None,
    })
}

fn invalid_expression_option(expression: &ast::Expression<&str>) -> Option<&'static str> {
    match expression {
        ast::Expression::Inline(inline) => invalid_inline_option(inline),
        ast::Expression::Select { selector, variants } => {
            invalid_inline_option(selector).or_else(|| {
                variants
                    .iter()
                    .find_map(|variant| invalid_fraction_option(&variant.value))
            })
        }
    }
}

fn invalid_inline_option(inline: &ast::InlineExpression<&str>) -> Option<&'static str> {
    use ast::InlineExpression;

    let arguments = match inline {
        InlineExpression::FunctionReference { id, arguments } => {
            if id.name == "NUMBER" {
                for arg in &arguments.named {
                    let option = match arg.name.name {
                        "minimumFractionDigits" => "minimumFractionDigits",
                        "maximumFractionDigits" => "maximumFractionDigits",
                        _ => continue,
                    };
                    if !matches!(&arg.value, InlineExpression::NumberLiteral { value }
                        if value.parse::<f64>().is_ok_and(|n| (0.0..=MAX_FRACTION_DIGITS as f64).contains(&n) && n.fract() == 0.0))
                    {
                        return Some(option);
                    }
                }
            }
            arguments
        }
        InlineExpression::TermReference {
            arguments: Some(arguments),
            ..
        } => arguments,
        InlineExpression::Placeable { expression } => return invalid_expression_option(expression),
        _ => return None,
    };
    arguments.positional.iter().find_map(invalid_inline_option)
}

pub(crate) struct RenderOptions<'a> {
    pub(crate) rules: &'a NumberRules,
    pub(crate) formatter_bundle: Option<&'a FluentBundle<FluentResource>>,
    pub(crate) use_isolating: bool,
    pub(crate) number_enabled: bool,
}

#[derive(Clone, Copy)]
pub(crate) enum Argument<'a> {
    Text(&'a str),
    Number(Number),
}

impl<'a> Argument<'a> {
    pub(crate) fn from_ui(value: &'a UiValue) -> Option<Self> {
        match value {
            UiValue::Str(text) => Some(Self::Text(text)),
            UiValue::Bool(true) => Some(Self::Text("true")),
            UiValue::Bool(false) => Some(Self::Text("false")),
            UiValue::I64(number) => Some(Self::Number(Number::Integer(*number))),
            UiValue::U64(number) => Some(Self::Number(Number::Unsigned(*number))),
            UiValue::F64(number) if number.is_finite() => {
                Some(Self::Number(Number::Float(*number)))
            }
            _ => None,
        }
    }

    pub(crate) fn into_fluent(self) -> FluentValue<'a> {
        match self {
            Self::Text(text) => text.into(),
            Self::Number(number) => number.into_fluent(FluentNumberOptions::default()),
        }
    }

    pub(crate) fn request_args(req: &L10nRequest<'a>) -> impl Iterator<Item = (&'a str, Self)> {
        let context = req.context.map(|text| ("context", Self::Text(text)));
        let count = req
            .plural
            .and_then(Self::from_ui)
            .map(|value| ("count", value));
        let named = req.args().filter_map(move |(name, value)| {
            if name == "count" && count.is_some() {
                return None;
            }
            Self::from_ui(value).map(|value| (name, value))
        });
        context.into_iter().chain(count).chain(named)
    }

    fn get<'name>(req: &L10nRequest<'a>, name: &'name str) -> Result<Self, FormatError<'name>> {
        Self::request_args(req)
            .find(|(key, _)| *key == name)
            .map(|(_, value)| value)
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
    Inline(Inline),
    Select {
        selector: Inline,
        variants: Box<[Variant]>,
        default: usize,
    },
}

enum Inline {
    Text(Box<str>),
    Number(Box<NumericLiteral>),
    Variable(Box<str>),
    NumberCall(Box<NumberCall>),
}

struct NumberCall {
    input: Inline,
    options: FluentNumberOptions,
}

enum Resolved<'a> {
    Text(&'a str),
    Number(Number, &'a FluentNumberOptions),
    InvalidNumber,
}

static DEFAULT_NUMBER_OPTIONS: std::sync::LazyLock<FluentNumberOptions> =
    std::sync::LazyLock::new(FluentNumberOptions::default);

struct Variant {
    key: VariantKey,
    value: Pattern,
}

enum VariantKey {
    Number(NumericLiteral),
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
        options: &RenderOptions<'_>,
    ) -> Result<(), FormatError<'a>> {
        for element in self.0.iter() {
            match element {
                Element::Text(text) => out.push_str(text),
                Element::Placeable {
                    expression,
                    isolate,
                } => {
                    let isolate = *isolate && options.use_isolating;
                    if isolate {
                        out.push('\u{2068}');
                    }
                    expression.write(req, out, options)?;
                    if isolate {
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
            Expression::Inline(inline) => Some(Self::Inline(Inline::compile(inline)?)),
            Expression::Select { selector, variants } => {
                let selector = Inline::compile(selector)?;
                let default = variants.iter().position(|variant| variant.default)?;
                let variants = variants
                    .iter()
                    .map(|variant| {
                        let key = match variant.key {
                            ast::VariantKey::Identifier { name } => {
                                VariantKey::Identifier(name.into(), plural_keyword(name))
                            }
                            ast::VariantKey::NumberLiteral { value } => {
                                VariantKey::Number(NumericLiteral::parse(value)?)
                            }
                        };
                        Some(Variant {
                            key,
                            value: Pattern::compile_with_budget(&variant.value, budget)?,
                        })
                    })
                    .collect::<Option<Box<[_]>>>()?;
                Some(Self::Select {
                    selector,
                    variants,
                    default,
                })
            }
        }
    }

    fn write<'a>(
        &'a self,
        req: &L10nRequest<'_>,
        out: &mut String,
        options: &RenderOptions<'_>,
    ) -> Result<(), FormatError<'a>> {
        match self {
            Self::Inline(inline) => {
                if let Inline::Text(text) = inline {
                    out.push_str(text);
                } else {
                    inline
                        .resolve(req, options.number_enabled)?
                        .write(out, options.formatter_bundle)?;
                }
            }
            Self::Select {
                selector,
                variants,
                default,
            } => {
                let matched = match selector.resolve(req, options.number_enabled)? {
                    Resolved::Text(text) => variants.iter().find(|variant| {
                        matches!(&variant.key, VariantKey::Identifier(name, _) if name.as_ref() == text)
                    }),
                    Resolved::Number(number, number_options) => {
                        let mut category = None;
                        variants.iter().find(|variant| match &variant.key {
                            VariantKey::Number(key) => {
                                &key.options == number_options && number.matches(key.number)
                            }
                            VariantKey::Identifier(_, Some(key)) => category
                                .get_or_insert_with(|| number.select(options.rules.for_type(number_options.r#type), number_options))
                                .as_ref() == Some(key),
                            VariantKey::Identifier(_, None) => false,
                        })
                    }
                    Resolved::InvalidNumber => None,
                };
                matched
                    .unwrap_or(&variants[*default])
                    .value
                    .write(req, out, options)?;
            }
        }
        Ok(())
    }
}

impl Inline {
    fn compile(inline: &ast::InlineExpression<&str>) -> Option<Self> {
        use ast::InlineExpression;
        match inline {
            InlineExpression::StringLiteral { value } => Some(Self::Text(
                unescape_unicode_to_string(value)
                    .into_owned()
                    .into_boxed_str(),
            )),
            InlineExpression::NumberLiteral { value } => {
                Some(Self::Number(Box::new(NumericLiteral::parse(value)?)))
            }
            InlineExpression::VariableReference { id } => Some(Self::Variable(id.name.into())),
            InlineExpression::FunctionReference { id, arguments } if id.name == "NUMBER" => {
                let [input] = arguments.positional.as_slice() else {
                    return None;
                };
                let input = match input {
                    InlineExpression::NumberLiteral { .. }
                    | InlineExpression::VariableReference { .. } => Self::compile(input)?,
                    _ => return None,
                };
                let mut options = match &input {
                    Self::Number(literal) => literal.options.clone(),
                    _ => FluentNumberOptions::default(),
                };
                let named = arguments
                    .named
                    .iter()
                    .map(|arg| {
                        let value = match &arg.value {
                            InlineExpression::StringLiteral { value } => {
                                unescape_unicode_to_string(value).into()
                            }
                            InlineExpression::NumberLiteral { value } => {
                                FluentValue::try_number(value)
                            }
                            _ => return None,
                        };
                        Some((arg.name.name, value))
                    })
                    .collect::<Option<FluentArgs<'_>>>()?;
                options.merge(&named);
                bound_fraction_options(&mut options);
                Some(Self::NumberCall(Box::new(NumberCall { input, options })))
            }
            _ => None,
        }
    }

    fn resolve<'value, 'pattern: 'value>(
        &'pattern self,
        req: &L10nRequest<'value>,
        number_enabled: bool,
    ) -> Result<Resolved<'value>, FormatError<'pattern>> {
        match self {
            Self::Text(text) => Ok(Resolved::Text(text)),
            Self::Number(literal) => Ok(Resolved::Number(literal.number, &literal.options)),
            Self::Variable(name) => match Argument::get(req, name)? {
                Argument::Text(text) => Ok(Resolved::Text(text)),
                Argument::Number(number) => Ok(Resolved::Number(number, &DEFAULT_NUMBER_OPTIONS)),
            },
            Self::NumberCall(call) => {
                if !number_enabled {
                    return Err(FormatError::MissingNumberFunction);
                }
                match call.input.resolve(req, number_enabled)? {
                    Resolved::Number(number, _) => Ok(Resolved::Number(number, &call.options)),
                    _ => Ok(Resolved::InvalidNumber),
                }
            }
        }
    }
}

impl Resolved<'_> {
    fn write(
        self,
        out: &mut String,
        formatter_bundle: Option<&FluentBundle<FluentResource>>,
    ) -> std::fmt::Result {
        match (self, formatter_bundle) {
            (Self::InvalidNumber, _) => out.push_str("NUMBER()"),
            (Self::Text(text), None) => out.push_str(text),
            (Self::Number(number, options), None) => number.write(out, options)?,
            (Self::Text(text), Some(bundle)) => {
                FluentValue::from(text).write(out, &Scope::new(bundle, None, None))?;
            }
            (Self::Number(number, options), Some(bundle)) => number
                .into_fluent(options.clone())
                .write(out, &Scope::new(bundle, None, None))?,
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
