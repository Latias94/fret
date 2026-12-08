use std::collections::BTreeMap;

use fret_data::asset::{AssetBytes, AssetProvider, AssetStatus, AssetUri, PackageRoots};

use crate::Source;

/// An unsaved source layer over a caller-owned asset provider.
pub struct SourceOverlay<'a> {
    pub provider: &'a mut dyn AssetProvider,
    pub sources: &'a BTreeMap<String, Source>,
}

impl std::fmt::Debug for SourceOverlay<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SourceOverlay")
            .field("uris", &self.sources.keys())
            .finish_non_exhaustive()
    }
}

impl AssetProvider for SourceOverlay<'_> {
    fn package_roots(&self) -> &PackageRoots {
        self.provider.package_roots()
    }

    fn supports_scheme(&self, scheme: &str) -> bool {
        self.provider.supports_scheme(scheme)
    }

    fn companion_palette_candidates(&self, package: &str) -> Vec<AssetUri> {
        let mut candidates = self.provider.companion_palette_candidates(package);
        candidates.extend(
            self.sources
                .keys()
                .filter_map(|uri| self.package_roots().resolve(uri).ok())
                .filter(|uri| uri.companion_palette_directory_scope() == Some(package)),
        );
        candidates
    }

    fn fetch(&mut self, uri: &str) -> AssetStatus {
        if let Some(source) = self.sources.get(uri) {
            AssetStatus::Ready {
                bytes: AssetBytes::Shared(source.text().as_bytes().into()),
                rev: revision(source),
            }
        } else {
            self.provider.fetch(uri)
        }
    }

    fn release(&mut self, uri: &AssetUri) {
        if !self.sources.contains_key(uri.as_str()) {
            self.provider.release(uri);
        }
    }

    fn revision(&self, uri: &str) -> Option<u64> {
        self.sources.get(uri).map_or_else(
            || self.provider.revision(uri),
            |source| Some(revision(source)),
        )
    }
}

fn revision(source: &Source) -> u64 {
    u64::from_str_radix(&source.version()[..16], 16).expect("a Source version is lowercase SHA-256")
}

pub(crate) struct ProjectionOverlay<'a, 'provider> {
    pub roots: PackageRoots,
    pub package: &'a str,
    pub files: &'a BTreeMap<String, Vec<u8>>,
    pub fallback: Option<&'provider mut dyn AssetProvider>,
}

impl ProjectionOverlay<'_, '_> {
    fn relative<'a>(&self, uri: &'a str) -> Option<&'a str> {
        uri.strip_prefix(self.package)?.strip_prefix('/')
    }
}

impl AssetProvider for ProjectionOverlay<'_, '_> {
    fn package_roots(&self) -> &PackageRoots {
        &self.roots
    }

    fn supports_scheme(&self, scheme: &str) -> bool {
        self.fallback
            .as_deref()
            .is_some_and(|provider| provider.supports_scheme(scheme))
    }

    fn companion_palette_candidates(&self, package: &str) -> Vec<AssetUri> {
        if package == self.package {
            self.files
                .keys()
                .filter_map(|path| self.roots.resolve(&format!("{package}/{path}")).ok())
                .filter(|uri| uri.companion_palette_directory_scope() == Some(package))
                .collect()
        } else {
            self.fallback.as_deref().map_or_else(Vec::new, |provider| {
                provider.companion_palette_candidates(package)
            })
        }
    }

    fn fetch(&mut self, uri: &str) -> AssetStatus {
        if let Some(path) = self.relative(uri) {
            return self.files.get(path).map_or(AssetStatus::NotFound, |bytes| {
                AssetStatus::Ready {
                    bytes: AssetBytes::Shared(bytes.as_slice().into()),
                    rev: projection_revision(bytes),
                }
            });
        }
        self.fallback
            .as_deref_mut()
            .map_or(AssetStatus::NotFound, |provider| provider.fetch(uri))
    }

    fn release(&mut self, uri: &AssetUri) {
        if self.relative(uri.as_str()).is_none()
            && let Some(provider) = self.fallback.as_deref_mut()
        {
            provider.release(uri);
        }
    }

    fn revision(&self, uri: &str) -> Option<u64> {
        if let Some(path) = self.relative(uri) {
            return self.files.get(path).map(|bytes| projection_revision(bytes));
        }
        self.fallback.as_deref()?.revision(uri)
    }
}

fn projection_revision(bytes: &[u8]) -> u64 {
    use sha2::{Digest, Sha256};

    let digest = Sha256::digest(bytes);
    u64::from_be_bytes(digest[..8].try_into().expect("SHA-256 has 32 bytes"))
}
