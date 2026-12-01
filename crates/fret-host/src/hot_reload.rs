//! Host-side asset watching and filesystem package mounts.

#[cfg(not(target_arch = "wasm32"))]
mod fs;

pub use fret_data::atlas::{AtlasError, AtlasPage, AtlasSprite, ResourceMap};
#[cfg(not(target_arch = "wasm32"))]
pub use fs::{AssetChanges, FsAssetError, FsAssetProvider};
