//! Provider-driven reloads for mounted blueprints.

mod banner;

use std::collections::BTreeSet;

use crate::{
    BlueprintError, DataStore, Diagnostic, SourceStore, UiBlueprint,
    asset::{
        AssetLoaderConfig, AssetProvider, AssetStatus, AssetUri, LoadOutcome, LoadProvenance,
        PackageRoots,
    },
    patch::{MountedBlueprint, patch_blueprint},
};
use fret_core::{NodeId, TreeError, UiTree};
use thiserror::Error;

use banner::ErrorBanner;

/// Reload state for an existing mounted blueprint.
///
/// When a provider reports a changed URI, check [`Self::watches`] and call [`Self::reload`]
/// before the surface's next layout and paint. The banner is drawn through the surface's regular
/// layer stack, including when the application uses its own window or frame loop.
#[derive(Debug)]
pub struct LiveBlueprint {
    root: AssetUri,
    mounted: BTreeSet<AssetUri>,
    candidate: BTreeSet<AssetUri>,
    load_config: LoadProvenance,
    sources: SourceStore,
    banner: ErrorBanner,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
/// Outcome of an attempted update to a live blueprint.
pub enum ReloadOutcome {
    /// A newer revision was applied to the retained mount.
    Applied,
    /// One or more dependencies are still pending.
    Pending,
}

#[derive(Debug, Error)]
/// A live blueprint could not be reloaded.
pub enum ReloadError {
    #[error(transparent)]
    /// Source loading, linking, or validation failed.
    Blueprint(#[from] BlueprintError),
    #[error(transparent)]
    /// Reconciliation could not update the retained tree.
    Tree(#[from] TreeError),
}

impl LiveBlueprint {
    /// Watches a loaded blueprint using its original source options and policy.
    pub fn new(root: AssetUri, blueprint: &UiBlueprint) -> Self {
        Self {
            root,
            mounted: blueprint
                .dependencies
                .iter()
                .map(|dep| dep.uri.clone())
                .collect(),
            candidate: BTreeSet::new(),
            load_config: blueprint.load_config.as_ref().clone(),
            sources: SourceStore::default(),
            banner: ErrorBanner::default(),
        }
    }

    /// Supplies source options for future reloads. The initial and current mount policies
    /// both continue to constrain source reads and parsing.
    pub fn with_load_config(mut self, config: AssetLoaderConfig) -> Self {
        self.load_config.config = config;
        self
    }

    /// Reports whether a revision change at this URI can affect the live blueprint.
    pub fn watches(&self, uri: &AssetUri) -> bool {
        &self.root == uri || self.mounted.contains(uri) || self.candidate.contains(uri)
    }

    /// Includes attempted imports from failed or pending loads so a save there can trigger a retry.
    /// With a shared provider, retain the union of all consumers' watched URIs.
    pub fn watched_uris(&self) -> impl Iterator<Item = &AssetUri> {
        std::iter::once(&self.root).chain(
            self.mounted
                .union(&self.candidate)
                .filter(|uri| *uri != &self.root),
        )
    }

    /// The first source diagnostic currently presented by the banner.
    pub fn banner_diagnostic(&self) -> Option<&Diagnostic> {
        self.banner.diagnostic()
    }

    /// Reloads the existing mount in place. `surface` is the root passed to frame extraction.
    /// Source errors publish a passive banner and leave the mount and its editing state intact.
    /// An applied save clears the banner. Pending assets keep the current banner visible.
    /// An applied reload leaves tracked mount deltas queued for the next surface flush.
    pub fn reload(
        &mut self,
        provider: &mut dyn AssetProvider,
        tree: &mut UiTree,
        surface: NodeId,
        store: &mut DataStore,
        mounted: &mut MountedBlueprint,
    ) -> Result<ReloadOutcome, ReloadError> {
        self.reload_with(provider, tree, surface, store, mounted, patch_blueprint)
    }

    /// Loads a candidate and invokes the caller's publication entry point.
    /// A failed publication keeps the previous dependency set active and reports its diagnostic.
    pub fn reload_with(
        &mut self,
        provider: &mut dyn AssetProvider,
        tree: &mut UiTree,
        surface: NodeId,
        store: &mut DataStore,
        mounted: &mut MountedBlueprint,
        publish: impl FnOnce(
            &mut UiTree,
            &mut DataStore,
            &mut MountedBlueprint,
            UiBlueprint,
        ) -> Result<(), BlueprintError>,
    ) -> Result<ReloadOutcome, ReloadError> {
        mounted.retire_if_lost(tree, store);
        if mounted.tree_id() != tree.id() || tree.kind(surface).is_none() {
            return Err(TreeError::MissingNode.into());
        }
        self.candidate.clear();
        let mut attempt = WatchAttempt {
            provider,
            uris: &mut self.candidate,
        };
        let loaded = self.load_config.load(
            &mut attempt,
            &self.root,
            &mut self.sources,
            mounted.sandbox_policy(),
        );
        let result = loaded.and_then(|outcome| match outcome {
            LoadOutcome::Ready(blueprint) => {
                publish(tree, store, mounted, blueprint)?;
                Ok(ReloadOutcome::Applied)
            }
            LoadOutcome::Pending { .. } => Ok(ReloadOutcome::Pending),
        });
        match result {
            Ok(ReloadOutcome::Applied) => {
                self.mounted = std::mem::take(&mut self.candidate);
                self.clear_banner(tree);
                Ok(ReloadOutcome::Applied)
            }
            Ok(ReloadOutcome::Pending) => Ok(ReloadOutcome::Pending),
            Err(error) => {
                self.banner.publish(tree, surface, &error)?;
                Err(error.into())
            }
        }
    }

    /// Removes the banner when the caller stops live reloading or retires the mount.
    pub fn clear_banner(&mut self, tree: &mut UiTree) {
        self.banner.clear(tree);
    }
}

struct WatchAttempt<'a> {
    provider: &'a mut dyn AssetProvider,
    uris: &'a mut BTreeSet<AssetUri>,
}

impl AssetProvider for WatchAttempt<'_> {
    fn package_roots(&self) -> &PackageRoots {
        self.provider.package_roots()
    }

    fn supports_scheme(&self, scheme: &str) -> bool {
        self.provider.supports_scheme(scheme)
    }

    fn fetch(&mut self, uri: &str) -> AssetStatus {
        if let Ok(uri) = self.package_roots().resolve(uri) {
            self.uris.insert(uri);
        }
        self.provider.fetch(uri)
    }

    fn revision(&self, uri: &str) -> Option<u64> {
        self.provider.revision(uri)
    }
}
