//! Shared glyph and SVG icon rasterization for rendering backends.

mod glyph;
mod hinting;
mod icon;
mod scaler;
mod svg;

pub use glyph::{
    GlyphPlacement, GlyphRaster, GlyphVariant, MAX_MASK_EXTENT, fit_image, premultiply_color_image,
};
pub use icon::{IconRasterSize, IconRasterizer};
pub use scaler::{GlyphBitmap, GlyphRasterizer, ScaledGlyph};

#[doc(hidden)]
mod public_boundary_contracts {
    //! Glyph placement applies the nominal size limit when choosing the raster variant.
    //!
    //! ```compile_fail,E0432
    //! use fret_render::raster::MAX_GLYPH_Q4;
    //! ```
}
