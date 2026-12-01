//! Coordinate mapping for a presented screen surface.

use fret_render::{Rect, UiSurface};

use crate::layout::{Edges, ViewportMetrics};

/// Chooses the logical canvas and its uniform scale inside a physical attachment.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub enum UiScalePolicy {
    #[default]
    NativeDpi,
    /// Fill the attachment. `match_height` interpolates between the width and height
    /// scale ratios in log space (`0` matches width, `1` matches height).
    MatchReference {
        reference: [f32; 2],
        match_height: f32,
    },
    /// Present a fixed logical extent, centered with letterboxing when needed.
    ContainAspect { reference: [f32; 2] },
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum UiScaleSnap {
    #[default]
    Continuous,
    /// Quantize to whole physical pixels per logical pixel when the scale is at least one.
    Integer,
}

/// The shared mapping for layout, paint, native geometry and pointer input.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SurfaceMapping {
    attachment: [f32; 2],
    content: Rect,
    viewport: ViewportMetrics,
    dpi: f32,
    scale: f32,
}

impl UiScalePolicy {
    /// `safe_insets` are measured in physical pixels from the attachment edges.
    pub fn resolve(
        self,
        attachment: [f32; 2],
        dpi: f32,
        zoom: f32,
        snap: UiScaleSnap,
        safe_insets: Edges<f32>,
    ) -> SurfaceMapping {
        let attachment = attachment.map(extent);
        let dpi = scale_or_one(dpi);
        let zoom = scale_or_one(zoom);
        let ratio = |reference: [f32; 2]| {
            let [width, height] = reference.map(scale_or_one);
            [attachment[0] / width, attachment[1] / height]
        };
        let (base_scale, contain) = match self {
            Self::NativeDpi => (dpi, false),
            Self::MatchReference {
                reference,
                match_height,
            } => {
                let [x, y] = ratio(reference).map(scale_or_one);
                let t = if match_height.is_finite() {
                    match_height.clamp(0.0, 1.0)
                } else {
                    0.5
                };
                ((x.ln() * (1.0 - t) + y.ln() * t).exp(), false)
            }
            Self::ContainAspect { reference } => {
                let [x, y] = ratio(reference);
                (x.min(y), true)
            }
        };
        let mut scale = scale_or_one(base_scale * zoom);
        if contain && base_scale > 0.0 {
            scale = scale.min(base_scale);
        }
        if snap == UiScaleSnap::Integer && scale >= 1.0 {
            scale = if contain {
                scale.floor()
            } else {
                scale.round()
            };
        }
        let [outer_w, outer_h] = attachment;
        let [width, height] = match self {
            Self::ContainAspect { reference } if outer_w > 0.0 && outer_h > 0.0 => {
                let [width, height] = reference.map(scale_or_one);
                [(width * scale).min(outer_w), (height * scale).min(outer_h)]
            }
            _ => attachment,
        };
        let center = |bar_space: f32| (bar_space * 0.5).round().min(bar_space.floor());
        let x = center(outer_w - width);
        let y = center(outer_h - height);
        let mut viewport = ViewportMetrics::new([width / scale, height / scale]);
        let inset = |edge, bar: f32, span: f32| (extent(edge) - bar).clamp(0.0, span) / scale;
        viewport.safe_area = Edges {
            left: inset(safe_insets.left, x, width),
            right: inset(safe_insets.right, outer_w - width - x, width),
            top: inset(safe_insets.top, y, height),
            bottom: inset(safe_insets.bottom, outer_h - height - y, height),
        };
        SurfaceMapping {
            attachment,
            content: Rect::new(x, y, width, height),
            viewport,
            dpi,
            scale,
        }
    }
}

impl SurfaceMapping {
    pub fn viewport(self) -> ViewportMetrics {
        self.viewport
    }

    pub fn physical_content_rect(self) -> Rect {
        self.content
    }

    pub fn dpi(self) -> f32 {
        self.dpi
    }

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

    pub fn physical_point(self, [x, y]: [f32; 2]) -> [f32; 2] {
        [
            x * self.scale + self.content.x,
            y * self.scale + self.content.y,
        ]
    }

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

    pub(crate) fn has_letterbox(self) -> bool {
        self.attachment != [self.content.width, self.content.height]
    }

    pub(crate) fn letterbox_clip(self) -> Rect {
        let Rect {
            x,
            y,
            width,
            height,
        } = self.content;
        // A pixel belongs to the content when its center lies in [start, end).
        // Quantize the clip before the renderer's usual nearest-edge snapping.
        let edge = |pixel: f32| (pixel - 0.5).ceil();
        let start = self.logical_point([edge(x), edge(y)]);
        let size = [
            (edge(x + width) - edge(x)) / self.scale,
            (edge(y + height) - edge(y)) / self.scale,
        ];
        Rect::new(start[0], start[1], size[0], size[1])
    }
}

fn extent(value: f32) -> f32 {
    if value.is_finite() {
        value.max(0.0)
    } else {
        0.0
    }
}

fn scale_or_one(value: f32) -> f32 {
    if value.is_finite() && value > f32::MIN_POSITIVE && value.recip().is_finite() {
        value
    } else {
        1.0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn zero_size_and_non_finite_inputs_keep_the_mapping_invertible() {
        for policy in [
            UiScalePolicy::NativeDpi,
            UiScalePolicy::MatchReference {
                reference: [0.0, f32::NAN],
                match_height: f32::NAN,
            },
            UiScalePolicy::ContainAspect {
                reference: [f32::NAN, 0.0],
            },
        ] {
            for attachment in [[0.0; 2], [f32::NAN, 0.0], [0.0, 120.0], [200.0, 120.0]] {
                let mapping = policy.resolve(
                    attachment,
                    f32::NAN,
                    f32::NAN,
                    UiScaleSnap::Integer,
                    Edges {
                        top: f32::NAN,
                        ..Default::default()
                    },
                );
                assert_eq!(mapping.dpi(), 1.0);
                assert!(mapping.scale().is_finite() && mapping.scale() > 0.0);
                let rect = mapping.physical_content_rect();
                assert!(mapping.viewport().size.into_iter().all(f32::is_finite));
                assert_eq!(mapping.viewport().safe_area.top, 0.0);
                let origin = [rect.x, rect.y];
                assert_eq!(mapping.logical_point(origin), [0.0; 2]);
                assert_eq!(mapping.physical_point([0.0; 2]), origin);
                assert_eq!(mapping.hit_point([f32::NAN, rect.y]), None);
                if rect.width == 0.0 || rect.height == 0.0 {
                    assert_eq!(mapping.hit_point(origin), None);
                } else {
                    assert_eq!(mapping.hit_point(origin), Some([0.0; 2]));
                }
            }
        }
    }

    #[test]
    fn integer_containment_fits_without_changing_dpi_or_safe_inset_units() {
        let mapping = UiScalePolicy::ContainAspect {
            reference: [320.0, 180.0],
        }
        .resolve(
            [800.0, 600.0],
            1.5,
            1.0,
            UiScaleSnap::Integer,
            Edges {
                top: 126.0,
                ..Default::default()
            },
        );
        assert_eq!(mapping.dpi(), 1.5);
        assert_eq!(mapping.scale(), 2.0);
        assert_eq!(
            mapping.physical_content_rect(),
            Rect::new(80.0, 120.0, 640.0, 360.0)
        );
        assert_eq!(mapping.viewport().safe_area.top, 3.0);
        assert_eq!(mapping.hit_point([720.0, 360.0]), None);
    }

    #[test]
    fn matched_reference_uses_full_attachment_and_blends_axis_ratios() {
        let mapping = UiScalePolicy::MatchReference {
            reference: [400.0, 150.0],
            match_height: 0.5,
        }
        .resolve(
            [800.0, 600.0],
            1.0,
            1.0,
            UiScaleSnap::Continuous,
            Edges::default(),
        );
        assert!((mapping.scale() - 8.0_f32.sqrt()).abs() < 0.00001);
        assert_eq!(
            mapping.physical_content_rect(),
            Rect::new(0.0, 0.0, 800.0, 600.0)
        );
        let [x, y] = mapping.physical_point(mapping.logical_point([400.0, 300.0]));
        assert!((x - 400.0).abs() < 0.0001 && (y - 300.0).abs() < 0.0001);
    }
}
