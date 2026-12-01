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
        /// Physical glyph raster pixels per logical pixel. See [`UiSurface::world_raster_scale`].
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

    /// Chooses a world-space raster scale from the projected physical pixels per logical pixel.
    /// Estimate density along both projected panel axes and use the larger ratio. The policy rounds
    /// to the nearest half-step in `1.0..=4.0` and uses `1.0` for an indeterminate (`NaN`) density.
    ///
    /// Use the result as `WorldSpace3D::raster_scale` and as the text extraction scale. A changed
    /// result requires re-extracting text. Camera changes within a step can reuse the draw list.
    #[must_use]
    pub fn world_raster_scale(projected_density: f32) -> f32 {
        if projected_density.is_nan() {
            return 1.0;
        }
        (projected_density.clamp(1.0, 4.0) * 2.0).round() * 0.5
    }
}

#[cfg(test)]
mod tests {
    use super::UiSurface;

    #[test]
    fn world_raster_scale_is_bounded_and_quantized() {
        for (density, expected) in [
            (f32::NAN, 1.0),
            (f32::NEG_INFINITY, 1.0),
            (0.25, 1.0),
            (1.24, 1.0),
            (1.25, 1.5),
            (1.74, 1.5),
            (1.75, 2.0),
            (2.3, 2.5),
            (3.74, 3.5),
            (3.75, 4.0),
            (f32::INFINITY, 4.0),
        ] {
            assert_eq!(
                UiSurface::world_raster_scale(density),
                expected,
                "{density}"
            );
        }
    }
}
