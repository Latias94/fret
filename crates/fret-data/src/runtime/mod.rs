//! Verified ABI v1 bundles and retained, hostless mounting.

mod bundle;
pub(crate) mod mount;
mod vm;

pub use bundle::{BundleError, FretBundle, ModArchive};
pub(crate) use mount::ExternType;
pub use mount::{BundleMaterialBinding, BundleMountOptions, ModMount, MountedBundle};
