//! Zero-`unsafe`, zero-panic, zero-ambient-I/O verifier for Fret `.fretb` and `.fretpak` ABI v1 containers.
#![forbid(unsafe_code)]
#![warn(missing_debug_implementations)]
#![deny(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing
)]

pub mod admission;
pub mod blake3;
mod choreography;
pub mod container;
pub mod error;
pub mod expr_dag;
pub mod host_bus;
pub mod ink_and_text;
pub mod schema;
pub mod type_table;

pub use admission::*;
pub use blake3::*;
pub use choreography::resolve_choreography;
pub use container::*;
pub use error::*;
pub use expr_dag::*;
pub use host_bus::*;
pub use ink_and_text::*;
pub use schema::*;
pub use type_table::*;
