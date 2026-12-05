//! Discovery and source excerpts for standalone `.fret` stories.

use std::{collections::BTreeMap, fmt, ops::Range};

use fret_data::{BlueprintError, BlueprintNode, asset::AssetUri, parse_blueprint};
use serde_json::Value;

#[path = "stories/fixtures.rs"]
mod fixtures;

pub use fixtures::{StoryFixture, StoryMotion};

pub const STORY_ENTRY: &str = "Story";
const HEADER: &str = "// fret-story ";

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
    Source(BlueprintError),
    MissingEntry,
    DuplicateEntry,
    DuplicateId { id: String, first: AssetUri },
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
            Self::Source(error) => error.fmt(formatter),
            Self::MissingEntry => write!(formatter, "missing `export template {STORY_ENTRY}`"),
            Self::DuplicateEntry => write!(formatter, "multiple templates named `{STORY_ENTRY}`"),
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

pub fn parse_story_header(source: &str) -> Result<StoryHeader, StoryError> {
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
    Ok(StoryHeader {
        id: string("id")?,
        title: string("title")?,
        symbols,
        viewport,
        fixture,
    })
}

#[derive(Debug)]
pub struct Story<'source> {
    pub uri: AssetUri,
    pub header: StoryHeader,
    pub source: &'source str,
    entry: Range<usize>,
    usages: BTreeMap<String, Range<usize>>,
}

impl Story<'_> {
    pub fn snippet(&self) -> &str {
        &self.source[self.entry.clone()]
    }

    /// Extracts a template containing an authored use of the catalog symbol.
    pub fn snippet_for_symbol(&self, symbol: &str) -> Option<&str> {
        let candidate = self.catalog_symbol(symbol)?;
        let (_, local) = symbol_parts(candidate);
        let range = self.usages.iter().find_map(|(usage, range)| {
            let (_, name) = symbol_parts(usage);
            normalized_symbol(name)
                .eq(normalized_symbol(local))
                .then_some(range)
        })?;
        Some(&self.source[range.clone()])
    }

    fn catalog_symbol(&self, symbol: &str) -> Option<&str> {
        catalog_symbol(&self.uri, &self.header, symbol)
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
        Self::discover(sources.into_iter().filter(|(uri, source)| {
            parse_story_header(source)
                .is_ok_and(|header| catalog_symbol(uri, &header, symbol).is_some())
        }))
    }

    pub fn discover(
        sources: impl IntoIterator<Item = (AssetUri, &'source str)>,
    ) -> Result<Self, StoryCatalogError> {
        let mut sources: Vec<_> = sources.into_iter().collect();
        sources.sort_unstable_by(|(left, _), (right, _)| left.cmp(right));
        let mut catalog = Self::default();
        for (uri, source) in sources {
            let story = parse_story(&uri, source).map_err(|kind| StoryCatalogError {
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

fn catalog_symbol<'a>(uri: &AssetUri, header: &'a StoryHeader, symbol: &str) -> Option<&'a str> {
    let (namespace, local) = symbol_parts(symbol);
    let story_namespace = uri.rel_path().split_once('/').map(|(prefix, _)| prefix);
    header.symbols.iter().find_map(|candidate| {
        let (declared, name) = symbol_parts(candidate);
        (namespace.is_none_or(|namespace| Some(namespace) == declared.or(story_namespace))
            && normalized_symbol(name).eq(normalized_symbol(local)))
        .then_some(candidate.as_str())
    })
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
) -> Result<Story<'source>, StoryError> {
    let header = parse_story_header(source)?;
    let blueprint = parse_blueprint(source).map_err(StoryError::Source)?;
    let mut entries = blueprint.declarations.iter().filter(|node| {
        node.tag == "template"
            && node.entries.first().and_then(|entry| entry.as_str()) == Some(STORY_ENTRY)
    });
    let entry = entries.next().ok_or(StoryError::MissingEntry)?;
    if entries.next().is_some() {
        return Err(StoryError::DuplicateEntry);
    }
    if !entry.exported {
        return Err(StoryError::MissingEntry);
    }
    let mut usages = BTreeMap::new();
    for template in std::iter::once(entry).chain(
        blueprint
            .declarations
            .iter()
            .filter(|node| node.tag == "template" && node.span != entry.span),
    ) {
        let range = node_range(template);
        let mut pending: Vec<_> = template.children.iter().collect();
        while let Some(node) = pending.pop() {
            let name = if node.tag == "use" {
                node.entries.first().and_then(|entry| entry.as_str())
            } else {
                Some(node.tag.as_str())
            };
            if let Some(name) = name {
                usages
                    .entry(name.to_owned())
                    .or_insert_with(|| range.clone());
            }
            pending.extend(&node.children);
        }
    }
    Ok(Story {
        uri: uri.clone(),
        header,
        source,
        entry: node_range(entry),
        usages,
    })
}

fn node_range(node: &BlueprintNode) -> Range<usize> {
    node.span.start..node.span.start + node.span.len
}
