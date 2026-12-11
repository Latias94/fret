//! Embedded `.fret` packages for App, Game, Studio, catalog stories, and shared assets.

use std::sync::OnceLock;

use fret_data::asset::{AssetBytes, AssetProvider, AssetStatus, AssetUri, PackageRoots};
#[cfg(feature = "manifest-json")]
use serde::{Deserialize, Serialize};

/// Entry point, descriptors, and controller runtime for the App core catalog.
#[cfg(feature = "app-core")]
pub mod app_core {
    pub use fret_base::{
        BaseRuntime, CONTROL_TAGS, builtin_descriptor_catalog as descriptor_catalog,
    };

    /// Canonical URI of the App core entry point.
    pub const ENTRY: &str = "@fret_ui/app/src/core.fret";
}

/// Versioned catalog for a set of packages distributed together.
#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "manifest-json", derive(Serialize, Deserialize))]
pub struct AssetBundleManifest {
    pub schema_version: u32,
    pub bundle_id: String,
    pub version: String,
    pub packages: Vec<PackageManifest>,
}

#[cfg(feature = "manifest-json")]
impl AssetBundleManifest {
    /// Serializes the manifest in field and list order. Built-in packages and entries
    /// are sorted by package ID and canonical URI, respectively.
    pub fn to_json(&self) -> serde_json::Result<String> {
        serde_json::to_string_pretty(self)
    }
}

/// The assets and runtime requirements of one logical package.
#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "manifest-json", derive(Serialize, Deserialize))]
pub struct PackageManifest {
    pub package_id: String,
    pub assets: Vec<AssetEntry>,
    /// Fret crates supplying controller tags used by this package's authored templates.
    pub required_kits: Vec<String>,
    pub l10n_uris: Vec<String>,
    /// Both standalone sprite images and atlas descriptors.
    pub sprite_uris: Vec<String>,
    /// Embedded cues and logical cue identifiers resolved by the host.
    pub cue_uris: Vec<String>,
}

/// A canonical URI and the fingerprint of its exact asset bytes.
#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "manifest-json", derive(Serialize, Deserialize))]
pub struct AssetEntry {
    pub uri: String,
    pub kind: AssetKind,
    /// Lowercase SHA-256 hex digest.
    pub content_hash: String,
    /// For built-in assets, the first eight SHA-256 bytes interpreted as a big-endian `u64`.
    /// Encoded as a decimal string in the manifest so all 64 bits survive a JSON round-trip.
    #[cfg_attr(feature = "manifest-json", serde(with = "decimal_u64"))]
    pub revision: u64,
    pub byte_len: usize,
}

#[cfg(feature = "manifest-json")]
mod decimal_u64 {
    use serde::{Deserialize, Deserializer, Serializer, de::Error};

    pub fn serialize<S: Serializer>(value: &u64, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_str(value)
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(deserializer: D) -> Result<u64, D::Error> {
        let text = String::deserialize(deserializer)?;
        let value: u64 = text.parse().map_err(D::Error::custom)?;
        if value.to_string() != text {
            return Err(D::Error::custom("expected canonical decimal revision"));
        }
        Ok(value)
    }
}

/// The format or role of an asset in a bundle.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "manifest-json", derive(Serialize, Deserialize))]
#[cfg_attr(feature = "manifest-json", serde(rename_all = "snake_case"))]
pub enum AssetKind {
    Blueprint,
    Localization,
    Sprite,
    Atlas,
    Cue,
    Other,
}

/// Serves the built-in `@fret_ui` packages from static embedded bytes.
#[derive(Debug)]
pub struct BuiltinAssetProvider {
    roots: &'static PackageRoots,
}

impl BuiltinAssetProvider {
    pub fn new() -> Self {
        static ROOTS: OnceLock<PackageRoots> = OnceLock::new();
        let roots = ROOTS.get_or_init(|| {
            let mut roots = PackageRoots::new();
            for package in PACKAGES {
                roots
                    .insert_library(package.id)
                    .expect("built-in library root");
            }
            roots
        });
        Self { roots }
    }

    /// Returns the shared manifest for this crate version.
    pub fn manifest(&self) -> &'static AssetBundleManifest {
        static MANIFEST: OnceLock<AssetBundleManifest> = OnceLock::new();
        MANIFEST.get_or_init(|| AssetBundleManifest {
            schema_version: 1,
            bundle_id: env!("CARGO_PKG_NAME").into(),
            version: env!("CARGO_PKG_VERSION").into(),
            packages: PACKAGES.iter().map(EmbeddedPackage::manifest).collect(),
        })
    }

    /// Returns canonical catalog sources in URI order from `@fret_ui/stories/src/`.
    /// The package index and underscore-prefixed support modules are excluded.
    pub fn story_sources(&self) -> impl Iterator<Item = (AssetUri, &'static str)> + use<> {
        let roots = self.roots;
        PACKAGES
            .iter()
            .find(|package| package.id == "@fret_ui/stories")
            .into_iter()
            .flat_map(|package| package.assets)
            .filter_map(move |asset| {
                let relative = asset.uri.strip_prefix("@fret_ui/stories/src/")?;
                let name = relative.rsplit('/').next()?;
                if name == "index.fret" || !name.ends_with(".fret") || name.starts_with('_') {
                    return None;
                }
                let uri = roots.resolve(asset.uri).expect("embedded asset URI");
                let source = std::str::from_utf8(asset.bytes).expect("embedded blueprint is UTF-8");
                Some((uri, source))
            })
    }
}

impl Default for BuiltinAssetProvider {
    fn default() -> Self {
        Self::new()
    }
}

impl AssetProvider for BuiltinAssetProvider {
    fn package_roots(&self) -> &PackageRoots {
        self.roots
    }

    fn fetch(&mut self, uri: &str) -> AssetStatus {
        let uri = match self.package_roots().resolve(uri) {
            Ok(uri) => uri,
            Err(error) => return AssetStatus::Error(error.to_string().into()),
        };
        lookup(&uri).map_or(AssetStatus::NotFound, |asset| AssetStatus::Ready {
            bytes: AssetBytes::Static(asset.bytes),
            rev: asset.revision,
        })
    }

    fn revision(&self, uri: &str) -> Option<u64> {
        let uri = self.package_roots().resolve(uri).ok()?;
        lookup(&uri).map(|asset| asset.revision)
    }
}

fn lookup(uri: &AssetUri) -> Option<&'static EmbeddedAsset> {
    let package_id = uri.package_id()?;
    let package = PACKAGES.iter().find(|package| package.id == package_id)?;
    let index = package
        .assets
        .binary_search_by_key(&uri.as_str(), |asset| asset.uri)
        .ok()?;
    Some(&package.assets[index])
}

struct EmbeddedAsset {
    uri: &'static str,
    kind: AssetKind,
    content_hash: &'static str,
    revision: u64,
    bytes: &'static [u8],
}

struct EmbeddedPackage {
    id: &'static str,
    required_kits: &'static [&'static str],
    host_cues: &'static [&'static str],
    assets: &'static [EmbeddedAsset],
}

impl EmbeddedPackage {
    fn manifest(&self) -> PackageManifest {
        let mut l10n_uris = Vec::new();
        let mut sprite_uris = Vec::new();
        let mut cue_uris = self.host_cues.to_vec();
        let assets = self
            .assets
            .iter()
            .map(|asset| {
                match asset.kind {
                    AssetKind::Localization => l10n_uris.push(asset.uri.into()),
                    AssetKind::Sprite | AssetKind::Atlas => sprite_uris.push(asset.uri.into()),
                    AssetKind::Cue => cue_uris.push(asset.uri),
                    _ => {}
                }
                AssetEntry {
                    uri: asset.uri.into(),
                    kind: asset.kind,
                    content_hash: asset.content_hash.into(),
                    revision: asset.revision,
                    byte_len: asset.bytes.len(),
                }
            })
            .collect();
        cue_uris.sort_unstable();
        cue_uris.dedup();
        PackageManifest {
            package_id: self.id.into(),
            assets,
            required_kits: self.required_kits.iter().map(|&name| name.into()).collect(),
            l10n_uris,
            sprite_uris,
            cue_uris: cue_uris.into_iter().map(Into::into).collect(),
        }
    }
}

static PAYLOAD: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/assets.bin"));

const fn asset_bytes(offset: usize, length: usize) -> &'static [u8] {
    PAYLOAD.split_at(offset).1.split_at(length).0
}

include!(concat!(env!("OUT_DIR"), "/assets.rs"));
