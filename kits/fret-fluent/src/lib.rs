//! Host-provided Fluent catalogs for Fret's declarative localization bindings.

#![forbid(unsafe_code)]

pub mod cldr;

mod number;
mod pattern;

use std::{collections::HashMap, fmt, iter, slice};

use fluent_bundle::{
    FluentArgs, FluentError, FluentResource, FluentValue, concurrent::FluentBundle,
};
use fluent_langneg::{NegotiationStrategy, negotiate_languages};
use fluent_syntax::{ast, parser::ParserError};
use fret_core::Direction;
use fret_data::{
    UiValue,
    i18n::{L10nRequest, Localizer},
};
use intl_memoizer::concurrent::IntlLangMemoizer;
use intl_pluralrules::{PluralRuleType, PluralRules};
use thiserror::Error;
use unic_langid::{CharacterDirection, LanguageIdentifier, LanguageIdentifierError};

pub use number::{FluentInteger, FluentUnsignedInteger};

use number::{MAX_FRACTION_DIGITS, NumberRules, number_function};
use pattern::{Argument, Pattern, RenderOptions, invalid_fraction_option};

/// Formats a Fluent placeable, or returns `None` to use the default formatting.
pub type Formatter = fn(&FluentValue<'_>, &IntlLangMemoizer) -> Option<String>;

type MissingKeyHandler = dyn Fn(&str, Option<&str>) + Send + Sync;
type PatternUpdates = Vec<(Box<str>, Option<CompiledMessage>)>;

#[derive(Default)]
struct Message<'a> {
    key: &'a str,
    attr: Option<&'a str>,
    domain: Option<&'a str>,
    context: Option<&'a str>,
    plural: Option<&'a UiValue>,
}

/// A failure while loading a catalog. Resource indices are zero-based.
#[derive(Debug, Error)]
pub enum CatalogError {
    #[error("invalid Fluent locale `{locale}`")]
    Locale {
        locale: String,
        #[source]
        source: LanguageIdentifierError,
    },
    #[error("invalid FTL in resource {index} for `{locale}` ({errors:?})")]
    Parse {
        locale: String,
        index: usize,
        errors: Vec<ParserError>,
    },
    #[error("could not register resource {index} for `{locale}` ({errors:?})")]
    Resource {
        locale: String,
        index: usize,
        errors: Vec<FluentError>,
    },
    #[error("could not load plural rules for `{locale}` ({reason})")]
    PluralRules {
        locale: String,
        reason: &'static str,
    },
    #[error(
        "Fluent message `{key}` in resource {index} uses a pattern that requires the full resolver"
    )]
    UnsupportedPattern { key: String, index: usize },
    #[error(
        "Fluent entry `{key}` in resource {index}: NUMBER option `{option}` must be an integer from 0 to {MAX_FRACTION_DIGITS}"
    )]
    InvalidFractionDigits {
        key: String,
        index: usize,
        option: &'static str,
    },
    #[error("host functions require a catalog constructed with `with_full_resolver`")]
    ResolverDisabled,
    #[error(transparent)]
    Fluent(#[from] FluentError),
}

/// An unsuccessful formatting request after all catalogs have been tried.
#[derive(Debug, Error)]
pub enum FormatError<'a> {
    #[error("Fluent message or attribute not found")]
    MissingPattern,
    #[error("missing Fluent argument `${0}`")]
    MissingArgument(&'a str),
    #[error("Fluent function `NUMBER` is not available")]
    MissingNumberFunction,
    #[error("Fluent resolution failed in `{locale}` ({errors:?})")]
    Resolve {
        locale: &'a str,
        errors: Vec<FluentError>,
    },
    #[error(transparent)]
    Write(#[from] fmt::Error),
}

/// Parsed FTL resources and formatters for one locale.
pub struct FluentCatalog {
    locale: String,
    direction: Direction,
    bundle: FluentBundle<FluentResource>,
    full_resolver: bool,
    use_isolating: bool,
    number_enabled: bool,
    formatter_enabled: bool,
    rules: NumberRules,
    resource_count: usize,
    patterns: HashMap<Box<str>, CompiledMessage>,
}

impl fmt::Debug for FluentCatalog {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("FluentCatalog")
            .field("locale", &self.locale)
            .field("direction", &self.direction)
            .finish_non_exhaustive()
    }
}

impl FluentCatalog {
    /// Compiles FTL messages for allocation-free formatting into caller-reserved output.
    /// Text, literals, variables, `NUMBER` and simple selects are supported.
    pub fn new(
        locale: &str,
        sources: impl IntoIterator<Item = impl Into<String>>,
    ) -> Result<Self, CatalogError> {
        Self::load(locale, sources, false)
    }

    /// Enables Fluent's upstream resolver, which can allocate for references and functions.
    pub fn with_full_resolver(
        locale: &str,
        sources: impl IntoIterator<Item = impl Into<String>>,
    ) -> Result<Self, CatalogError> {
        Self::load(locale, sources, true)
    }

    fn load(
        locale: &str,
        sources: impl IntoIterator<Item = impl Into<String>>,
        full_resolver: bool,
    ) -> Result<Self, CatalogError> {
        let language: LanguageIdentifier =
            locale.parse().map_err(|source| CatalogError::Locale {
                locale: locale.into(),
                source,
            })?;
        let locale = language.to_string();
        let direction = match language.character_direction() {
            CharacterDirection::RTL => Direction::Rtl,
            _ => Direction::Ltr,
        };
        let rules_for = |kind| {
            plural_rules(&language, kind).map_err(|reason| CatalogError::PluralRules {
                locale: locale.clone(),
                reason,
            })
        };
        let rules = NumberRules {
            cardinal: rules_for(PluralRuleType::CARDINAL)?,
            ordinal: rules_for(PluralRuleType::ORDINAL)?,
        };
        let mut bundle = FluentBundle::new_concurrent(vec![language]);
        bundle.add_function("NUMBER", number_function)?;
        let mut catalog = Self {
            locale,
            direction,
            bundle,
            full_resolver,
            use_isolating: true,
            number_enabled: true,
            formatter_enabled: false,
            rules,
            resource_count: 0,
            patterns: HashMap::new(),
        };
        for source in sources {
            let (resource, updates) = catalog.prepare_resource(source.into())?;
            catalog
                .bundle
                .add_resource(resource)
                .map_err(|errors| CatalogError::Resource {
                    locale: catalog.locale.clone(),
                    index: catalog.resource_count,
                    errors,
                })?;
            catalog.update_patterns(updates);
        }
        Ok(catalog)
    }

    /// Adds FTL, replacing the full value and attribute set of each matching entry.
    /// The catalog is unchanged if parsing or pattern compilation fails.
    pub fn add_resource_overriding(
        &mut self,
        source: impl Into<String>,
    ) -> Result<(), CatalogError> {
        let (resource, updates) = self.prepare_resource(source.into())?;
        self.bundle.add_resource_overriding(resource);
        self.update_patterns(updates);
        Ok(())
    }

    fn prepare_resource(
        &self,
        source: String,
    ) -> Result<(FluentResource, PatternUpdates), CatalogError> {
        let index = self.resource_count;
        let resource =
            FluentResource::try_new(source).map_err(|(_, errors)| CatalogError::Parse {
                locale: self.locale.clone(),
                index,
                errors,
            })?;
        let mut updates = Vec::new();
        for entry in resource.entries() {
            let (key, value, attrs) = match entry {
                ast::Entry::Message(message) => {
                    (message.id.name, message.value.as_ref(), &message.attributes)
                }
                ast::Entry::Term(term) => (term.id.name, Some(&term.value), &term.attributes),
                _ => continue,
            };
            if let Some(option) = value
                .into_iter()
                .chain(attrs.iter().map(|attr| &attr.value))
                .find_map(invalid_fraction_option)
            {
                return Err(CatalogError::InvalidFractionDigits {
                    key: key.into(),
                    index,
                    option,
                });
            }
            let compiled = if let ast::Entry::Message(message) = entry {
                let compiled = CompiledMessage::compile(message);
                if !self.full_resolver && !compiled.covers(message) {
                    return Err(CatalogError::UnsupportedPattern {
                        key: key.into(),
                        index,
                    });
                }
                Some(compiled)
            } else {
                None
            };
            updates.push((key.into(), compiled));
        }
        Ok((resource, updates))
    }

    fn update_patterns(&mut self, updates: PatternUpdates) {
        for (key, message) in updates {
            self.number_enabled &= key.as_ref() != "NUMBER";
            if let Some(message) = message {
                self.patterns.insert(key, message);
            } else {
                self.patterns.remove(key.as_ref());
            }
        }
        self.resource_count += 1;
    }

    /// Controls Unicode bidi isolation for both compiled and resolved patterns (on by default).
    pub fn set_use_isolating(&mut self, value: bool) {
        self.use_isolating = value;
        self.bundle.set_use_isolating(value);
    }

    /// Sets a Fluent placeable formatter. A custom formatter may allocate.
    pub fn set_formatter(&mut self, formatter: Option<Formatter>) {
        self.formatter_enabled = formatter.is_some();
        self.bundle.set_formatter(formatter);
    }

    /// Registers a host function for this catalog's Fluent patterns.
    pub fn add_function<F>(&mut self, name: &str, function: F) -> Result<(), CatalogError>
    where
        F: for<'a> Fn(&[FluentValue<'a>], &FluentArgs) -> FluentValue<'a> + Send + Sync + 'static,
    {
        if !self.full_resolver {
            return Err(CatalogError::ResolverDisabled);
        }
        self.bundle.add_function(name, function)?;
        Ok(())
    }

    fn write<'catalog, 'value, Args>(
        &'catalog self,
        key: &str,
        attr: Option<&str>,
        args: &impl Fn() -> Args,
        out: &mut String,
    ) -> Result<(), FormatError<'catalog>>
    where
        Args: Iterator<Item = (&'value str, Argument<'value>)>,
    {
        if let Some(pattern) = self.patterns.get(key).and_then(|msg| msg.pattern(attr)) {
            return pattern.write(
                &|name: &str| args().find_map(|(key, argument)| (key == name).then_some(argument)),
                out,
                &RenderOptions {
                    rules: &self.rules,
                    use_isolating: self.use_isolating,
                    number_enabled: self.number_enabled,
                    formatter_bundle: self.formatter_enabled.then_some(&self.bundle),
                },
            );
        }

        if !self.full_resolver {
            return Err(FormatError::MissingPattern);
        }
        let bundle = &self.bundle;
        let message = bundle.get_message(key).ok_or(FormatError::MissingPattern)?;
        let pattern = match attr {
            Some(name) => message.get_attribute(name).map(|attr| attr.value()),
            None => message.value(),
        }
        .ok_or(FormatError::MissingPattern)?;
        let args = args()
            .map(|(name, argument)| (name, argument.into_fluent()))
            .collect::<FluentArgs<'_>>();
        let mut errors = Vec::new();
        bundle.write_pattern(out, pattern, Some(&args), &mut errors)?;
        if errors.is_empty() {
            Ok(())
        } else {
            Err(FormatError::Resolve {
                locale: &self.locale,
                errors,
            })
        }
    }
}

struct CompiledMessage {
    value: Option<Pattern>,
    attributes: Vec<(Box<str>, Option<Pattern>)>,
}

impl CompiledMessage {
    fn compile(message: &ast::Message<&str>) -> Self {
        Self {
            value: message.value.as_ref().and_then(Pattern::compile),
            attributes: message
                .attributes
                .iter()
                .map(|attr| (attr.id.name.into(), Pattern::compile(&attr.value)))
                .collect(),
        }
    }

    fn covers(&self, message: &ast::Message<&str>) -> bool {
        (message.value.is_none() || self.value.is_some())
            && self.attributes.iter().all(|(_, pattern)| pattern.is_some())
    }

    fn pattern(&self, attr: Option<&str>) -> Option<&Pattern> {
        match attr {
            Some(attr) => self
                .attributes
                .iter()
                .find(|(name, _)| name.as_ref() == attr)?
                .1
                .as_ref(),
            None => self.value.as_ref(),
        }
    }
}

fn plural_rules(
    locale: &LanguageIdentifier,
    kind: PluralRuleType,
) -> Result<PluralRules, &'static str> {
    let default = "en".parse().map_err(|_| "invalid default locale")?;
    let available = PluralRules::get_locales(kind);
    let matched = negotiate_languages(
        slice::from_ref(locale),
        &available,
        Some(&default),
        NegotiationStrategy::Lookup,
    );
    PluralRules::create(matched.first().copied().unwrap_or(&default).clone(), kind)
}

#[derive(Debug)]
struct CatalogChain {
    primary: FluentCatalog,
    fallbacks: Vec<FluentCatalog>,
}

impl CatalogChain {
    fn iter(&self) -> impl Iterator<Item = &FluentCatalog> {
        iter::once(&self.primary).chain(&self.fallbacks)
    }
}

/// A Fret localizer with a default catalog chain and optional named domains.
pub struct FluentLocalizer {
    default: CatalogChain,
    domains: HashMap<Box<str>, CatalogChain>,
    revision: u64,
    missing_key: Option<Box<MissingKeyHandler>>,
}

impl fmt::Debug for FluentLocalizer {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("FluentLocalizer")
            .field("default", &self.default)
            .field("domains", &self.domains)
            .field("revision", &self.revision)
            .finish_non_exhaustive()
    }
}

impl FluentLocalizer {
    /// Starts at revision zero with the given primary catalog.
    pub fn new(primary: FluentCatalog) -> Self {
        Self {
            default: CatalogChain {
                primary,
                fallbacks: Vec::new(),
            },
            domains: HashMap::new(),
            revision: 0,
            missing_key: None,
        }
    }

    /// Publishes a new primary catalog and advances the revision.
    pub fn set_primary(&mut self, primary: FluentCatalog) {
        self.default.primary = primary;
        self.revision = self.revision.wrapping_add(1);
    }

    /// Publishes fallback catalogs in lookup order and advances the revision.
    pub fn set_fallbacks(&mut self, fallbacks: impl IntoIterator<Item = FluentCatalog>) {
        self.default.fallbacks = fallbacks.into_iter().collect();
        self.revision = self.revision.wrapping_add(1);
    }

    /// Replaces a domain's primary and fallback catalogs and advances the revision.
    pub fn set_domain(
        &mut self,
        domain: impl Into<Box<str>>,
        primary: FluentCatalog,
        fallbacks: impl IntoIterator<Item = FluentCatalog>,
    ) {
        self.domains.insert(
            domain.into(),
            CatalogChain {
                primary,
                fallbacks: fallbacks.into_iter().collect(),
            },
        );
        self.revision = self.revision.wrapping_add(1);
    }

    /// Overrides FTL in the active catalog and advances the revision on success.
    pub fn add_resource_overriding(
        &mut self,
        source: impl Into<String>,
    ) -> Result<(), CatalogError> {
        self.default.primary.add_resource_overriding(source)?;
        self.revision = self.revision.wrapping_add(1);
        Ok(())
    }

    /// Calls `handler(key, attr)` once per request if no catalog has the requested pattern.
    /// Successful fallback lookups and resolution errors do not call the handler.
    pub fn on_missing_key(&mut self, handler: impl Fn(&str, Option<&str>) + Send + Sync + 'static) {
        self.missing_key = Some(Box::new(handler));
    }

    /// Appends the first successful translation. A failed attempt rolls back its output.
    /// If all catalogs fail, returns the first resolution error or [`FormatError::MissingPattern`].
    pub fn try_format<'a>(
        &'a self,
        req: &L10nRequest<'_>,
        out: &mut String,
    ) -> Result<(), FormatError<'a>> {
        self.try_format_message(
            Message {
                key: req.key,
                attr: req.attr,
                domain: req.domain,
                context: req.context,
                plural: req.plural,
            },
            || req.args(),
            out,
        )
    }

    fn try_format_message<'catalog, 'value, Args>(
        &'catalog self,
        message: Message<'value>,
        named: impl Fn() -> Args,
        out: &mut String,
    ) -> Result<(), FormatError<'catalog>>
    where
        Args: Iterator<Item = (&'value str, &'value UiValue)>,
    {
        let start = out.len();
        let mut failure = FormatError::MissingPattern;
        let args = || Argument::request_args(message.context, message.plural, named());
        let chain = match message.domain {
            Some(domain) => self.domains.get(domain),
            None => Some(&self.default),
        };
        for catalog in chain.into_iter().flat_map(CatalogChain::iter) {
            match catalog.write(message.key, message.attr, &args, out) {
                Ok(()) => return Ok(()),
                Err(error) => {
                    out.truncate(start);
                    if matches!(failure, FormatError::MissingPattern) {
                        failure = error;
                    }
                }
            }
        }
        if matches!(failure, FormatError::MissingPattern)
            && let Some(handler) = &self.missing_key
        {
            handler(message.key, message.attr);
        }
        Err(failure)
    }
}

impl Localizer for FluentLocalizer {
    fn revision(&self) -> u64 {
        self.revision
    }

    fn locale(&self) -> &str {
        &self.default.primary.locale
    }

    fn direction(&self) -> Direction {
        self.default.primary.direction
    }

    fn format(&self, req: &L10nRequest<'_>, out: &mut String) -> bool {
        self.try_format(req, out).is_ok()
    }
}

#[cfg(test)]
mod tests;
