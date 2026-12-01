//! Logical asset names and synchronous provider polling for `.fret` imports.

use crate::blueprint::{
    BlueprintError, BlueprintNode, SourceSnapshot, SourceSpan, SourceStore, UiBlueprint, invalid,
    parse_blueprint_document, source_span,
};
use crate::macros::{accessors, data_records};
use rustc_hash::{FxHashMap, FxHashSet};
use smol_str::{SmolStr, format_smolstr};
use std::{collections::hash_map::Entry, fmt, rc::Rc, sync::Arc};
use thiserror::Error;

const MAX_IMPORT_DEPTH: usize = 32;
const MAX_IMPORT_FILES: usize = 256;
const MAX_IMPORT_PROJECTIONS: usize = 512;

data_records! {
    [Clone] pub enum AssetBytes { Static(&'static [u8]), Shared(Arc<[u8]>) }
    [Clone] pub enum AssetStatus { Ready { bytes: AssetBytes, rev: u64 }, Pending, NotFound, Error(SmolStr) }
    [Clone, PartialEq, Eq] pub struct AssetDependency {
        pub uri: AssetUri, pub rev: u64, pub file_id: u32, pub namespace: SmolStr,
    }
    [] pub enum LoadOutcome {
        Ready(UiBlueprint),
        Pending {
            /// Distinct canonical URIs awaiting bytes, in discovery order.
            uris: Vec<AssetUri>,
            /// Successfully read source projections and their revisions from this attempt.
            dependencies: Vec<AssetDependency>,
        },
    }
}

/// A document's logical asset reference, not yet resolved against its directory.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct AssetRef(SmolStr);

/// A normalized, relative logical path supplied to an asset provider.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct AssetUri(SmolStr);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Error)]
#[error("expected a portable asset path or `@package/path` that stays within its root")]
pub struct InvalidAssetUri;

impl AssetRef {
    /// Normalizes separators and `.` segments without resolving relative `..` segments.
    pub fn new(reference: &str) -> Result<Self, InvalidAssetUri> {
        normalize_path(reference, true).map(Self)
    }

    pub fn as_str(&self) -> &str {
        self.0.as_str()
    }
}

impl From<AssetUri> for AssetRef {
    fn from(uri: AssetUri) -> Self {
        Self(uri.0)
    }
}

impl AssetUri {
    /// Normalizes a root-relative or package-qualified path with no `..` segments.
    pub fn new(uri: &str) -> Result<Self, InvalidAssetUri> {
        normalize_path(uri, false).map(Self)
    }

    pub fn as_str(&self) -> &str {
        self.0.as_str()
    }

    /// Resolves from this asset's directory without crossing the logical or package root.
    /// A reference starting with `@package/` explicitly selects that package instead.
    pub fn resolve(&self, reference: &AssetRef) -> Result<Self, InvalidAssetUri> {
        if reference.as_str().starts_with('@') {
            return Ok(Self(reference.0.clone()));
        }
        let directory = self.as_str().rsplit_once('/').map_or("", |(dir, _)| dir);
        let root_len = usize::from(directory.starts_with('@'));
        let mut segments: Vec<_> = directory
            .split('/')
            .filter(|part| !part.is_empty())
            .collect();
        for part in reference.as_str().split('/') {
            if part == ".." {
                if segments.len() == root_len {
                    return Err(InvalidAssetUri);
                }
                segments.pop();
            } else {
                segments.push(part);
            }
        }
        if segments.len() == root_len || (root_len == 0 && segments[0].starts_with('@')) {
            return Err(InvalidAssetUri);
        }
        Ok(Self(segments.join("/").into()))
    }
}

fn normalize_path(path: &str, relative_parent: bool) -> Result<SmolStr, InvalidAssetUri> {
    if path.starts_with('/')
        || path.contains(|ch: char| {
            matches!(
                ch,
                '\\' | ':' | '?' | '#' | '%' | '<' | '>' | '"' | '|' | '*'
            ) || ch.is_control()
        })
    {
        return Err(InvalidAssetUri);
    }
    let segments: Vec<_> = path
        .split('/')
        .filter(|segment| !matches!(*segment, "" | "."))
        .collect();
    let (first, tail) = segments.split_first().ok_or(InvalidAssetUri)?;
    let (names, allow_parent) = if let Some(package) = first.strip_prefix('@') {
        if !path.starts_with('@')
            || tail.is_empty()
            || package.contains(|ch: char| ch == '@' || ch.is_whitespace())
            || !portable_segment(package)
        {
            return Err(InvalidAssetUri);
        }
        (tail, false)
    } else {
        (segments.as_slice(), relative_parent)
    };
    if names.iter().any(|&name| {
        if name == ".." {
            !allow_parent
        } else {
            !portable_segment(name)
        }
    }) {
        return Err(InvalidAssetUri);
    }
    Ok(segments.join("/").into())
}

fn portable_segment(segment: &str) -> bool {
    if segment.ends_with(['.', ' ']) || segment.trim().is_empty() {
        return false;
    }
    let stem = segment.split_once('.').map_or(segment, |(stem, _)| stem);
    let stem = stem.trim_end_matches(' ');
    let is_device = ["CON", "PRN", "AUX", "NUL", "CONIN$", "CONOUT$"]
        .iter()
        .any(|device| stem.eq_ignore_ascii_case(device));
    let is_numbered_device = stem.split_at_checked(3).is_some_and(|(prefix, number)| {
        (prefix.eq_ignore_ascii_case("COM") || prefix.eq_ignore_ascii_case("LPT"))
            && matches!(
                number,
                "1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9" | "¹" | "²" | "³"
            )
    });
    !is_device && !is_numbered_device
}

#[cfg(feature = "atlas")]
impl serde::Serialize for AssetUri {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(self.as_str())
    }
}

#[cfg(feature = "atlas")]
impl<'de> serde::Deserialize<'de> for AssetUri {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let path = String::deserialize(deserializer)?;
        Self::new(&path).map_err(serde::de::Error::custom)
    }
}

impl fmt::Display for AssetUri {
    accessors! {
        fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result = f.write_str(self.as_str());
    }
}
impl AsRef<[u8]> for AssetBytes {
    accessors! {
        fn as_ref(&self) -> &[u8] = match self { Self::Static(bytes) => bytes, Self::Shared(bytes) => bytes };
    }
}
pub trait AssetProvider {
    /// A canonical URI and ready revision identify immutable bytes for this provider's lifetime,
    /// including across [`Self::release`] and reuse of the URI.
    fn fetch(&mut self, uri: &str) -> AssetStatus;
    fn revision(&self, uri: &str) -> Option<u64>;

    /// Releases a canonical URI after its last consumer drops it.
    fn release(&mut self, _uri: &AssetUri) {}
}

/// Loads a blueprint or reports pending URIs and the source projections read so far.
/// Retry from the original URI when a pending asset or a recorded dependency changes.
pub fn load_blueprint(
    provider: &mut dyn AssetProvider,
    uri: &AssetUri,
) -> Result<LoadOutcome, BlueprintError> {
    load_blueprint_with_sources(provider, uri, &mut SourceStore::default())
}

/// Loads from a provider and reuses live source snapshots for unchanged revisions.
pub fn load_blueprint_with_sources(
    provider: &mut dyn AssetProvider,
    uri: &AssetUri,
    sources: &mut SourceStore,
) -> Result<LoadOutcome, BlueprintError> {
    sources.prune();
    let mut load = Load::default();
    load.visit(
        provider,
        sources,
        uri,
        SmolStr::default(),
        None,
        SourceSpan::default(),
    )
    .map_err(|error| {
        if error.diagnostics.is_empty()
            && let Some(source) = load.source_snapshots.get(error.span.file_id as usize)
        {
            return error.with_source(Arc::clone(source));
        }
        error
    })?;
    if load.pending.is_empty() {
        Ok(LoadOutcome::Ready(load.finish()))
    } else {
        Ok(LoadOutcome::Pending {
            uris: load.pending,
            dependencies: load.dependencies,
        })
    }
}

#[derive(Default)]
struct Load {
    visiting: Vec<AssetUri>,
    snapshots: FxHashMap<AssetUri, Snapshot>,
    dependencies: Vec<AssetDependency>,
    source_snapshots: Vec<Arc<SourceSnapshot>>,
    postorder: Vec<(u32, Option<ThemeImport>)>,
    projections: usize,
    pending: Vec<AssetUri>,
}

struct Snapshot {
    document: Option<Document>,
    projections: FxHashSet<(SmolStr, Option<SourceSpan>)>,
    heights: [usize; 2],
}

struct Document {
    declarations: Vec<BlueprintNode>,
    imports: Rc<[Import]>,
    source: Arc<SourceSnapshot>,
    rev: u64,
    file_id: u32,
}

struct Import {
    target: Result<AssetUri, String>,
    alias: Option<SmolStr>,
    span: SourceSpan,
    theme: Option<SourceSpan>,
}

#[derive(Clone, Copy)]
struct ThemeImport {
    block: SourceSpan,
    directive: SourceSpan,
}

impl Document {
    fn fetch(
        provider: &mut dyn AssetProvider,
        sources: &mut SourceStore,
        uri: &AssetUri,
        file_id: u32,
        span: SourceSpan,
    ) -> Result<Option<Self>, BlueprintError> {
        let (bytes, rev) = match provider.fetch(uri.as_str()) {
            AssetStatus::Ready { bytes, rev } => (bytes, rev),
            AssetStatus::Pending => return Ok(None),
            AssetStatus::NotFound => return Err(invalid(span, format!("asset `{uri}` not found"))),
            AssetStatus::Error(message) => return Err(invalid(span, format!("{uri}: {message}"))),
        };
        let source = sources.retain_revision(uri, rev, bytes);
        let text = std::str::from_utf8(source.bytes()).map_err(|error| {
            let start = error.valid_up_to();
            let len = error.error_len().unwrap_or(source.bytes().len() - start);
            invalid(source_span(file_id, start, len), error.to_string())
                .with_source(Arc::clone(&source))
        })?;
        let parsed = parse_blueprint_document(text, file_id, Some(&source))?;
        let imports = parsed
            .declarations
            .iter()
            .flat_map(|node| {
                let theme = (node.tag == "theme").then_some(node.span);
                let children =
                    theme.map_or(std::slice::from_ref(node), |_| node.children.as_slice());
                children
                    .iter()
                    .filter(|child| child.tag == "import")
                    .map(move |child| (child, theme))
            })
            .map(|(import, theme)| {
                let reference = import.import_uri()?;
                let target = uri
                    .resolve(reference)
                    .map_err(|error| format!("{uri}: import `{}`: {error}", reference.as_str()));
                Ok(Import {
                    target,
                    alias: import.text("as").map(SmolStr::new),
                    span: import.span,
                    theme,
                })
            })
            .collect::<Result<Rc<[_]>, BlueprintError>>()
            .map_err(|error| error.with_source(Arc::clone(&source)))?;
        Ok(Some(Self {
            declarations: parsed.declarations,
            imports,
            source,
            rev,
            file_id,
        }))
    }
}

impl Load {
    fn visit(
        &mut self,
        provider: &mut dyn AssetProvider,
        sources: &mut SourceStore,
        uri: &AssetUri,
        namespace: SmolStr,
        theme: Option<ThemeImport>,
        span: SourceSpan,
    ) -> Result<usize, BlueprintError> {
        if self.visiting.contains(uri) {
            let cycle = self.visiting.iter().chain([uri]).map(AssetUri::as_str);
            let cycle = cycle.collect::<Vec<_>>().join(" -> ");
            return Err(invalid(span, format!("import cycle: {cycle}")));
        }
        let cached = self.snapshots.get(uri);
        let mode = usize::from(theme.is_some());
        let height = cached.map_or(1, |snapshot| snapshot.heights[mode]);
        if self.visiting.len() + height > MAX_IMPORT_DEPTH {
            return Err(invalid(
                span,
                format!("import depth exceeds {MAX_IMPORT_DEPTH}"),
            ));
        }
        let projection = (namespace.clone(), theme.map(|theme| theme.block));
        if cached.is_some_and(|snapshot| snapshot.projections.contains(&projection)) {
            return Ok(height);
        }
        if self.projections == MAX_IMPORT_PROJECTIONS {
            return Err(invalid(
                span,
                format!("import projection limit of {MAX_IMPORT_PROJECTIONS} exceeded"),
            ));
        }

        let file_id = self.dependencies.len() as u32;
        let distinct_files = self.snapshots.len();
        let snapshot = match self.snapshots.entry(uri.clone()) {
            Entry::Occupied(entry) => entry.into_mut(),
            Entry::Vacant(entry) => {
                if distinct_files == MAX_IMPORT_FILES {
                    return Err(invalid(
                        span,
                        format!("import file limit of {MAX_IMPORT_FILES} exceeded"),
                    ));
                }
                let document = Document::fetch(provider, sources, uri, file_id, span)?;
                if document.is_none() {
                    self.pending.push(uri.clone());
                }
                entry.insert(Snapshot {
                    document,
                    projections: FxHashSet::default(),
                    heights: [1; 2],
                })
            }
        };
        self.projections += 1;
        snapshot.projections.insert(projection);
        let Some(document) = &snapshot.document else {
            return Ok(1);
        };
        let imports = Rc::clone(&document.imports);
        self.source_snapshots.push(Arc::clone(&document.source));
        self.dependencies.push(AssetDependency {
            uri: uri.clone(),
            rev: document.rev,
            file_id,
            namespace: namespace.clone(),
        });
        self.visiting.push(uri.clone());
        let mut height = 1;
        for import in imports.iter() {
            if theme.is_some() && import.theme.is_some() {
                continue;
            }
            let scope = match &import.alias {
                None => namespace.clone(),
                Some(alias) if namespace.is_empty() => alias.clone(),
                Some(alias) => format_smolstr!("{namespace}::{alias}"),
            };
            let span = SourceSpan {
                file_id,
                ..import.span
            };
            let target = import
                .target
                .as_ref()
                .map_err(|message| invalid(span, message.as_str()))?;
            let theme = theme.or_else(|| {
                import.theme.map(|block| ThemeImport {
                    block: SourceSpan { file_id, ..block },
                    directive: span,
                })
            });
            height = height.max(1 + self.visit(provider, sources, target, scope, theme, span)?);
        }
        self.visiting.pop();
        self.snapshots
            .get_mut(uri)
            .expect("visited asset is cached")
            .heights[mode] = height;
        self.postorder.push((file_id, theme));
        Ok(height)
    }

    fn finish(mut self) -> UiBlueprint {
        let mut declarations = Vec::new();
        let mut overlays = FxHashMap::<SourceSpan, Vec<BlueprintNode>>::default();
        for (file_id, theme) in self.postorder {
            let dependency = &self.dependencies[file_id as usize];
            let snapshot = self
                .snapshots
                .get_mut(&dependency.uri)
                .expect("visited asset is cached");
            let document = snapshot.document.as_mut().expect("all assets are ready");
            let projection = (dependency.namespace.clone(), theme.map(|theme| theme.block));
            snapshot.projections.remove(&projection);
            let mut nodes = if snapshot.projections.is_empty() {
                let mut nodes = std::mem::take(&mut document.declarations);
                if theme.is_some() {
                    nodes.retain(theme_declaration);
                }
                nodes
            } else {
                document
                    .declarations
                    .iter()
                    .filter(|node| theme.is_none() || theme_declaration(node))
                    .cloned()
                    .collect()
            };
            if file_id != document.file_id {
                project_spans(&mut nodes, file_id);
            }
            if let Some(theme) = theme {
                if !nodes.is_empty() {
                    overlays.entry(theme.directive).or_default().extend(nodes);
                }
            } else {
                splice_theme_imports(&mut nodes, &mut overlays);
                declarations.extend(nodes);
            }
        }
        UiBlueprint {
            declarations,
            dependencies: self.dependencies,
            source_snapshots: self.source_snapshots,
        }
    }
}

fn theme_declaration(node: &BlueprintNode) -> bool {
    matches!(node.tag.as_str(), "import" | "style" | "tokens")
}

fn splice_theme_imports(
    declarations: &mut [BlueprintNode],
    overlays: &mut FxHashMap<SourceSpan, Vec<BlueprintNode>>,
) {
    if overlays.is_empty() {
        return;
    }
    for theme in declarations.iter_mut().filter(|node| node.tag == "theme") {
        if !theme
            .children
            .iter()
            .any(|child| child.tag == "import" && overlays.contains_key(&child.span))
        {
            continue;
        }
        let children = std::mem::take(&mut theme.children);
        theme.children.reserve(children.len());
        for child in children {
            let span = child.span;
            theme.children.push(child);
            if let Some(imports) = overlays.remove(&span) {
                theme.children.extend(imports);
            }
        }
    }
}

fn project_spans(nodes: &mut [BlueprintNode], file_id: u32) {
    for node in nodes {
        node.span.file_id = file_id;
        for entry in Arc::make_mut(&mut node.entries) {
            entry.span.file_id = file_id;
        }
        project_spans(&mut node.children, file_id);
    }
}
