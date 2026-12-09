//! Target UI surface modes (`ScreenOverlay`, `Offscreen`, `WorldSpace3D`).

use crate::Rect;

/// The shared mapping between a logical canvas and its physical attachment.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SurfaceMapping {
    attachment: [f32; 2],
    content: Rect,
    logical_safe_insets: [f32; 4],
    dpi: f32,
    scale: f32,
    sdr_white_scale: f32,
    hdr_headroom: f32,
}

impl SurfaceMapping {
    /// Maps a physical content rectangle into a uniform logical coordinate space.
    ///
    /// Safe insets are measured from the attachment edges in left, right, top, bottom order.
    pub fn new(
        attachment: [f32; 2],
        content: Rect,
        dpi: f32,
        scale: f32,
        physical_safe_insets: [f32; 4],
    ) -> Self {
        let extent = |value: f32| {
            if value.is_finite() {
                value.max(0.0)
            } else {
                0.0
            }
        };
        let valid_scale = |value: f32| {
            if value.is_finite() && value > f32::MIN_POSITIVE && value.recip().is_finite() {
                value
            } else {
                1.0
            }
        };
        let attachment = attachment.map(extent);
        let [outer_w, outer_h] = attachment;
        let x = extent(content.x).min(outer_w);
        let y = extent(content.y).min(outer_h);
        let width = extent(content.width).min(outer_w - x);
        let height = extent(content.height).min(outer_h - y);
        let scale = valid_scale(scale);
        let inset = |edge, bar: f32, span: f32| (extent(edge) - bar).clamp(0.0, span) / scale;
        let [left, right, top, bottom] = physical_safe_insets;
        Self {
            attachment,
            content: Rect::new(x, y, width, height),
            logical_safe_insets: [
                inset(left, x, width),
                inset(right, outer_w - width - x, width),
                inset(top, y, height),
                inset(bottom, outer_h - height - y, height),
            ],
            dpi: valid_scale(dpi),
            scale,
            sdr_white_scale: 1.0,
            hdr_headroom: 1.0,
        }
    }

    /// Sets linear attachment units per SDR white and the peak relative to SDR white.
    #[must_use]
    pub fn with_hdr_calibration(mut self, sdr_white_scale: f32, hdr_headroom: f32) -> Self {
        if sdr_white_scale.is_normal() && sdr_white_scale > 0.0 {
            self.sdr_white_scale = sdr_white_scale;
        }
        if hdr_headroom.is_finite() && hdr_headroom >= 1.0 {
            self.hdr_headroom = hdr_headroom;
        }
        self
    }

    /// Returns the number of linear attachment units representing SDR white.
    pub fn sdr_white_scale(self) -> f32 {
        self.sdr_white_scale
    }

    /// Returns the display peak as a multiple of SDR white.
    pub fn hdr_headroom(self) -> f32 {
        self.hdr_headroom
    }

    /// Returns the content width and height in logical pixels.
    pub fn logical_size(self) -> [f32; 2] {
        [
            self.content.width / self.scale,
            self.content.height / self.scale,
        ]
    }

    /// Tests whether a logical point is inside the content, with exclusive far edges.
    pub fn contains_logical_point(self, point: [f32; 2]) -> bool {
        self.logical_size()
            .into_iter()
            .zip(point)
            .all(|(extent, coordinate)| (0.0..extent).contains(&coordinate))
    }

    /// Returns the safe insets in logical pixels in left, right, top, bottom order.
    pub fn logical_safe_insets(self) -> [f32; 4] {
        self.logical_safe_insets
    }

    /// Returns the content rectangle in physical attachment pixels.
    pub fn physical_content_rect(self) -> Rect {
        self.content
    }

    /// Returns the display DPI scale supplied by the host.
    pub fn dpi(self) -> f32 {
        self.dpi
    }

    /// Returns physical pixels per logical content pixel.
    pub fn scale(self) -> f32 {
        self.scale
    }

    /// Maps an unrestricted position, including captured gestures outside the content.
    pub fn logical_point(self, [x, y]: [f32; 2]) -> [f32; 2] {
        [
            (x - self.content.x) / self.scale,
            (y - self.content.y) / self.scale,
        ]
    }

    /// Maps a fresh hit. The far edges are exclusive, matching a physical viewport.
    pub fn hit_point(self, point: [f32; 2]) -> Option<[f32; 2]> {
        let [x, y] = point;
        let Rect {
            x: left,
            y: top,
            width,
            height,
        } = self.content;
        ((left..left + width).contains(&x) && (top..top + height).contains(&y))
            .then(|| self.logical_point(point))
    }

    /// Maps a logical point to physical attachment coordinates.
    pub fn physical_point(self, [x, y]: [f32; 2]) -> [f32; 2] {
        [
            x * self.scale + self.content.x,
            y * self.scale + self.content.y,
        ]
    }

    /// Maps logical bounds to fractional physical attachment coordinates.
    pub fn physical_rect(self, rect: Rect) -> Rect {
        let [x, y] = self.physical_point([rect.x, rect.y]);
        Rect::new(x, y, rect.width * self.scale, rect.height * self.scale)
    }

    /// The render surface covers the attachment. The draw stream carries the content offset
    /// and clip so isolated layers and backdrop captures use the same physical coordinates.
    pub fn render_surface(self) -> UiSurface {
        let [width, height] = self.attachment.map(|extent| extent / self.scale);
        UiSurface::ScreenOverlay {
            width,
            height,
            scale_factor: self.scale,
        }
    }

    /// Reports whether any part of the attachment lies outside the content rectangle.
    pub fn has_letterbox(self) -> bool {
        self.attachment != [self.content.width, self.content.height]
    }

    /// The logical content clip, quantized by physical pixel centers before renderer snapping.
    pub fn letterbox_clip(self) -> Option<Rect> {
        let Rect {
            x,
            y,
            width,
            height,
        } = self.content;
        if !self.has_letterbox() {
            return None;
        }
        let edge = |pixel: f32| (pixel - 0.5).ceil();
        let start = self.logical_point([edge(x), edge(y)]);
        let size = [
            (edge(x + width) - edge(x)) / self.scale,
            (edge(y + height) - edge(y)) / self.scale,
        ];
        Some(Rect::new(start[0], start[1], size[0], size[1]))
    }
}

/// Target surface contract supporting screen overlays, offscreen textures, and 3D world-space UI.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum UiSurface {
    /// Standard screen-aligned overlay (`0..width`, `0..height` logical pixels).
    ScreenOverlay {
        /// Logical width of the overlay.
        width: f32,
        /// Logical height of the overlay.
        height: f32,
        /// Physical pixels per logical pixel.
        scale_factor: f32,
    },
    /// Offscreen render target (e.g., diegetic 3D screen texture or cached layer).
    Offscreen {
        /// Logical width of the offscreen surface.
        width: f32,
        /// Logical height of the offscreen surface.
        height: f32,
        /// Target texels per logical pixel.
        scale_factor: f32,
    },
    /// Rendered directly inside a 3D render pass using a column-major 4x4 model matrix.
    WorldSpace3D {
        /// Logical width of the panel.
        width: f32,
        /// Logical height of the panel.
        height: f32,
        /// Logical pixels per unit of the panel's local 3D space.
        pixels_per_unit: f32,
        /// Physical glyph raster pixels per logical pixel. See [`UiSurface::world_raster_scale`].
        raster_scale: f32,
        /// Column-major transform from panel space to world space.
        model_matrix: [[f32; 4]; 4],
    },
}

impl UiSurface {
    /// Returns the logical width and height of this surface.
    #[inline]
    pub fn logical_size(&self) -> (f32, f32) {
        match *self {
            Self::ScreenOverlay { width, height, .. }
            | Self::Offscreen { width, height, .. }
            | Self::WorldSpace3D { width, height, .. } => (width, height),
        }
    }

    /// Returns the screen or offscreen pixel scale, or the world-space glyph raster scale.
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
    use super::{Rect, SurfaceMapping, UiSurface};

    #[test]
    fn logical_content_geometry_and_render_attachment_share_one_mapping() {
        let mapping = SurfaceMapping::new(
            [100.0, 80.0],
            Rect::new(10.0, 3.0, 80.0, 74.0),
            1.0,
            2.0,
            [18.0, 8.0, 17.0, 12.0],
        );
        assert_eq!(mapping.logical_size(), [40.0, 37.0]);
        assert_eq!(mapping.logical_safe_insets(), [4.0, 0.0, 7.0, 4.5]);
        assert_eq!(mapping.hit_point([90.0, 40.0]), None);
        assert_eq!(mapping.hit_point([30.0, 23.0]), Some([10.0; 2]));
        assert_eq!(mapping.physical_point([10.0; 2]), [30.0, 23.0]);
        assert_eq!(
            mapping.letterbox_clip(),
            Some(Rect::new(0.0, 0.0, 40.0, 37.0))
        );
        assert_eq!(mapping.render_surface().logical_size(), (50.0, 40.0));
    }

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
