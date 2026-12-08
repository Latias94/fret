//! Shared Fret session driving and presentation for caller-owned surfaces.

#![forbid(unsafe_code)]

pub mod driver_core;
pub mod surface;

pub use driver_core::{
    BlackboxFrame, DriverClockSample, HostSessionDriver, PlatformEffect, PlatformEffects,
    PresentGear,
};

/// A retained application UI surface.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct SurfaceId(pub u64);

impl SurfaceId {
    pub const ROOT: Self = Self(1);
}

/// An independent native window lifetime.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct HostWindowId(pub u64);

impl HostWindowId {
    pub const PRIMARY: Self = Self(1);
}
