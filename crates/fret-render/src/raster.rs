//! Shared glyph and SVG icon rasterization for rendering backends.

mod bitmap;
mod colr;
mod glyph;
mod hinting;
mod icon;
mod image;
mod outline;
mod scaler;
mod svg;

pub use glyph::{GlyphPlacement, GlyphRaster, GlyphVariant, MAX_MASK_EXTENT};
pub use icon::{IconRasterSize, IconRasterizer};
pub use image::{RasterContent, RasterImage, RasterPlacement, fit_image};
pub use scaler::{GlyphBitmap, GlyphRasterizer, ScaledGlyph};

// Maximum working extent before fitting the image to its destination page.
const MAX_RASTER_EXTENT: u32 = 2048;

#[doc(hidden)]
mod public_boundary_contracts {
    //! Glyph placement applies the nominal size limit when choosing the raster variant.
    //!
    //! ```compile_fail,E0432
    //! use fret_render::raster::MAX_GLYPH_Q4;
    //! ```
}
