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
pub(crate) use resource::{
    binding_path, binding_uri, patch_texture_resource_binding, resource_color, texture_id,
    texture_resolution,
};
pub use visibility::{ImportItem, SymbolKind, Visibility, VisibleBinding};
pub(crate) use visibility::{ModuleNames, ModuleScope, TokenLinks, visibility};

use crate::blueprint::SourceSpan;
use crate::macros::{accessors, data_records};
#[cfg(feature = "source")]
use crate::{BlueprintError, SandboxPolicy, SourceStore, UiBlueprint};
use package::EMPTY_PACKAGE_ROOTS;
use serde::{Deserialize, Serialize};
use smol_str::{SmolStr, format_smolstr};
use std::{fmt, sync::Arc};
use thiserror::Error;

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
