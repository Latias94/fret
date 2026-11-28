//! Host-side asset watching and atlas metadata loading.

mod atlas;
#[cfg(not(target_arch = "wasm32"))]
mod fs;

pub use atlas::{AtlasError, AtlasPage, AtlasSprite, ResourceMap};
#[cfg(not(target_arch = "wasm32"))]
pub use fs::{AssetChanges, FsAssetError, FsAssetProvider};
