use std::collections::BTreeMap;

use fret_data::asset::{AssetBytes, AssetProvider, AssetStatus, PackageRoots};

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

    fn release(&mut self, uri: &fret_data::asset::AssetUri) {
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
