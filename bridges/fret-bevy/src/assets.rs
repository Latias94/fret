use std::collections::HashMap;

use fret_data::asset::{
    AssetBytes, AssetProvider, AssetStatus, AssetUri, InvalidAssetUri, MemoryAssetProvider,
    PackageRoots,
};

/// A snapshot update for one canonical Fret URI from the host's asset loader.
#[derive(Debug, Clone)]
#[non_exhaustive]
pub enum BevyAssetUpdate {
    /// The host is waiting for bytes to arrive.
    Pending,
    /// Current immutable bytes, typically shared with the host asset.
    Ready(AssetBytes),
    /// The current request failed.
    Failed(String),
    /// The asset was removed from the host's catalog.
    Removed,
}

/// Exposes Bevy asset snapshots to a Fret loader as a synchronous, revisioned catalog.
/// The host maps its asset IDs to Fret URIs and publishes events for the current request.
#[derive(Debug, Default)]
pub struct BevyAssetProvider {
    ready: MemoryAssetProvider,
    unavailable: HashMap<AssetUri, AssetStatus>,
}

impl BevyAssetProvider {
    /// Uses the given package roots for asset names and package imports.
    pub fn new(roots: PackageRoots) -> Self {
        Self {
            ready: MemoryAssetProvider::new(roots),
            ..Self::default()
        }
    }

    /// Publishes a host update and returns its canonical URI for dependency watching.
    /// Repeating a ready update with identical bytes preserves its revision.
    pub fn publish(
        &mut self,
        uri: &str,
        update: BevyAssetUpdate,
    ) -> Result<AssetUri, InvalidAssetUri> {
        let uri = self.ready.package_roots().resolve(uri)?;
        let status = match update {
            BevyAssetUpdate::Pending => Some(AssetStatus::Pending),
            BevyAssetUpdate::Failed(reason) => Some(AssetStatus::Error(reason.into())),
            BevyAssetUpdate::Ready(bytes) => {
                self.ready.insert(uri.as_str(), bytes)?;
                None
            }
            BevyAssetUpdate::Removed => {
                self.ready.remove(uri.as_str())?;
                None
            }
        };
        if let Some(status) = status {
            self.ready.remove(uri.as_str())?;
            self.unavailable.insert(uri.clone(), status);
        } else {
            self.unavailable.remove(&uri);
        }
        Ok(uri)
    }
}

impl AssetProvider for BevyAssetProvider {
    fn package_roots(&self) -> &PackageRoots {
        self.ready.package_roots()
    }

    fn supports_scheme(&self, scheme: &str) -> bool {
        self.ready.supports_scheme(scheme)
    }

    fn companion_palette_candidates(&self, package: &str) -> Vec<AssetUri> {
        self.ready.companion_palette_candidates(package)
    }

    fn fetch(&mut self, uri: &str) -> AssetStatus {
        match self.ready.fetch(uri) {
            AssetStatus::NotFound if !self.unavailable.is_empty() => self
                .ready
                .package_roots()
                .resolve(uri)
                .ok()
                .and_then(|uri| self.unavailable.get(&uri).cloned())
                .unwrap_or(AssetStatus::NotFound),
            status => status,
        }
    }

    fn revision(&self, uri: &str) -> Option<u64> {
        self.ready.revision(uri)
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::*;

    #[test]
    fn asset_events_keep_shared_bytes_and_monotonic_ready_revisions() {
        let mut roots = PackageRoots::new();
        roots.insert("@test/panel").unwrap();
        let mut provider = BevyAssetProvider::new(roots);
        let path = "@test/panel/ui/main.fret";
        let bytes: Arc<[u8]> = Arc::from(&b"revision one"[..]);
        let uri = provider.publish(path, BevyAssetUpdate::Pending).unwrap();
        assert_eq!(uri.package_id(), Some("@test/panel"));
        assert!(matches!(provider.fetch(path), AssetStatus::Pending));
        assert_eq!(provider.revision(path), None);

        provider
            .publish(
                path,
                BevyAssetUpdate::Ready(AssetBytes::Shared(bytes.clone())),
            )
            .unwrap();
        let AssetStatus::Ready {
            bytes: AssetBytes::Shared(fetched),
            rev,
        } = provider.fetch(path)
        else {
            panic!("ready bytes must be shared");
        };
        assert!(Arc::ptr_eq(&bytes, &fetched));
        provider.release(&uri);
        provider
            .publish(
                path,
                BevyAssetUpdate::Ready(AssetBytes::Static(b"revision one")),
            )
            .unwrap();
        assert_eq!(provider.revision(path), Some(rev));
        assert!(
            provider
                .publish("../escape.fret", BevyAssetUpdate::Removed)
                .is_err()
        );

        provider
            .publish(path, BevyAssetUpdate::Failed("load failed".into()))
            .unwrap();
        assert!(
            matches!(provider.fetch(path), AssetStatus::Error(reason) if reason == "load failed")
        );
        assert_eq!(provider.revision(path), None);
        provider.publish(path, BevyAssetUpdate::Removed).unwrap();
        assert!(matches!(provider.fetch(path), AssetStatus::NotFound));
        provider
            .publish(
                path,
                BevyAssetUpdate::Ready(AssetBytes::Static(b"revision two")),
            )
            .unwrap();
        assert!(provider.revision(path).unwrap() > rev);
        assert_eq!(fetched.as_ref(), b"revision one");
    }
}
