//! Backend-neutral rendering contracts for Fret.
//!
//! `fret-render` carries zero `wgpu`, `winit`, or OS dependencies.
//! All commands use surface-local logical coordinates (`+x` right, `+y` down).

pub mod draw_list;
pub mod surface;
pub mod types;

pub use draw_list::{DrawCmd, DrawList, next_font_namespace};
pub use surface::UiSurface;
pub use types::{
    AlphaMode, Color, ColorTransfer, Corners, GlyphKey, MaterialId, NineSliceInsets,
    PositionedGlyph, Rect, TextureId, UvRect,
};
