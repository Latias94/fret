//! Docking graph and presentation protocol shared with embedded hosts.

pub use fret_dock::*;

macro_rules! records {
    ($($item:item)*) => { $($item)* };
}

macro_rules! accessors {
    ($($(#[$attr:meta])* $vis:vis fn $name:ident($($arg:tt)*) -> $ret:ty = $body:expr;)*) => {
        $($(#[$attr])* $vis fn $name($($arg)*) -> $ret { $body })*
    };
}

pub(crate) use {accessors, records};
