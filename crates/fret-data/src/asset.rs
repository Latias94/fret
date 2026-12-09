//! Logical asset names and synchronous provider polling for `.fret` imports.

#[cfg(feature = "source")]
mod loader;
pub mod material;
mod package;
mod provider;
mod resource;
mod visibility;

#[cfg(feature = "source")]
pub(crate) use loader::LoadProvenance;
#[cfg(feature = "source")]
pub use loader::{AssetLoader, AssetLoaderConfig};
pub use package::{PackageRootError, PackageRoots};
pub use provider::{CompositeAssetProvider, MemoryAssetProvider};
pub use resource::{ResourceStatus, TextureResolution};
pub(crate) use resource::{binding_path, binding_uri, texture_id, texture_resolution};
pub(crate) use visibility::{ImportDag, ModuleNames, ModuleScope, TokenLinks, visibility};
pub use visibility::{ImportItem, SymbolKind, Visibility, VisibleBinding};

use crate::blueprint::SourceSpan;
use crate::macros::{accessors, data_records};
#[cfg(feature = "source")]
use crate::{
    SandboxPolicy,
    blueprint::{
        BlueprintError, BlueprintNode, Diagnostic, SourceSnapshot, SourceStore, UiBlueprint,
        invalid, source_span,
    },
};
use package::EMPTY_PACKAGE_ROOTS;
#[cfg(feature = "source")]
use rustc_hash::FxHashMap;
use serde::{Deserialize, Serialize};
use smol_str::{SmolStr, format_smolstr};
#[cfg(feature = "source")]
use std::{collections::hash_map::Entry, rc::Rc};
use std::{fmt, sync::Arc};
use thiserror::Error;

#[cfg(feature = "source")]
fn conflict(
    blueprint: &UiBlueprint,
    span: SourceSpan,
    message: String,
    previous: SourceSpan,
    previous_message: String,
) -> BlueprintError {
    let mut error = blueprint.attach_error_source(invalid(span, message));
    if let Some(source) = blueprint.source_snapshots.get(previous.file_id as usize) {
        error.diagnostics.push(Diagnostic::new(
            Arc::clone(source),
            previous,
            previous_message,
            None,
        ));
    }
    error
}

#[cfg(feature = "source")]
const MAX_IMPORT_DEPTH: usize = 32;
#[cfg(feature = "source")]
const MAX_IMPORT_FILES: usize = 256;
#[cfg(feature = "source")]
const MAX_IMPORT_PROJECTIONS: usize = 512;

data_records! {
    /// Asset bytes borrowed from a compiled registry or retained by a provider.
    [Clone] pub enum AssetBytes {
        /// Bytes stored for the lifetime of the program.
        Static(&'static [u8]),
        /// Reference-counted bytes from a mutable source.
        Shared(Arc<[u8]>)
    }
    /// Result of requesting an asset from an injected provider.
    [Clone] pub enum AssetStatus {
        /// The requested revision is available.
        Ready {
            /// Contents of the asset.
            bytes: AssetBytes,
            /// Provider revision used to detect changes.
            rev: u64
        },
        /// Loading has started and the asset is still pending.
        Pending,
        /// The provider has no asset at this URI.
        NotFound,
        /// The provider failed to read the asset.
        Error(SmolStr)
    }
    /// A source module and the import projection through which it was loaded.
    [Clone, PartialEq, Eq] pub struct AssetDependency {
        /// Normalized URI of the source asset.
        pub uri: AssetUri,
        /// Revision resolved when this dependency was loaded.
        pub rev: u64,
        /// Blueprint-local file identifier.
        pub file_id: u32,
        /// Qualified namespace of this source projection.
        pub namespace: SmolStr,
        /// Exact import edges and activation scope for this file projection.
        pub projection: ImportProjection,
    }
    /// Import edges and theme ownership of one projection of a physical source file.
    [Clone, PartialEq, Eq] pub struct ImportProjection {
        /// The projected theme declaration that owns this activation, if any.
        pub activation: Option<SourceSpan>,
        /// Resolved edges in authored order. In a pending load only ready targets have edges.
        pub imports: Vec<ImportEdge>,
    }
    /// An authored import resolved to a projection in the same blueprint.
    [Clone, PartialEq, Eq] pub struct ImportEdge {
        /// Span of the importing declaration.
        pub directive: SourceSpan,
        /// Local namespace alias supplied by the import.
        pub alias: Option<SmolStr>,
        /// Whether this is a public re-export outside a named theme activation.
        pub exported: bool,
        /// The visibility of the import declaration in its own scope.
        pub visibility: Visibility,
        /// Selected names and aliases. An empty list imports only the shared sheets.
        pub selection: Option<Arc<[ImportItem]>>,
        /// File ID of the exact target projection in this load.
        pub target: u32,
    }
    #[cfg(feature = "source")]
    /// Status of a source load across the full import closure.
    [] pub enum LoadOutcome {
        /// All source modules are available and the blueprint was linked.
        Ready(UiBlueprint),
        /// The blueprint is waiting for one or more source modules.
        Pending {
            /// Distinct canonical URIs awaiting bytes, in discovery order.
            uris: Vec<AssetUri>,
            /// Successfully read source projections and their revisions from this attempt.
            dependencies: Vec<AssetDependency>,
        },
    }
}

impl AssetStatus {
    /// Reports the provider read lifecycle. `Ready` means the asset bytes are available.
    pub const fn resource_status(&self) -> ResourceStatus {
        match self {
            Self::Ready { .. } => ResourceStatus::Ready,
            Self::Pending => ResourceStatus::Loading,
            Self::NotFound | Self::Error(_) => ResourceStatus::Error,
        }
    }
}

/// A document's logical asset reference, not yet resolved against its directory.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize)]
#[serde(transparent)]
pub struct AssetRef(SmolStr);

/// A normalized local, package-qualified, or scheme-qualified asset name.
/// With the `atlas` feature, serde encodes it as `(package_id, rel_path)`.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct AssetUri {
    path: SmolStr,
    package_end: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Error)]
#[error(
    "expected a portable asset path, `@org/pkg/path`, or `scheme://path` that stays within its root"
)]
/// An asset URI or reference violates the supported path grammar.
pub struct InvalidAssetUri;

impl AssetRef {
    /// Normalizes separators and `.` segments without resolving relative `..` segments.
    pub fn new(reference: &str) -> Result<Self, InvalidAssetUri> {
        normalize_uri(reference, true).map(Self)
    }

    /// Returns the reference as supplied to the resolver.
    pub fn as_str(&self) -> &str {
        self.0.as_str()
    }

    fn is_rooted(&self) -> bool {
        self.0.starts_with('@') || self.0.contains("://")
    }
}

impl<'de> Deserialize<'de> for AssetRef {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let reference = SmolStr::deserialize(deserializer)?;
        Self::new(&reference).map_err(serde::de::Error::custom)
    }
}

impl From<AssetUri> for AssetRef {
    fn from(uri: AssetUri) -> Self {
        Self(uri.path)
    }
}

impl AssetUri {
    /// Normalizes a root-relative, package-qualified, or scheme-qualified path with no `..`.
    /// Use [`PackageRoots::resolve`] when resolving a path in a registered scope.
    pub fn new(uri: &str) -> Result<Self, InvalidAssetUri> {
        EMPTY_PACKAGE_ROOTS.resolve(uri)
    }

    /// Returns the normalized URI string.
    pub fn as_str(&self) -> &str {
        self.path.as_str()
    }

    /// Returns the URI scheme, if present.
    pub fn scheme(&self) -> Option<&str> {
        self.as_str().split_once("://").map(|(scheme, _)| scheme)
    }

    /// The canonical path after the scheme separator, including its scope segment.
    pub fn scheme_path(&self) -> Option<&str> {
        self.as_str().split_once("://").map(|(_, path)| path)
    }

    /// Returns the package identifier of a package-qualified URI.
    pub fn package_id(&self) -> Option<&str> {
        (self.package_end != 0).then(|| &self.path[..self.package_end])
    }

    /// Removes the package prefix if present. A scheme-qualified URI stays intact.
    pub fn rel_path(&self) -> &str {
        self.package_id()
            .map_or(self.as_str(), |package| &self.path[package.len() + 1..])
    }

    /// Resolves from this asset's directory without crossing its root. For a scheme URI,
    /// the first segment after `://` is the root for relative references.
    /// Use [`PackageRoots::resolve_ref`] for references that select a different scoped package.
    pub fn resolve(&self, reference: &AssetRef) -> Result<Self, InvalidAssetUri> {
        let target = reference.as_str();
        if target.contains("://") {
            return Self::new(target);
        }
        if target.starts_with('@') {
            if let Some(package) = self.package_id()
                && let Some(suffix) = target.strip_prefix(package)
            {
                if suffix.starts_with('/') {
                    return Ok(Self {
                        path: reference.0.clone(),
                        package_end: self.package_end,
                    });
                }
                if suffix.is_empty() {
                    return Err(InvalidAssetUri);
                }
            }
            return Self::new(target);
        }
        let (scheme, base) = self.as_str().split_once("://").map_or_else(
            || (None, self.rel_path()),
            |(scheme, path)| (Some(scheme), path),
        );
        let directory = base
            .rsplit_once('/')
            .map(|(dir, _)| dir)
            .or_else(|| scheme.map(|_| base));
        let mut segments: Vec<_> = directory
            .into_iter()
            .flat_map(|dir| dir.split('/'))
            .collect();
        let root_depth = usize::from(scheme.is_some());
        for part in target.split('/') {
            if part == ".." {
                if segments.len() == root_depth {
                    return Err(InvalidAssetUri);
                }
                segments.pop();
            } else {
                segments.push(part);
            }
        }
        if segments.is_empty() || (self.package_end == 0 && segments[0].starts_with('@')) {
            return Err(InvalidAssetUri);
        }
        let relative = segments.join("/");
        let path = match (scheme, self.package_id()) {
            (Some(scheme), _) => format_smolstr!("{scheme}://{relative}"),
            (_, Some(package)) => format_smolstr!("{package}/{relative}"),
            _ => relative.into(),
        };
        Ok(Self {
            path,
            package_end: self.package_end,
        })
    }
}

fn normalize_uri(uri: &str, relative_parent: bool) -> Result<SmolStr, InvalidAssetUri> {
    let Some((scheme, path)) = uri.split_once("://") else {
        return normalize_path(uri, relative_parent);
    };
    if !valid_scheme(scheme) || path.starts_with('@') {
        return Err(InvalidAssetUri);
    }
    let path = normalize_path(path, false)?;
    Ok(format_smolstr!("{scheme}://{path}"))
}

pub(crate) fn valid_scheme(scheme: &str) -> bool {
    let mut bytes = scheme.bytes();
    bytes.next().is_some_and(|first| first.is_ascii_lowercase())
        && bytes.all(|byte| {
            byte.is_ascii_lowercase() || byte.is_ascii_digit() || matches!(byte, b'+' | b'.' | b'-')
        })
}

fn normalize_path(path: &str, relative_parent: bool) -> Result<SmolStr, InvalidAssetUri> {
    if path.starts_with('/') || path.contains(forbidden_path_char) {
        return Err(InvalidAssetUri);
    }
    let segments: Vec<_> = path
        .split('/')
        .filter(|segment| !matches!(*segment, "" | "."))
        .collect();
    let (first, tail) = segments.split_first().ok_or(InvalidAssetUri)?;
    let (names, allow_parent) = if let Some(package) = first.strip_prefix('@') {
        if !path.starts_with('@')
            || tail.len() < 2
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

fn forbidden_path_char(ch: char) -> bool {
    matches!(
        ch,
        '\\' | ':' | '?' | '#' | '%' | '<' | '>' | '"' | '|' | '*'
    ) || ch.is_control()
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
        (self.package_id(), self.rel_path()).serialize(serializer)
    }
}

#[cfg(feature = "atlas")]
impl<'de> serde::Deserialize<'de> for AssetUri {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let (package, relative) = <(Option<String>, String)>::deserialize(deserializer)?;
        let uri = if let Some(package) = &package {
            let mut roots = PackageRoots::new();
            roots.insert(package).map_err(serde::de::Error::custom)?;
            roots.resolve(&format_smolstr!("{package}/{relative}"))
        } else {
            Self::new(&relative)
        }
        .map_err(serde::de::Error::custom)?;
        if uri.package_id() != package.as_deref() || uri.rel_path() != relative {
            return Err(serde::de::Error::custom(InvalidAssetUri));
        }
        Ok(uri)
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
/// Injected asset lookup for source, image, and other retained resources.
pub trait AssetProvider {
    /// Declares the package boundaries used by both the loader and this provider.
    fn package_roots(&self) -> &PackageRoots {
        &EMPTY_PACKAGE_ROOTS
    }

    /// Opts in to a scheme before Fret sends its canonical URIs to this provider.
    /// Local and package-qualified assets do not require scheme support.
    fn supports_scheme(&self, _scheme: &str) -> bool {
        false
    }

    /// Lists canonical candidate palettes for a package's standalone static checks.
    /// The compiler links palettes through authored imports.
    fn companion_palette_candidates(&self, _package: &str) -> Vec<AssetUri> {
        Vec::new()
    }

    /// A canonical URI and ready revision identify immutable bytes for this provider's lifetime,
    /// including across [`Self::release`] and reuse of the URI.
    fn fetch(&mut self, uri: &str) -> AssetStatus;
    /// Returns the latest revision known to this provider.
    fn revision(&self, uri: &str) -> Option<u64>;

    /// Releases a canonical URI after its last consumer drops it.
    fn release(&mut self, _uri: &AssetUri) {}
}

/// Polls an asset through the caller's provider without dispatching unsupported schemes.
pub fn poll_asset(provider: &mut dyn AssetProvider, uri: &AssetUri) -> AssetStatus {
    let uri = match provider.package_roots().canonicalize(uri) {
        Ok(uri) => uri,
        Err(error) => return AssetStatus::Error(error.to_string().into()),
    };
    if let Some(scheme) = uri.scheme()
        && !provider.supports_scheme(scheme)
    {
        return AssetStatus::Error(format_smolstr!("unsupported asset scheme `{scheme}`"));
    }
    provider.fetch(uri.as_str())
}

/// Loads a blueprint or reports pending URIs and the source projections read so far.
/// Retry from the original URI when a pending asset or a recorded dependency changes.
#[cfg(feature = "source")]
pub fn load_blueprint(
    provider: &mut dyn AssetProvider,
    uri: &AssetUri,
) -> Result<LoadOutcome, BlueprintError> {
    load_blueprint_with_sources(provider, uri, &mut SourceStore::default())
}

/// Loads from a provider and reuses live source snapshots for unchanged revisions.
#[cfg(feature = "source")]
pub fn load_blueprint_with_sources(
    provider: &mut dyn AssetProvider,
    uri: &AssetUri,
    sources: &mut SourceStore,
) -> Result<LoadOutcome, BlueprintError> {
    AssetLoader::new(provider, sources).load(uri)
}

/// Loads an untrusted blueprint, authorizing the entry URI and each import before fetching.
#[cfg(feature = "source")]
pub fn load_blueprint_with_policy(
    provider: &mut dyn AssetProvider,
    uri: &AssetUri,
    policy: &SandboxPolicy,
) -> Result<LoadOutcome, BlueprintError> {
    load_blueprint_with_sources_and_policy(provider, uri, &mut SourceStore::default(), policy)
}

/// Loads an untrusted blueprint and reuses live snapshots of unchanged source revisions.
#[cfg(feature = "source")]
pub fn load_blueprint_with_sources_and_policy(
    provider: &mut dyn AssetProvider,
    uri: &AssetUri,
    sources: &mut SourceStore,
    policy: &SandboxPolicy,
) -> Result<LoadOutcome, BlueprintError> {
    AssetLoader::new(provider, sources)
        .with_policy(policy)
        .load(uri)
}

#[cfg(feature = "source")]
fn load(
    provider: &mut dyn AssetProvider,
    uri: &AssetUri,
    sources: &mut SourceStore,
    policies: loader::SourcePolicies<'_>,
    limits: fret_syntax::ParseLimits,
) -> Result<LoadOutcome, BlueprintError> {
    let uri = provider
        .package_roots()
        .canonicalize(uri)
        .map_err(|error| invalid(SourceSpan::default(), format!("{uri}: {error}")))?;
    sources.prune();
    let mut load = Load {
        policies,
        limits,
        ..Load::default()
    };
    load.visit(provider, sources, &uri, SmolStr::default(), None, None)
        .map_err(|error| {
            if error.diagnostics.is_empty()
                && let Some(source) = load.source_snapshots.get(error.span.file_id as usize)
            {
                return error.with_source(Arc::clone(source));
            }
            error
        })?;
    if load.pending.is_empty() {
        Ok(LoadOutcome::Ready(load.finish(provider.package_roots())?))
    } else {
        Ok(LoadOutcome::Pending {
            uris: load.pending,
            dependencies: load.dependencies,
        })
    }
}

#[cfg(feature = "source")]
#[derive(Default)]
struct Load<'policy> {
    policies: loader::SourcePolicies<'policy>,
    limits: fret_syntax::ParseLimits,
    visiting: Vec<AssetUri>,
    snapshots: FxHashMap<AssetUri, Snapshot>,
    dependencies: Vec<AssetDependency>,
    source_snapshots: Vec<Arc<SourceSnapshot>>,
    postorder: Vec<(u32, Option<ThemeImport>)>,
    projections: usize,
    pending: Vec<AssetUri>,
}

#[cfg(feature = "source")]
struct Snapshot {
    document: Option<Document>,
    projections: FxHashMap<(SmolStr, Option<SourceSpan>), Option<u32>>,
    heights: [usize; 2],
}

#[cfg(feature = "source")]
struct Document {
    declarations: Vec<BlueprintNode>,
    imports: Rc<[Import]>,
    source: Arc<SourceSnapshot>,
    rev: u64,
    file_id: u32,
}

#[cfg(feature = "source")]
struct Import {
    target: Result<AssetUri, InvalidAssetUri>,
    alias: Option<SmolStr>,
    visibility: Visibility,
    selection: Option<Arc<[ImportItem]>>,
    span: SourceSpan,
    path_span: SourceSpan,
    theme: Option<SourceSpan>,
}

#[cfg(feature = "source")]
struct ImportSite<'a> {
    base: &'a AssetUri,
    source: &'a Arc<SourceSnapshot>,
    directive: SourceSpan,
    path: SourceSpan,
}

#[cfg(feature = "source")]
#[derive(Clone, Copy)]
struct ThemeImport {
    block: SourceSpan,
    directive: SourceSpan,
}

#[cfg(feature = "source")]
impl Document {
    fn parse(
        package_roots: &PackageRoots,
        sources: &mut SourceStore,
        uri: &AssetUri,
        file_id: u32,
        bytes: AssetBytes,
        rev: u64,
        limits: fret_syntax::ParseLimits,
    ) -> Result<Self, BlueprintError> {
        let source = sources.retain_revision(uri, rev, bytes);
        let text = std::str::from_utf8(source.bytes()).map_err(|error| {
            let start = error.valid_up_to();
            let len = error.error_len().unwrap_or(source.bytes().len() - start);
            invalid(source_span(file_id, start, len), error.to_string())
                .with_source(Arc::clone(&source))
        })?;
        let parsed = crate::lowering::parse_document_with_limits(text, file_id, limits, || {
            Arc::clone(&source)
        })?;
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
                Ok(Import {
                    target: package_roots.resolve_ref(uri, reference),
                    alias: import.text("as").map(SmolStr::new),
                    visibility: import.visibility(),
                    selection: import
                        .flag("@selective-import")
                        .then(|| import.children.iter().map(ImportItem::lowered).collect())
                        .transpose()?,
                    span: import.span,
                    path_span: import.require_arg(0)?.span,
                    theme,
                })
            })
            .collect::<Result<Rc<[_]>, BlueprintError>>()
            .map_err(|error| error.with_source(Arc::clone(&source)))?;
        Ok(Self {
            declarations: parsed.declarations,
            imports,
            source,
            rev,
            file_id,
        })
    }
}

#[cfg(feature = "source")]
impl ImportSite<'_> {
    fn resolution_error(
        &self,
        provider: &mut dyn AssetProvider,
        policies: loader::SourcePolicies<'_>,
        describe: impl FnOnce(&str) -> String,
    ) -> BlueprintError {
        let authored = self
            .source
            .bytes()
            .get(self.path.start..self.path.start + self.path.len)
            .and_then(|literal| std::str::from_utf8(literal).ok())
            .and_then(fret_syntax::decode_string_literal);
        let message = describe(authored.as_deref().unwrap_or("<import>"));
        let suggestion = authored.and_then(|path| self.suggestion(provider, policies, &path));
        let summary = suggestion.as_ref().map_or_else(
            || message.clone(),
            |path| format!("{message}. Did you mean {path}?"),
        );
        let mut error = invalid(self.path, summary);
        error.diagnostics.push(Diagnostic::new(
            Arc::clone(self.source),
            self.path,
            message,
            suggestion,
        ));
        error
    }

    fn suggestion(
        &self,
        provider: &mut dyn AssetProvider,
        policies: loader::SourcePolicies<'_>,
        authored: &str,
    ) -> Option<SmolStr> {
        let filename = authored.rfind('/').map_or(0, |slash| slash + 1)..authored.len();
        let package = authored.strip_prefix('@').and_then(|_| {
            let start = authored.find('/')? + 1;
            let end = start + authored[start..].find('/')?;
            Some(start..end)
        });
        let mut suggestion = None;
        for part in [Some(filename), package].into_iter().flatten() {
            let name = &authored[part.clone()];
            for (from, to) in [('-', "_"), ('_', "-")] {
                if !name.contains(from) {
                    continue;
                }
                let path = format_smolstr!(
                    "{}{}{}",
                    &authored[..part.start],
                    name.replace(from, to),
                    &authored[part.end..]
                );
                let Ok(candidate) = AssetRef::new(&path).and_then(|reference| {
                    provider.package_roots().resolve_ref(self.base, &reference)
                }) else {
                    continue;
                };
                // Treat a suggestion as a separate, authorized probe. Only the
                // authored import can add a dependency or leave the load pending.
                if policies.check_asset(&candidate, self.path).is_err()
                    || !matches!(poll_asset(provider, &candidate), AssetStatus::Ready { .. })
                {
                    continue;
                }
                if suggestion.replace(path).is_some() {
                    return None;
                }
            }
        }
        suggestion
    }
}

#[cfg(feature = "source")]
impl Load<'_> {
    fn visit(
        &mut self,
        provider: &mut dyn AssetProvider,
        sources: &mut SourceStore,
        uri: &AssetUri,
        namespace: SmolStr,
        theme: Option<ThemeImport>,
        site: Option<ImportSite<'_>>,
    ) -> Result<(usize, Option<u32>), BlueprintError> {
        let span = site
            .as_ref()
            .map_or(SourceSpan::default(), |site| site.directive);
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
        if let Some(target) = cached.and_then(|snapshot| snapshot.projections.get(&projection)) {
            return Ok((height, *target));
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
                self.policies.check_asset(uri, span)?;
                let document = match poll_asset(provider, uri) {
                    AssetStatus::Ready { bytes, rev } => Some(Document::parse(
                        provider.package_roots(),
                        sources,
                        uri,
                        file_id,
                        bytes,
                        rev,
                        self.limits,
                    )?),
                    AssetStatus::Pending => None,
                    AssetStatus::NotFound => {
                        return Err(match site {
                            Some(site) => site.resolution_error(provider, self.policies, |path| {
                                format!("asset `{path}` not found")
                            }),
                            None => invalid(span, format!("asset `{uri}` not found")),
                        });
                    }
                    AssetStatus::Error(message) => {
                        return Err(invalid(span, format!("{uri}: {message}")));
                    }
                };
                if document.is_none() {
                    self.pending.push(uri.clone());
                }
                entry.insert(Snapshot {
                    document,
                    projections: FxHashMap::default(),
                    heights: [1; 2],
                })
            }
        };
        self.projections += 1;
        snapshot
            .projections
            .insert(projection, snapshot.document.as_ref().map(|_| file_id));
        let Some(document) = &snapshot.document else {
            return Ok((1, None));
        };
        let imports = Rc::clone(&document.imports);
        let source = Arc::clone(&document.source);
        self.source_snapshots.push(Arc::clone(&source));
        self.dependencies.push(AssetDependency {
            uri: uri.clone(),
            rev: document.rev,
            file_id,
            namespace: namespace.clone(),
            projection: ImportProjection {
                activation: theme.map(|theme| theme.block),
                imports: Vec::new(),
            },
        });
        self.visiting.push(uri.clone());
        let mut height = 1;
        for import in imports.iter() {
            let scope = match &import.alias {
                None => namespace.clone(),
                Some(alias) if namespace.is_empty() => alias.clone(),
                Some(alias) => format_smolstr!("{namespace}::{alias}"),
            };
            let span = SourceSpan {
                file_id,
                ..import.span
            };
            let site = ImportSite {
                base: uri,
                source: &source,
                directive: span,
                path: SourceSpan {
                    file_id,
                    ..import.path_span
                },
            };
            let target = import.target.as_ref().map_err(|error| {
                site.resolution_error(provider, self.policies, |path| {
                    format!("{uri}: import `{path}`: {error}")
                })
            })?;
            let theme = import
                .theme
                .map(|block| ThemeImport {
                    block: SourceSpan { file_id, ..block },
                    directive: span,
                })
                .or(theme);
            let (child_height, target) =
                self.visit(provider, sources, target, scope, theme, Some(site))?;
            height = height.max(1 + child_height);
            if let Some(target) = target {
                self.dependencies[file_id as usize]
                    .projection
                    .imports
                    .push(ImportEdge {
                        directive: span,
                        alias: import.alias.clone(),
                        exported: import.theme.is_none() && import.visibility == Visibility::Public,
                        visibility: import.visibility,
                        selection: import.selection.as_ref().map(|items| {
                            items
                                .iter()
                                .cloned()
                                .map(|mut item| {
                                    item.span.file_id = file_id;
                                    item.alias_span.file_id = file_id;
                                    item
                                })
                                .collect()
                        }),
                        target,
                    });
            }
        }
        self.visiting.pop();
        self.snapshots
            .get_mut(uri)
            .expect("visited asset is cached")
            .heights[mode] = height;
        self.postorder.push((file_id, theme));
        Ok((height, Some(file_id)))
    }

    fn finish(mut self, package_roots: &PackageRoots) -> Result<UiBlueprint, BlueprintError> {
        let mut declarations = Vec::new();
        let mut overlays = FxHashMap::<SourceSpan, Vec<BlueprintNode>>::default();
        let mut scope_declarations =
            vec![visibility::ScopeDeclarations::default(); self.dependencies.len()];
        let files: Vec<_> = self.postorder.iter().map(|&(file, _)| file).collect();
        for (file_id, theme) in self.postorder {
            let dependency = &self.dependencies[file_id as usize];
            let snapshot = self
                .snapshots
                .get_mut(&dependency.uri)
                .expect("visited asset is cached");
            let document = snapshot.document.as_mut().expect("all assets are ready");
            scope_declarations[file_id as usize] =
                visibility::ScopeDeclarations::collect(&document.declarations, file_id)
                    .map_err(|error| error.with_source(Arc::clone(&document.source)))?;
            let projection = (dependency.namespace.clone(), theme.map(|theme| theme.block));
            snapshot.projections.remove(&projection);
            if theme.is_some_and(|theme| {
                self.dependencies[theme.block.file_id as usize]
                    .projection
                    .activation
                    .is_some()
            }) {
                continue;
            }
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
        let import_dag = ImportDag::build(&self.dependencies);
        let mut source = UiBlueprint {
            declarations,
            dependencies: self.dependencies,
            source_snapshots: self.source_snapshots,
            package_roots: package_roots.clone(),
            localization: FxHashMap::default(),
            load_config: LoadProvenance::default(),
            module_scopes: Arc::default(),
            import_dag: Arc::new(import_dag),
            token_links: Arc::default(),
        };
        source.module_scopes = visibility::link_scopes(&source, scope_declarations, &files)
            .map_err(|error| source.attach_error_source(error))?
            .into();
        let mut declarations = std::mem::take(&mut source.declarations);
        for theme in declarations.iter_mut().filter(|node| node.tag == "theme") {
            visibility::retain_theme_styles(&source, theme);
        }
        source.declarations = declarations;
        source.token_links =
            Arc::new(TokenLinks::link(&source).map_err(|error| source.attach_error_source(error))?);
        source.validate_companion_palettes()?;
        Ok(source)
    }
}

#[cfg(feature = "source")]
fn theme_declaration(node: &BlueprintNode) -> bool {
    matches!(
        node.tag.as_str(),
        "import" | "layer" | "style" | "tokens" | "recipe"
    )
}

#[cfg(feature = "source")]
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

#[cfg(feature = "source")]
fn project_spans(nodes: &mut [BlueprintNode], file_id: u32) {
    for node in nodes {
        node.span.file_id = file_id;
        for entry in Arc::make_mut(&mut node.entries) {
            entry.span.file_id = file_id;
        }
        project_spans(&mut node.children, file_id);
    }
}
