//! Backend-neutral rendering contracts for Fret.
//!
//! `fret-render` carries zero `wgpu`, `winit`, or OS dependencies.
//! All commands use surface-local logical coordinates (`+x` right, `+y` down).

mod batching;
pub mod draw_list;
mod font;
pub mod surface;
pub mod types;

pub use batching::{BatchBreakCounts, BatchBreakReason};
pub use draw_list::{DrawCmd, DrawList, DrawListCacheKey, FontScope, next_font_namespace};
pub use font::{FontResolver, FontSource, font_resolver};
pub use surface::UiSurface;
pub use types::{
    Affine2d, AlphaMode, Color, ColorTransfer, Corners, GlyphKey, MaterialId, NineSliceInsets,
    PositionedGlyph, Rect, TextureId, UvRect,
};
