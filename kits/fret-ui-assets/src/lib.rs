//! Embedded `.fret` packages for App, Studio, catalog stories, and shared assets.

use std::sync::OnceLock;

use fret_data::asset::{AssetBytes, AssetProvider, AssetStatus, AssetUri, PackageRoots};
use serde::{Deserialize, Serialize};

/// Versioned catalog for a set of packages distributed together.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AssetBundleManifest {
    pub schema_version: u32,
    pub bundle_id: String,
    pub version: String,
    pub packages: Vec<PackageManifest>,
}

impl AssetBundleManifest {
    /// Serializes the manifest in field and list order. Built-in packages and entries
    /// are sorted by package ID and canonical URI, respectively.
    pub fn to_json(&self) -> serde_json::Result<String> {
        serde_json::to_string_pretty(self)
    }
}

/// The assets and runtime requirements of one logical package.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PackageManifest {
    pub package_id: String,
    pub assets: Vec<AssetEntry>,
    /// External widget kits needed by this package's authored templates.
    pub required_kits: Vec<String>,
    pub l10n_uris: Vec<String>,
    /// Both standalone sprite images and atlas descriptors.
    pub sprite_uris: Vec<String>,
    /// Embedded cues and logical cue identifiers resolved by the host.
    pub cue_uris: Vec<String>,
}

/// A canonical URI and the fingerprint of its exact asset bytes.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AssetEntry {
    pub uri: String,
    pub kind: AssetKind,
    /// Lowercase SHA-256 hex digest.
    pub content_hash: String,
    /// For built-in assets, the first eight SHA-256 bytes interpreted as a big-endian `u64`.
    /// Encoded as a decimal string in the manifest so all 64 bits survive a JSON round-trip.
    #[serde(with = "decimal_u64")]
    pub revision: u64,
    pub byte_len: usize,
}

mod decimal_u64 {
    use serde::{Deserialize, Deserializer, Serializer, de::Error};

    pub fn serialize<S: Serializer>(value: &u64, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_str(value)
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(deserializer: D) -> Result<u64, D::Error> {
        #[derive(Deserialize)]
        #[serde(untagged)]
        enum Revision {
            Decimal(String),
            Legacy(u64),
        }

        match Revision::deserialize(deserializer)? {
            Revision::Decimal(value) => value.parse().map_err(D::Error::custom),
            Revision::Legacy(value) => Ok(value),
        }
    }
}

/// The format or role of an asset in a bundle.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AssetKind {
    Blueprint,
    Localization,
    Sprite,
    Atlas,
    Cue,
    Other,
}

/// Serves the built-in `@fret-ui` packages from static embedded bytes.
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
                roots.insert(package.id).expect("built-in package root");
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

    /// Returns canonical catalog sources in URI order from `@fret-ui/stories`.
    /// Story candidates live directly under `app/` or `studio/`. Underscore-prefixed
    /// files are support modules. Metadata validation belongs to the catalog consumer.
    pub fn story_sources(&self) -> impl Iterator<Item = (AssetUri, &'static str)> + use<> {
        let roots = self.roots;
        PACKAGES
            .iter()
            .find(|package| package.id == "@fret-ui/stories")
            .into_iter()
            .flat_map(|package| package.assets)
            .filter_map(move |asset| {
                let (directory, name) = asset.uri.rsplit_once('/')?;
                if directory == "@fret-ui/stories"
                    || !name.ends_with(".fret")
                    || name.starts_with('_')
                {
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
