//! Native filesystem assets and provider-driven blueprint reloads.

#[cfg(all(feature = "hot-reload", not(target_arch = "wasm32")))]
mod fs;

pub use fret_data::atlas::{AtlasError, AtlasPage, AtlasSprite, ResourceMap};
pub use fret_data::hot_reload::{LiveBlueprint, ReloadError, ReloadOutcome};
#[cfg(all(feature = "hot-reload", not(target_arch = "wasm32")))]
pub use fs::{AssetChanges, FsAssetError, FsAssetProvider, UnmappedPackagePolicy};
