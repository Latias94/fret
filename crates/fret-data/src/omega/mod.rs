//! Verified Route Ω ABI v1 loading and retained, hostless mounting.

mod bundle;
pub(crate) mod mount;
mod vm;

pub use bundle::{OmegaArchive, OmegaBundle, OmegaLoadError};
pub(crate) use mount::ExternType;
pub use mount::{MountedOmegaBundle, OmegaModMount, OmegaMountOptions};
