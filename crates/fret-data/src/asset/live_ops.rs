//! Content-addressed updates to an in-memory asset bundle.

use std::sync::Arc;

use serde::{Deserialize, Serialize};
use smol_str::SmolStr;
use thiserror::Error;

use crate::asset::{
    AssetProvider, AssetStatus, AssetUri, MemoryAssetProvider, PackageRoots, poll_asset,
};
use crate::schema::sha256;

/// The expected contents of an asset, such as a `.fret` module, Fluent catalog, or atlas page.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LiveOpsEntry {
    /// Asset addressed by this manifest entry.
    pub uri: AssetUri,
    /// A lowercase, 64-character SHA-256 digest of the exact asset bytes.
    pub sha256: String,
}

impl LiveOpsEntry {
    /// Computes an entry from the exact asset bytes.
    pub fn from_bytes(uri: AssetUri, bytes: &[u8]) -> Self {
        Self {
            uri,
            sha256: sha256::digest(bytes),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Error)]
#[non_exhaustive]
/// A manifest could not be normalized into unique, valid entries.
pub enum LiveOpsManifestError {
    #[error("invalid SHA-256 digest for `{0}`")]
    /// The entry contains an invalid SHA-256 digest.
    InvalidDigest(AssetUri),
    #[error("duplicate manifest asset `{0}`")]
    /// The manifest repeats a normalized URI.
    DuplicateAsset(AssetUri),
}

/// A complete bundle inventory supplied by the host. Entries serialize in canonical URI order.
#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "ManifestWire")]
pub struct LiveOpsManifest {
    entries: Arc<[LiveOpsEntry]>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ManifestWire {
    entries: Vec<LiveOpsEntry>,
}

impl TryFrom<ManifestWire> for LiveOpsManifest {
    type Error = LiveOpsManifestError;

    fn try_from(wire: ManifestWire) -> Result<Self, Self::Error> {
        Self::new(wire.entries)
    }
}

impl LiveOpsManifest {
    /// Builds a validated manifest with entries ordered by normalized URI.
    pub fn new(
        entries: impl IntoIterator<Item = LiveOpsEntry>,
    ) -> Result<Self, LiveOpsManifestError> {
        let mut entries: Vec<_> = entries.into_iter().collect();
        entries.sort_unstable_by(|left, right| left.uri.cmp(&right.uri));
        for entry in &entries {
            if entry.sha256.len() != 64
                || !entry
                    .sha256
                    .bytes()
                    .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
            {
                return Err(LiveOpsManifestError::InvalidDigest(entry.uri.clone()));
            }
        }
        for pair in entries.windows(2) {
            if pair[0].uri == pair[1].uri {
                return Err(LiveOpsManifestError::DuplicateAsset(pair[0].uri.clone()));
            }
        }
        Ok(Self {
            entries: entries.into(),
        })
    }

    /// Returns the manifest entries in normalized URI order.
    pub fn entries(&self) -> &[LiveOpsEntry] {
        &self.entries
    }

    /// Plans inserts, replacements, and removals without reading any asset payloads.
    pub fn diff(&self, target: &Self) -> ManifestPatchPlan {
        let mut changed = Vec::new();
        let mut removed = Vec::new();
        let mut current = self.entries.iter().enumerate().peekable();
        for (index, entry) in target.entries.iter().enumerate() {
            while let Some((index, _)) = current.next_if(|(_, old)| old.uri < entry.uri) {
                removed.push(index);
            }
            if current
                .next_if(|(_, old)| old.uri == entry.uri)
                .is_none_or(|(_, old)| old.sha256 != entry.sha256)
            {
                changed.push(index);
            }
        }
        removed.extend(current.map(|(index, _)| index));
        ManifestPatchPlan {
            base: self.clone(),
            target: target.clone(),
            changed,
            removed,
        }
    }
}

/// The byte requests and retirements for a patch, pinned to its source and target manifests.
#[derive(Debug, Clone)]
pub struct ManifestPatchPlan {
    base: LiveOpsManifest,
    target: LiveOpsManifest,
    changed: Vec<usize>,
    removed: Vec<usize>,
}

impl ManifestPatchPlan {
    /// New and changed assets in canonical URI order. Equal hashes need no fetch.
    pub fn changed(&self) -> impl ExactSizeIterator<Item = &LiveOpsEntry> {
        self.changed
            .iter()
            .map(|&index| &self.target.entries[index])
    }

    /// Iterates over URIs absent from the destination manifest.
    pub fn removed(&self) -> impl ExactSizeIterator<Item = &AssetUri> {
        self.removed
            .iter()
            .map(|&index| &self.base.entries[index].uri)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Error)]
#[non_exhaustive]
/// The provider could not apply the manifest update atomically.
pub enum ManifestPatchError {
    #[error("patch base differs from the active manifest")]
    /// The patch was generated from a different manifest revision.
    StaleBase,
    #[error("asset `{0}` does not resolve in the destination package roots")]
    /// The destination URI does not resolve in the package roots.
    InvalidDestination(AssetUri),
    #[error("asset `{0}` is pending")]
    /// A changed asset is still loading.
    Pending(AssetUri),
    #[error("asset `{0}` is missing")]
    /// A changed asset is missing from the provider.
    NotFound(AssetUri),
    #[error("could not fetch `{uri}`: {message}")]
    /// A changed asset could not be read.
    Read {
        /// URI of the affected asset.
        uri: AssetUri,
        /// Provider error message.
        message: SmolStr,
    },
    #[error("SHA-256 mismatch for `{uri}`: expected {expected}, got {actual}")]
    /// The supplied asset bytes do not match the destination manifest.
    HashMismatch {
        /// URI of the affected asset.
        uri: AssetUri,
        /// Digest declared by the destination manifest.
        expected: String,
        /// Digest computed from the supplied bytes.
        actual: String,
    },
    #[error("asset revisions exhausted")]
    /// The provider cannot assign another revision.
    RevisionExhausted,
}

/// A verified live bundle exposed through the standard [`AssetProvider`] interface.
/// Start with an empty bundle and apply a patch to install the initial inventory.
#[derive(Debug, Default)]
pub struct LiveOpsAssetProvider {
    assets: MemoryAssetProvider,
    manifest: LiveOpsManifest,
}

impl LiveOpsAssetProvider {
    /// Creates an empty provider with the supplied package roots.
    pub fn new(roots: PackageRoots) -> Self {
        Self {
            assets: MemoryAssetProvider::new(roots),
            manifest: LiveOpsManifest::default(),
        }
    }

    /// Returns the currently published manifest.
    pub fn manifest(&self) -> &LiveOpsManifest {
        &self.manifest
    }

    /// Polls only changed assets and verifies their exact bytes before changing the active
    /// bundle. Any error leaves the manifest, bytes, and revisions intact. The source provider
    /// and its read lifecycle belong to the caller, who can retry the plan after `Pending`.
    /// The host supplies a trusted manifest and decides when to reload consumers of the bundle.
    pub fn apply_patch(
        &mut self,
        plan: &ManifestPatchPlan,
        source: &mut dyn AssetProvider,
    ) -> Result<(), ManifestPatchError> {
        if self.manifest != plan.base {
            return Err(ManifestPatchError::StaleBase);
        }
        let roots = self.assets.package_roots();
        let mut staged = Vec::with_capacity(plan.changed.len());
        for entry in plan.changed() {
            let uri = &entry.uri;
            if roots.resolve(uri.as_str()).as_ref() != Ok(uri) {
                return Err(ManifestPatchError::InvalidDestination(uri.clone()));
            }
            let bytes = match poll_asset(source, uri) {
                AssetStatus::Ready { bytes, .. } => bytes,
                AssetStatus::Pending => return Err(ManifestPatchError::Pending(uri.clone())),
                AssetStatus::NotFound => return Err(ManifestPatchError::NotFound(uri.clone())),
                AssetStatus::Error(message) => {
                    return Err(ManifestPatchError::Read {
                        uri: uri.clone(),
                        message,
                    });
                }
            };
            let actual = sha256::digest(bytes.as_ref());
            if actual != entry.sha256 {
                return Err(ManifestPatchError::HashMismatch {
                    uri: uri.clone(),
                    expected: entry.sha256.clone(),
                    actual,
                });
            }
            staged.push((uri.clone(), bytes));
        }
        self.assets
            .publish_verified_patch(staged, plan.removed())
            .ok_or(ManifestPatchError::RevisionExhausted)?;
        self.manifest = plan.target.clone();
        Ok(())
    }
}

impl AssetProvider for LiveOpsAssetProvider {
    fn package_roots(&self) -> &PackageRoots {
        self.assets.package_roots()
    }

    fn supports_scheme(&self, scheme: &str) -> bool {
        self.assets.supports_scheme(scheme)
    }

    fn companion_palette_candidates(&self, package: &str) -> Vec<AssetUri> {
        self.assets.companion_palette_candidates(package)
    }

    fn fetch(&mut self, uri: &str) -> AssetStatus {
        self.assets.fetch(uri)
    }

    fn revision(&self, uri: &str) -> Option<u64> {
        self.assets.revision(uri)
    }
}
