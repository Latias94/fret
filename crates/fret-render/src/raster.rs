//! Shared glyph and SVG icon rasterization for rendering backends.

mod glyph;
mod icon;
mod svg;

pub use glyph::{
    GlyphPlacement, GlyphRaster, GlyphVariant, MAX_GLYPH_Q4, MAX_MASK_EXTENT, fit_image,
    glyph_image_bounds, glyph_render, premultiply_color_image,
};
pub use icon::{IconRasterSize, IconRasterizer};
