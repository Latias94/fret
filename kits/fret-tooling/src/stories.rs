//! Discovery and source excerpts for standalone `.fret` stories.

use std::{collections::BTreeMap, fmt, ops::Range};

use fret_data::{
    BlueprintError, SourceSpan,
    asset::{AssetBytes, AssetProvider, AssetStatus, AssetUri, Visibility},
    blueprint::{StoryIdError, parse_story_id},
};
use fret_syntax::{
    SyntaxNode,
    ast::{self, AstNode},
};
use serde_json::Value;

use crate::project_docs::{name, visibility};

#[path = "stories/fixtures.rs"]
mod fixtures;
#[path = "stories/snippets.rs"]
mod snippets;

pub use fixtures::{StoryFixture, StoryMotion};

pub const STORY_ENTRY: &str = "Story";
pub const STORY_PACKAGE: &str = "@fret_ui/stories";
const HEADER: &str = "// fret-story ";

/// Resolves embedded stories from the package's source paths in the asset manifest.
pub fn embedded_story_sources<'a>(
    provider: &mut dyn AssetProvider,
    paths: impl IntoIterator<Item = &'a str>,
) -> Vec<(AssetUri, &'static str)> {
    paths
        .into_iter()
        .filter_map(|path| {
            let uri = provider.package_roots().resolve(path).ok()?;
            let relative = uri.rel_path().strip_prefix("src/")?;
            let name = relative.rsplit('/').next()?;
            if uri.package_id() != Some(STORY_PACKAGE)
                || !name.ends_with(".fret")
                || name.starts_with('_')
                || name == "index.fret"
            {
                return None;
            }
            let AssetStatus::Ready {
                bytes: AssetBytes::Static(bytes),
                ..
            } = provider.fetch(path)
            else {
                return None;
            };
            Some((uri, std::str::from_utf8(bytes).ok()?))
        })
        .collect()
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoryHeader {
    pub id: String,
    pub title: String,
    pub symbols: Vec<String>,
    pub viewport: [u32; 2],
    pub fixture: Option<StoryFixture>,
}

#[derive(Debug)]
#[non_exhaustive]
pub enum StoryError {
    MissingHeader,
    InvalidHeader(serde_json::Error),
    InvalidField(&'static str),
    UnsupportedSchema(u64),
    UnknownFixture(String),
    MissingDirective,
    DuplicateDirective,
    ConflictingId {
        directive: String,
        legacy: String,
        span: SourceSpan,
    },
    Source(BlueprintError),
    MissingEntry,
    DuplicateEntry,
    DuplicateId {
        id: String,
        first: AssetUri,
    },
}

impl fmt::Display for StoryError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::MissingHeader => write!(formatter, "expected a leading `// fret-story` header"),
            Self::InvalidHeader(error) => write!(formatter, "invalid story header JSON: {error}"),
            Self::InvalidField(field) => {
                write!(formatter, "missing or invalid story field `{field}`")
            }
            Self::UnsupportedSchema(schema) => {
                write!(formatter, "unsupported story schema {schema}; expected 1")
            }
            Self::UnknownFixture(name) => write!(formatter, "unknown story fixture `{name}`"),
            Self::MissingDirective => {
                write!(formatter, "expected a module `@story(\"id\")` directive")
            }
            Self::DuplicateDirective => write!(formatter, "multiple module `@story` directives"),
            Self::ConflictingId {
                directive, legacy, ..
            } => write!(
                formatter,
                "`@story` id `{directive}` conflicts with legacy story header id `{legacy}`"
            ),
            Self::Source(error) => error.fmt(formatter),
            Self::MissingEntry => write!(formatter, "missing `export component {STORY_ENTRY}()`"),
            Self::DuplicateEntry => write!(formatter, "multiple components named `{STORY_ENTRY}`"),
            Self::DuplicateId { id, first } => write!(
                formatter,
                "duplicate story id `{id}` (first defined in {first})"
            ),
        }
    }
}

impl std::error::Error for StoryError {}

#[derive(Debug)]
pub struct StoryCatalogError {
    pub uri: AssetUri,
    pub kind: StoryError,
}

impl fmt::Display for StoryCatalogError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "{}: {}", self.uri, self.kind)
    }
}

impl std::error::Error for StoryCatalogError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        Some(&self.kind)
    }
}

/// Reads catalog metadata and requires a module `@story` directive to supply the ID.
pub fn parse_story_header(source: &str) -> Result<StoryHeader, StoryError> {
    StoryMetadata::parse(source)?.with_identity(source)
}

struct StoryMetadata {
    legacy_id: Option<String>,
    title: String,
    symbols: Vec<String>,
    viewport: [u32; 2],
    fixture: Option<StoryFixture>,
}

impl StoryMetadata {
    fn parse(source: &str) -> Result<Self, StoryError> {
        let json = source
            .trim_start_matches('\u{feff}')
            .trim_start()
            .split([
                '\r', '\n', '\u{b}', '\u{c}', '\u{85}', '\u{2028}', '\u{2029}',
            ])
            .next()
            .and_then(|line| line.strip_prefix(HEADER))
            .ok_or(StoryError::MissingHeader)?;
        let header: Value = serde_json::from_str(json).map_err(StoryError::InvalidHeader)?;
        let schema = header["schema"]
            .as_u64()
            .ok_or(StoryError::InvalidField("schema"))?;
        if schema != 1 {
            return Err(StoryError::UnsupportedSchema(schema));
        }
        let string = |field| {
            header[field]
                .as_str()
                .filter(|value| !value.trim().is_empty())
                .map(str::to_owned)
                .ok_or(StoryError::InvalidField(field))
        };
        let symbols: Vec<String> = serde_json::from_value(header["symbols"].clone())
            .map_err(|_| StoryError::InvalidField("symbols"))?;
        if symbols.is_empty() || symbols.iter().any(|symbol| symbol.trim().is_empty()) {
            return Err(StoryError::InvalidField("symbols"));
        }
        let viewport: [u32; 2] = serde_json::from_value(header["viewport"].clone())
            .map_err(|_| StoryError::InvalidField("viewport"))?;
        if viewport.contains(&0) {
            return Err(StoryError::InvalidField("viewport"));
        }
        let fixture = header
            .get("fixture")
            .map(|_| {
                let name = string("fixture")?;
                StoryFixture::named(&name).ok_or(StoryError::UnknownFixture(name))
            })
            .transpose()?;
        Ok(Self {
            legacy_id: header.get("id").map(|_| string("id")).transpose()?,
            title: string("title")?,
            symbols,
            viewport,
            fixture,
        })
    }

    fn with_identity(self, source: &str) -> Result<StoryHeader, StoryError> {
        let (id, span) = parse_story_id(source)
            .map_err(|error| match error {
                StoryIdError::Duplicate => StoryError::DuplicateDirective,
                _ => StoryError::InvalidField("@story"),
            })?
            .ok_or(StoryError::MissingDirective)?;
        if let Some(legacy) = self.legacy_id
            && id != legacy
        {
            return Err(StoryError::ConflictingId {
                directive: id,
                legacy,
                span,
            });
        }
        Ok(StoryHeader {
            id,
            title: self.title,
            symbols: self.symbols,
            viewport: self.viewport,
            fixture: self.fixture,
        })
    }
}

#[derive(Debug)]
pub struct Story<'source> {
    pub uri: AssetUri,
    pub header: StoryHeader,
    pub source: &'source str,
    entry: Range<usize>,
    usages: BTreeMap<String, Range<usize>>,
}

/// The exact component text and its byte range in the original source asset.
#[derive(Debug, PartialEq, Eq)]
pub struct StorySnippet<'source> {
    pub uri: AssetUri,
    pub span: Range<usize>,
    pub text: &'source str,
}

impl Story<'_> {
    pub fn snippet(&self) -> &str {
        &self.source[self.entry.clone()]
    }

    /// Finds a symbol use reachable within the standalone story source.
    pub fn snippet_for_symbol(&self, symbol: &str) -> Option<&str> {
        let candidate = self.catalog_symbol(symbol)?;
        let (namespace, local) = symbol_parts(candidate);
        let range = self.usages.iter().find_map(|(usage, range)| {
            let (qualifier, name) = symbol_parts(usage);
            (namespace.is_none_or(|namespace| qualifier == Some(namespace))
                && normalized_symbol(name).eq(normalized_symbol(local)))
            .then_some(range)
        })?;
        Some(&self.source[range.clone()])
    }

    fn catalog_symbol(&self, symbol: &str) -> Option<&str> {
        catalog_symbol(&self.uri, &self.header.symbols, symbol)
    }
}

#[derive(Debug, Default)]
pub struct StoryCatalog<'source> {
    stories: BTreeMap<String, Story<'source>>,
}

impl<'source> StoryCatalog<'source> {
    /// Load only the stories whose catalog headers advertise the requested symbol.
    pub fn discover_symbol(
        sources: impl IntoIterator<Item = (AssetUri, &'source str)>,
        symbol: &str,
    ) -> Result<Self, StoryCatalogError> {
        Self::discover_matching(sources, Some(symbol))
    }

    pub fn discover(
        sources: impl IntoIterator<Item = (AssetUri, &'source str)>,
    ) -> Result<Self, StoryCatalogError> {
        Self::discover_matching(sources, None)
    }

    fn discover_matching(
        sources: impl IntoIterator<Item = (AssetUri, &'source str)>,
        symbol: Option<&str>,
    ) -> Result<Self, StoryCatalogError> {
        let mut sources: Vec<_> = sources.into_iter().collect();
        sources.sort_unstable_by(|(left, _), (right, _)| left.cmp(right));
        let mut catalog = Self::default();
        for (uri, source) in sources {
            let metadata = StoryMetadata::parse(source);
            if let Some(symbol) = symbol
                && !metadata
                    .as_ref()
                    .is_ok_and(|metadata| catalog_symbol(&uri, &metadata.symbols, symbol).is_some())
            {
                continue;
            }
            let story = metadata
                .and_then(|metadata| metadata.with_identity(source))
                .and_then(|header| parse_story(&uri, source, header))
                .map_err(|kind| StoryCatalogError {
                    uri: uri.clone(),
                    kind,
                })?;
            match catalog.stories.entry(story.header.id.clone()) {
                std::collections::btree_map::Entry::Vacant(slot) => {
                    slot.insert(story);
                }
                std::collections::btree_map::Entry::Occupied(slot) => {
                    return Err(StoryCatalogError {
                        uri,
                        kind: StoryError::DuplicateId {
                            id: story.header.id,
                            first: slot.get().uri.clone(),
                        },
                    });
                }
            }
        }
        Ok(catalog)
    }

    pub fn get(&self, id: &str) -> Option<&Story<'source>> {
        self.stories.get(id)
    }

    pub fn iter(&self) -> impl Iterator<Item = &Story<'source>> {
        self.stories.values()
    }

    pub fn for_symbol<'catalog>(
        &'catalog self,
        symbol: &'catalog str,
    ) -> impl Iterator<Item = &'catalog Story<'source>> {
        self.iter()
            .filter(move |story| story.catalog_symbol(symbol).is_some())
    }
}

fn catalog_symbol<'a>(uri: &AssetUri, symbols: &'a [String], symbol: &str) -> Option<&'a str> {
    let (namespace, local) = symbol_parts(symbol);
    let story_namespace = story_namespace(uri);
    symbols.iter().find_map(|candidate| {
        let (declared, name) = symbol_parts(candidate);
        (namespace.is_none_or(|namespace| Some(namespace) == declared.or(story_namespace))
            && normalized_symbol(name).eq(normalized_symbol(local)))
        .then_some(candidate.as_str())
    })
}

fn story_namespace(uri: &AssetUri) -> Option<&str> {
    uri.rel_path()
        .strip_prefix("src/")?
        .split_once('/')
        .map(|(prefix, _)| prefix)
}

fn symbol_parts(symbol: &str) -> (Option<&str>, &str) {
    symbol
        .rsplit_once("::")
        .map_or((None, symbol), |(namespace, name)| (Some(namespace), name))
}

fn normalized_symbol(symbol: &str) -> impl Iterator<Item = u8> + '_ {
    symbol
        .bytes()
        .filter(|byte| !matches!(*byte, b'_' | b'-'))
        .map(|byte| byte.to_ascii_lowercase())
}

fn parse_story<'source>(
    uri: &AssetUri,
    source: &'source str,
    header: StoryHeader,
) -> Result<Story<'source>, StoryError> {
    let parsed = fret_syntax::parse(source);
    if let Some(diagnostic) = parsed.diagnostics().first() {
        let start = diagnostic.range.start as usize;
        let len = diagnostic.range.end as usize - start;
        return Err(StoryError::Source(BlueprintError::new(
            SourceSpan {
                file_id: 0,
                start,
                len,
            },
            diagnostic.message.clone(),
        )));
    }
    let module = ast::Module::cast(parsed.root()).ok_or(StoryError::MissingEntry)?;
    let mut entries = module
        .components()
        .filter(|component| component.name().map(name).as_deref() == Some(STORY_ENTRY));
    let entry = entries.next().ok_or(StoryError::MissingEntry)?;
    if entries.next().is_some() {
        return Err(StoryError::DuplicateEntry);
    }
    if visibility(entry.syntax()) != Visibility::Public {
        return Err(StoryError::MissingEntry);
    }
    Ok(Story {
        uri: uri.clone(),
        header,
        source,
        entry: node_range(entry.syntax()),
        usages: snippets::local_usages(&module, entry),
    })
}

fn node_range(node: &SyntaxNode) -> Range<usize> {
    let range = node.range();
    range.start as usize..range.end as usize
}
