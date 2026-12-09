//! Fret rendering, asset updates and reflected fields for a Bevy host sharing one wgpu device.

mod assets;
mod reflect;
mod render;

pub use assets::{BevyAssetProvider, BevyAssetUpdate};
/// Compatibility name for [`ExternalReflectAdapter`].
pub use reflect::ExternalReflectAdapter as BevyReflect;
pub use reflect::{ExternalReflectAdapter, ReflectAdapter};
pub use render::{BevyViewTarget, BevyViewport, FretBevyBridge};
