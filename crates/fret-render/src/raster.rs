//! Shared glyph and SVG icon rasterization for rendering backends.

mod glyph;
mod hinting;
mod icon;
mod scaler;
mod svg;

pub use glyph::{
    GlyphPlacement, GlyphRaster, GlyphVariant, MAX_GLYPH_Q4, MAX_MASK_EXTENT, fit_image,
    premultiply_color_image,
};
pub use icon::{IconRasterSize, IconRasterizer};
pub use scaler::{GlyphBitmap, GlyphRasterizer, ScaledGlyph};
