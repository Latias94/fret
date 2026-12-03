//! Docking graph and presentation protocol shared with embedded hosts.

pub use fret_dock::*;

#[cfg(not(target_arch = "wasm32"))]
macro_rules! records {
    ($($item:item)*) => { $($item)* };
}

#[cfg(not(target_arch = "wasm32"))]
macro_rules! accessors {
    ($($(#[$attr:meta])* $vis:vis fn $name:ident($($arg:tt)*) -> $ret:ty = $body:expr;)*) => {
        $($(#[$attr])* $vis fn $name($($arg)*) -> $ret { $body })*
    };
}

#[cfg(not(target_arch = "wasm32"))]
pub(crate) use {accessors, records};
