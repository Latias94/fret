use std::cell::Cell;

use rustc_hash::FxHashMap;

use super::{AssetBytes, AssetProvider, AssetStatus, AssetUri, InvalidAssetUri};
use super::{PackageRootError, PackageRoots};

/// An in-memory asset catalog. Releasing a consumer leaves the catalog entry available.
#[derive(Debug, Default)]
pub struct MemoryAssetProvider {
    roots: PackageRoots,
    assets: FxHashMap<AssetUri, (AssetBytes, u64)>,
    revision: u64,
}

impl MemoryAssetProvider {
    /// Creates an empty in-memory provider with the given package roots.
    pub fn new(roots: PackageRoots) -> Self {
        Self {
            roots,
            ..Self::default()
        }
    }

    /// Inserts immutable bytes and returns their revision. Identical bytes keep their revision.
    pub fn insert(&mut self, uri: &str, bytes: AssetBytes) -> Result<u64, InvalidAssetUri> {
        let uri = self.roots.resolve(uri)?;
        if let Some((existing, revision)) = self.assets.get(&uri)
            && existing.as_ref() == bytes.as_ref()
        {
            return Ok(*revision);
        }
        self.revision += 1;
        self.assets.insert(uri, (bytes, self.revision));
        Ok(self.revision)
    }

    /// Removes the normalized URI and reports whether the provider held it.
    pub fn remove(&mut self, uri: &str) -> Result<bool, InvalidAssetUri> {
        Ok(self.assets.remove(&self.roots.resolve(uri)?).is_some())
    }

    #[cfg(feature = "atlas")]
    pub(crate) fn publish_verified_patch<'uri>(
        &mut self,
        changed: Vec<(AssetUri, AssetBytes)>,
        removed: impl Iterator<Item = &'uri AssetUri>,
    ) -> Option<()> {
        let revision = self.revision.checked_add(changed.len() as u64)?;
        for ((uri, bytes), previous) in changed.into_iter().zip(self.revision..revision) {
            self.assets.insert(uri, (bytes, previous + 1));
        }
        for uri in removed {
            self.assets.remove(uri);
        }
        self.revision = revision;
        Some(())
    }
}

impl AssetProvider for MemoryAssetProvider {
    fn package_roots(&self) -> &PackageRoots {
        &self.roots
    }

    fn supports_scheme(&self, _scheme: &str) -> bool {
        true
    }

    fn companion_palette_candidates(&self, package: &str) -> Vec<AssetUri> {
        self.assets
            .keys()
            .filter(|uri| {
                uri.package_id() == Some(package)
                    && uri.companion_palette_directory_scope() == Some(package)
            })
            .cloned()
            .collect()
    }

    fn fetch(&mut self, uri: &str) -> AssetStatus {
        match self.roots.resolve(uri) {
            Ok(uri) => match self.assets.get(&uri) {
                Some((bytes, rev)) => AssetStatus::Ready {
                    bytes: bytes.clone(),
                    rev: *rev,
                },
                None => AssetStatus::NotFound,
            },
            Err(error) => AssetStatus::Error(error.to_string().into()),
        }
    }

    fn revision(&self, uri: &str) -> Option<u64> {
        self.assets
            .get(&self.roots.resolve(uri).ok()?)
            .map(|(_, revision)| *revision)
    }
}

/// An ordered pair of asset providers. Compose pairs to add further layers.
///
/// The first compatible layer that supplies an asset, a pending read, or an error owns
/// the URI until release. Pending reads and errors propagate so callers can keep their
/// last applied result while retrying that layer. Readers retain ownership of ready bytes.
#[derive(Debug)]
pub struct CompositeAssetProvider<A, B> {
    primary: A,
    fallback: B,
    roots: PackageRoots,
    routes: FxHashMap<AssetUri, Route>,
    revision: Cell<u64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Layer {
    Primary,
    Fallback,
}

#[derive(Debug, Default)]
struct Misses {
    primary: bool,
    fallback: bool,
}

#[derive(Debug)]
enum Route {
    Owned(Owner),
    Missing(Misses),
}

#[derive(Debug)]
struct Owner {
    layer: Layer,
    revision: Cell<Option<(u64, u64)>>,
}

impl Owner {
    fn project(&self, source: u64, watermark: &Cell<u64>) -> u64 {
        if let Some((previous, published)) = self.revision.get()
            && previous == source
        {
            return published;
        }
        let published = watermark.get() + 1;
        watermark.set(published);
        self.revision.set(Some((source, published)));
        published
    }

    fn publish(&self, status: AssetStatus, watermark: &Cell<u64>) -> AssetStatus {
        match status {
            AssetStatus::Ready { bytes, rev } => AssetStatus::Ready {
                bytes,
                rev: self.project(rev, watermark),
            },
            other => other,
        }
    }
}

impl<A: AssetProvider, B: AssetProvider> CompositeAssetProvider<A, B> {
    /// Combines providers whose package roots are configured before composition.
    /// The same package may be supplied by both layers.
    pub fn new(primary: A, fallback: B) -> Result<Self, PackageRootError> {
        let mut roots = primary.package_roots().clone();
        let fallback_roots = fallback.package_roots();
        for package in fallback_roots.iter() {
            if fallback_roots.is_library(package) {
                roots.insert_library(package)?;
            } else {
                roots.insert(package)?;
            }
        }
        Ok(Self {
            primary,
            fallback,
            roots,
            routes: FxHashMap::default(),
            revision: Cell::new(0),
        })
    }

    /// Returns mutable access to the provider consulted first.
    pub fn primary_mut(&mut self) -> &mut A {
        &mut self.primary
    }

    /// Returns mutable access to the provider consulted after a primary miss.
    pub fn fallback_mut(&mut self) -> &mut B {
        &mut self.fallback
    }

    fn search(&mut self, uri: AssetUri) -> AssetStatus {
        let prior_fallback_miss = matches!(
            self.routes.get(&uri),
            Some(Route::Missing(misses)) if misses.fallback
        );
        let mut misses = Misses::default();
        let candidate = [
            (Layer::Primary, &mut self.primary as &mut dyn AssetProvider),
            (
                Layer::Fallback,
                &mut self.fallback as &mut dyn AssetProvider,
            ),
        ]
        .into_iter()
        .find_map(|(layer, provider)| {
            if !compatible(provider, &self.roots, &uri) {
                return None;
            }
            let status = provider.fetch(uri.as_str());
            if matches!(status, AssetStatus::NotFound) {
                match layer {
                    Layer::Primary => misses.primary = true,
                    Layer::Fallback => misses.fallback = true,
                }
                None
            } else {
                Some((layer, status))
            }
        });
        let Some((layer, status)) = candidate else {
            self.routes.insert(uri, Route::Missing(misses));
            return AssetStatus::NotFound;
        };
        if layer == Layer::Fallback && misses.primary {
            self.primary.release(&uri);
        }
        if layer == Layer::Primary && prior_fallback_miss {
            self.fallback.release(&uri);
        }
        let owner = Owner {
            layer,
            revision: Cell::new(None),
        };
        let status = owner.publish(status, &self.revision);
        self.routes.insert(uri, Route::Owned(owner));
        status
    }
}

fn compatible(provider: &dyn AssetProvider, roots: &PackageRoots, uri: &AssetUri) -> bool {
    if let Some(package) = uri.package_id()
        && roots.contains(package)
        && !provider.package_roots().contains(package)
    {
        return false;
    }
    uri.scheme()
        .is_none_or(|scheme| provider.supports_scheme(scheme))
        && provider
            .package_roots()
            .canonicalize(uri)
            .is_ok_and(|candidate| candidate == *uri)
}

impl<A: AssetProvider, B: AssetProvider> AssetProvider for CompositeAssetProvider<A, B> {
    fn package_roots(&self) -> &PackageRoots {
        &self.roots
    }

    fn supports_scheme(&self, scheme: &str) -> bool {
        self.primary.supports_scheme(scheme) || self.fallback.supports_scheme(scheme)
    }

    fn companion_palette_candidates(&self, package: &str) -> Vec<AssetUri> {
        let mut candidates = self.primary.companion_palette_candidates(package);
        candidates.extend(self.fallback.companion_palette_candidates(package));
        candidates
    }

    fn fetch(&mut self, uri: &str) -> AssetStatus {
        let uri = match self.roots.resolve(uri) {
            Ok(uri) => uri,
            Err(error) => return AssetStatus::Error(error.to_string().into()),
        };
        let Some(Route::Owned(owner)) = self.routes.get(&uri) else {
            return self.search(uri);
        };
        let provider: &mut dyn AssetProvider = match owner.layer {
            Layer::Primary => &mut self.primary,
            Layer::Fallback => &mut self.fallback,
        };
        if !compatible(provider, &self.roots, &uri) {
            return AssetStatus::Error("asset owner's scheme or package support changed".into());
        }
        owner.publish(provider.fetch(uri.as_str()), &self.revision)
    }

    fn revision(&self, uri: &str) -> Option<u64> {
        let uri = self.roots.resolve(uri).ok()?;
        let Route::Owned(owner) = self.routes.get(&uri)? else {
            return None;
        };
        let provider: &dyn AssetProvider = match owner.layer {
            Layer::Primary => &self.primary,
            Layer::Fallback => &self.fallback,
        };
        compatible(provider, &self.roots, &uri)
            .then(|| provider.revision(uri.as_str()))
            .flatten()
            .map(|rev| owner.project(rev, &self.revision))
    }

    fn release(&mut self, uri: &AssetUri) {
        let Ok(uri) = self.roots.canonicalize(uri) else {
            return;
        };
        match self.routes.remove(&uri) {
            Some(Route::Owned(Owner { layer, .. })) => match layer {
                Layer::Primary => self.primary.release(&uri),
                Layer::Fallback => self.fallback.release(&uri),
            },
            Some(Route::Missing(misses)) => {
                if misses.primary {
                    self.primary.release(&uri);
                }
                if misses.fallback {
                    self.fallback.release(&uri);
                }
            }
            None => {}
        }
    }
}
