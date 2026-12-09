use std::{borrow::Cow, fmt, io::Write as _};

use fluent_bundle::{
    FluentArgs, FluentValue,
    builtins::NUMBER,
    types::{FluentNumber, FluentNumberOptions, FluentNumberType, FluentType},
};
use intl_memoizer::{IntlLangMemoizer, concurrent};
use intl_pluralrules::{PluralCategory, PluralRules, operands::PluralOperands};

pub(crate) const MAX_FRACTION_DIGITS: usize = 20;

fn bounded_fraction_digits(digits: Option<usize>) -> Option<usize> {
    digits.map(|digits| digits.min(MAX_FRACTION_DIGITS))
}

pub(crate) fn bound_fraction_options(options: &mut FluentNumberOptions) {
    options.minimum_fraction_digits = bounded_fraction_digits(options.minimum_fraction_digits);
    options.maximum_fraction_digits = bounded_fraction_digits(options.maximum_fraction_digits);
}

/// An integer argument too wide for Fluent's `f64` number representation.
///
/// Custom formatters and host functions can downcast the payload of
/// [`FluentValue::Custom`] to this type using `as_any().downcast_ref()`.
#[derive(Clone, Debug, PartialEq)]
pub struct FluentInteger {
    pub value: i64,
    pub options: FluentNumberOptions,
}

impl FluentType for FluentInteger {
    fn duplicate(&self) -> Box<dyn FluentType + Send> {
        Box::new(self.clone())
    }

    fn as_string(&self, _: &IntlLangMemoizer) -> Cow<'static, str> {
        self.format().into()
    }

    fn as_string_threadsafe(&self, _: &concurrent::IntlLangMemoizer) -> Cow<'static, str> {
        self.format().into()
    }
}

impl FluentInteger {
    fn format(&self) -> String {
        let mut out = self.value.to_string();
        if let Some(digits) = bounded_fraction_digits(self.options.minimum_fraction_digits) {
            out.push('.');
            out.extend(std::iter::repeat_n('0', digits));
        }
        out
    }
}

/// An unsigned integer argument too wide for Fluent's `f64` number representation.
///
/// Custom formatters and host functions can downcast the payload of
/// [`FluentValue::Custom`] to this type using `as_any().downcast_ref()`.
#[derive(Clone, Debug, PartialEq)]
pub struct FluentUnsignedInteger {
    pub value: u64,
    pub options: FluentNumberOptions,
}

impl FluentType for FluentUnsignedInteger {
    fn duplicate(&self) -> Box<dyn FluentType + Send> {
        Box::new(self.clone())
    }

    fn as_string(&self, _: &IntlLangMemoizer) -> Cow<'static, str> {
        self.format().into()
    }

    fn as_string_threadsafe(&self, _: &concurrent::IntlLangMemoizer) -> Cow<'static, str> {
        self.format().into()
    }
}

impl FluentUnsignedInteger {
    fn format(&self) -> String {
        let mut out = self.value.to_string();
        if let Some(digits) = bounded_fraction_digits(self.options.minimum_fraction_digits) {
            out.push('.');
            out.extend(std::iter::repeat_n('0', digits));
        }
        out
    }
}

pub(crate) fn number_function<'a>(
    positional: &[FluentValue<'a>],
    named: &FluentArgs,
) -> FluentValue<'a> {
    if let Some(FluentValue::Custom(value)) = positional.first() {
        if let Some(integer) = value.as_ref().as_any().downcast_ref::<FluentInteger>() {
            let mut integer = integer.clone();
            integer.options.merge(named);
            bound_fraction_options(&mut integer.options);
            return FluentValue::Custom(Box::new(integer));
        }
        if let Some(integer) = value
            .as_ref()
            .as_any()
            .downcast_ref::<FluentUnsignedInteger>()
        {
            let mut integer = integer.clone();
            integer.options.merge(named);
            bound_fraction_options(&mut integer.options);
            return FluentValue::Custom(Box::new(integer));
        }
    }
    let mut number = NUMBER(positional, named);
    if let FluentValue::Number(number) = &mut number {
        bound_fraction_options(&mut number.options);
    }
    number
}

#[derive(Clone, Copy)]
pub(crate) enum Number {
    Integer(i64),
    Unsigned(u64),
    Float(f64),
}

impl Number {
    pub(crate) fn into_fluent(self, mut options: FluentNumberOptions) -> FluentValue<'static> {
        bound_fraction_options(&mut options);
        match self {
            Self::Integer(value) if value.unsigned_abs() > 1_u64 << f64::MANTISSA_DIGITS => {
                FluentValue::Custom(Box::new(FluentInteger { value, options }))
            }
            Self::Integer(value) => FluentNumber::new(value as f64, options).into(),
            Self::Unsigned(value) if value > 1_u64 << f64::MANTISSA_DIGITS => {
                FluentValue::Custom(Box::new(FluentUnsignedInteger { value, options }))
            }
            Self::Unsigned(value) => FluentNumber::new(value as f64, options).into(),
            Self::Float(value) => FluentNumber::new(value, options).into(),
        }
    }

    pub(crate) fn write(
        self,
        out: &mut impl fmt::Write,
        options: &FluentNumberOptions,
    ) -> fmt::Result {
        match self {
            Self::Integer(number) => write!(out, "{number}")?,
            Self::Unsigned(number) => write!(out, "{number}")?,
            Self::Float(number) => write!(out, "{number}")?,
        }
        if let Some(digits) = bounded_fraction_digits(options.minimum_fraction_digits) {
            let padding = match self {
                Self::Float(number) => {
                    let mut buffer = DecimalBuffer::default();
                    visible_fraction(buffer.format(number)?).map_or_else(
                        || out.write_char('.').map(|()| digits),
                        |fraction| Ok(digits.saturating_sub(fraction.len())),
                    )?
                }
                Self::Integer(_) | Self::Unsigned(_) => {
                    out.write_char('.')?;
                    digits
                }
            };
            for _ in 0..padding {
                out.write_char('0')?;
            }
        }
        Ok(())
    }

    pub(crate) fn matches(self, key: Self) -> bool {
        match (self, key) {
            (Self::Integer(left), Self::Integer(right)) => left == right,
            (Self::Unsigned(left), Self::Unsigned(right)) => left == right,
            (Self::Integer(left), Self::Unsigned(right))
            | (Self::Unsigned(right), Self::Integer(left)) => {
                u64::try_from(left).is_ok_and(|left| left == right)
            }
            (Self::Float(left), Self::Float(right)) => left == right,
            (Self::Integer(integer), Self::Float(float))
            | (Self::Float(float), Self::Integer(integer)) => {
                (i64::MIN as f64..-(i64::MIN as f64)).contains(&float)
                    && float.fract() == 0.0
                    && float as i64 == integer
            }
            (Self::Unsigned(integer), Self::Float(float))
            | (Self::Float(float), Self::Unsigned(integer)) => {
                (0.0..U64_LIMIT).contains(&float) && float.fract() == 0.0 && float as u64 == integer
            }
        }
    }

    pub(crate) fn select(
        self,
        rules: &PluralRules,
        options: &FluentNumberOptions,
    ) -> Option<PluralCategory> {
        let mut operands = match self {
            Self::Integer(number) => PluralOperands::from(number.unsigned_abs()),
            Self::Unsigned(number) => PluralOperands::from(number),
            Self::Float(number) if number.fract() == 0.0 => {
                let absolute = number.abs();
                let integer = if absolute < U64_LIMIT {
                    absolute as u64
                } else {
                    CLDR_PERIOD + (absolute % CLDR_PERIOD as f64) as u64
                };
                PluralOperands {
                    n: absolute,
                    ..PluralOperands::from(integer)
                }
            }
            Self::Float(number) => {
                let mut buffer = DecimalBuffer::default();
                PluralOperands::try_from(buffer.format(number).ok()?).ok()?
            }
        };
        if let Some(digits) = bounded_fraction_digits(options.minimum_fraction_digits)
            && digits > operands.v
        {
            if operands.f != 0 {
                operands.f = operands
                    .f
                    .checked_mul(10_u64.checked_pow((digits - operands.v).try_into().ok()?)?)?;
            }
            operands.v = digits;
        }
        rules.select(operands).ok()
    }
}

pub(crate) struct NumericLiteral {
    pub(crate) number: Number,
    pub(crate) options: FluentNumberOptions,
}

impl NumericLiteral {
    pub(crate) fn parse(value: &str) -> Option<Self> {
        if let Ok(integer) = value.parse::<i64>()
            && (integer != 0 || !value.starts_with('-'))
        {
            return Some(Self {
                number: Number::Integer(integer),
                options: FluentNumberOptions::default(),
            });
        }
        if !value.starts_with('-')
            && let Ok(unsigned) = value.parse::<u64>()
        {
            return Some(Self {
                number: Number::Unsigned(unsigned),
                options: FluentNumberOptions::default(),
            });
        }
        let float: FluentNumber = value.parse().ok()?;
        Some(Self {
            number: Number::Float(float.value),
            options: float.options,
        })
    }
}

const U64_LIMIT: f64 = u64::MAX as f64;

/// CLDR 37's generated rules compare `i` with small constants or take its
/// residue modulo a divisor of one million. For larger integers, keep `i`
/// beyond every literal range and preserve all of those residues.
const CLDR_PERIOD: u64 = 1_000_000;

const DISPLAY_CAPACITY: usize = 384;

struct DecimalBuffer([u8; DISPLAY_CAPACITY]);

impl Default for DecimalBuffer {
    fn default() -> Self {
        Self([0; DISPLAY_CAPACITY])
    }
}

impl DecimalBuffer {
    fn format(&mut self, number: f64) -> Result<&str, fmt::Error> {
        let mut remaining = self.0.as_mut_slice();
        write!(&mut remaining, "{number}").map_err(|_| fmt::Error)?;
        let len = DISPLAY_CAPACITY - remaining.len();
        str::from_utf8(&self.0[..len]).map_err(|_| fmt::Error)
    }
}

fn visible_fraction(decimal: &str) -> Option<&str> {
    decimal.split_once('.').map(|(_, fraction)| fraction)
}

pub(crate) struct NumberRules {
    pub(crate) cardinal: PluralRules,
    pub(crate) ordinal: PluralRules,
}

impl NumberRules {
    pub(crate) fn for_type(&self, kind: FluentNumberType) -> &PluralRules {
        match kind {
            FluentNumberType::Cardinal => &self.cardinal,
            FluentNumberType::Ordinal => &self.ordinal,
        }
    }
}
