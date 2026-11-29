//! Host-provided Fluent catalogs for Fret's declarative localization bindings.

mod pattern;

use std::{collections::HashMap, fmt, iter, slice};

use fluent_bundle::{
    FluentArgs, FluentError, FluentResource, FluentValue, concurrent::FluentBundle,
};
use fluent_langneg::{NegotiationStrategy, negotiate_languages};
use fluent_syntax::{ast, parser::ParserError};
use fret_core::layout::Direction;
use fret_data::i18n::{L10nRequest, Localizer};
use intl_pluralrules::{PluralRuleType, PluralRules};
use thiserror::Error;
use unic_langid::{CharacterDirection, LanguageIdentifier, LanguageIdentifierError};

use pattern::{Argument, Pattern};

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
    bundle: Option<FluentBundle<FluentResource>>,
    rules: PluralRules,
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
    /// Text, literals, variables and variable-based selects are supported.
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
        let rules = cardinal_rules(&language).map_err(|reason| CatalogError::PluralRules {
            locale: locale.clone(),
            reason,
        })?;
        let mut bundle = FluentBundle::new_concurrent(vec![language]);
        bundle.add_builtins()?;

        let mut patterns = HashMap::new();
        for (index, source) in sources.into_iter().enumerate() {
            let resource = FluentResource::try_new(source.into()).map_err(|(_, errors)| {
                CatalogError::Parse {
                    locale: locale.clone(),
                    index,
                    errors,
                }
            })?;
            for message in resource.entries().filter_map(|entry| match entry {
                ast::Entry::Message(message) => Some(message),
                _ => None,
            }) {
                let compiled = CompiledMessage::compile(message);
                if !full_resolver && !compiled.covers(message) {
                    return Err(CatalogError::UnsupportedPattern {
                        key: message.id.name.into(),
                        index,
                    });
                }
                patterns.insert(message.id.name.into(), compiled);
            }
            bundle
                .add_resource(resource)
                .map_err(|errors| CatalogError::Resource {
                    locale: locale.clone(),
                    index,
                    errors,
                })?;
        }

        Ok(Self {
            locale,
            direction,
            bundle: full_resolver.then_some(bundle),
            rules,
            patterns,
        })
    }

    /// Registers a host function for this catalog's Fluent patterns.
    pub fn add_function<F>(&mut self, name: &str, function: F) -> Result<(), CatalogError>
    where
        F: for<'a> Fn(&[FluentValue<'a>], &FluentArgs) -> FluentValue<'a> + Send + Sync + 'static,
    {
        self.bundle
            .as_mut()
            .ok_or(CatalogError::ResolverDisabled)?
            .add_function(name, function)?;
        Ok(())
    }

    fn write<'a>(&'a self, req: &L10nRequest<'_>, out: &mut String) -> Result<(), FormatError<'a>> {
        if let Some(pattern) = self
            .patterns
            .get(req.key)
            .and_then(|msg| msg.pattern(req.attr))
        {
            return pattern.write(req, out, &self.rules);
        }

        let bundle = self.bundle.as_ref().ok_or(FormatError::MissingPattern)?;
        let message = bundle
            .get_message(req.key)
            .ok_or(FormatError::MissingPattern)?;
        let pattern = match req.attr {
            Some(name) => message.get_attribute(name).map(|attr| attr.value()),
            None => message.value(),
        }
        .ok_or(FormatError::MissingPattern)?;
        let args = req
            .args()
            .filter_map(|(name, value)| {
                Argument::from_ui(value).map(|argument| (name, argument.into_fluent()))
            })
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

fn cardinal_rules(locale: &LanguageIdentifier) -> Result<PluralRules, &'static str> {
    // Use the same negotiation and default locale as fluent-bundle.
    let kind = PluralRuleType::CARDINAL;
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

/// A Fret localizer with one active catalog and ordered fallback catalogs.
#[derive(Debug)]
pub struct FluentLocalizer {
    primary: FluentCatalog,
    fallbacks: Vec<FluentCatalog>,
    revision: u64,
}

impl FluentLocalizer {
    /// Starts at revision zero with the given primary catalog.
    pub fn new(primary: FluentCatalog) -> Self {
        Self {
            primary,
            fallbacks: Vec::new(),
            revision: 0,
        }
    }

    /// Publishes a new primary catalog and advances the revision.
    pub fn set_primary(&mut self, primary: FluentCatalog) {
        self.primary = primary;
        self.revision = self.revision.wrapping_add(1);
    }

    /// Publishes fallback catalogs in lookup order and advances the revision.
    pub fn set_fallbacks(&mut self, fallbacks: impl IntoIterator<Item = FluentCatalog>) {
        self.fallbacks = fallbacks.into_iter().collect();
        self.revision = self.revision.wrapping_add(1);
    }

    /// Appends the first successful translation. A failed attempt rolls back its output.
    /// If all catalogs fail, returns the first resolution error or [`FormatError::MissingPattern`].
    pub fn try_format<'a>(
        &'a self,
        req: &L10nRequest<'_>,
        out: &mut String,
    ) -> Result<(), FormatError<'a>> {
        let start = out.len();
        let mut failure = FormatError::MissingPattern;
        for catalog in iter::once(&self.primary).chain(&self.fallbacks) {
            match catalog.write(req, out) {
                Ok(()) => return Ok(()),
                Err(error) => {
                    out.truncate(start);
                    if matches!(failure, FormatError::MissingPattern) {
                        failure = error;
                    }
                }
            }
        }
        Err(failure)
    }
}

impl Localizer for FluentLocalizer {
    fn revision(&self) -> u64 {
        self.revision
    }

    fn locale(&self) -> &str {
        &self.primary.locale
    }

    fn direction(&self) -> Direction {
        self.primary.direction
    }

    fn format(&self, req: &L10nRequest<'_>, out: &mut String) -> bool {
        self.try_format(req, out).is_ok()
    }
}
