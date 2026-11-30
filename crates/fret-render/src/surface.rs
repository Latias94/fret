//! Target UI surface modes (`ScreenOverlay`, `Offscreen`, `WorldSpace3D`).

/// Target surface contract supporting screen overlays, offscreen textures, and 3D world-space UI.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum UiSurface {
    /// Standard screen-aligned overlay (`0..width`, `0..height` logical pixels).
    ScreenOverlay {
        width: f32,
        height: f32,
        scale_factor: f32,
    },
    /// Offscreen render target (e.g., diegetic 3D screen texture or cached layer).
    Offscreen {
        width: f32,
        height: f32,
        scale_factor: f32,
    },
    /// Rendered directly inside a 3D render pass using a column-major 4x4 model matrix.
    WorldSpace3D {
        width: f32,
        height: f32,
        pixels_per_unit: f32,
        /// Physical glyph raster pixels per logical pixel. Use 1.0 at nominal size.
        raster_scale: f32,
        model_matrix: [[f32; 4]; 4],
    },
}

impl UiSurface {
    #[inline]
    pub fn logical_size(&self) -> (f32, f32) {
        match *self {
            Self::ScreenOverlay { width, height, .. }
            | Self::Offscreen { width, height, .. }
            | Self::WorldSpace3D { width, height, .. } => (width, height),
        }
    }

    #[inline]
    pub fn scale_factor(&self) -> f32 {
        match *self {
            Self::ScreenOverlay { scale_factor, .. } | Self::Offscreen { scale_factor, .. } => {
                scale_factor
            }
            Self::WorldSpace3D { raster_scale, .. } => raster_scale,
        }
    }
}
