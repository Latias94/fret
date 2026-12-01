use fret_render::{BorderStyle, BorderWidths, Color, Corners, QuadDecoration, Rect};

use super::instances::{DecorationRecord, QuadContour};
use super::{Bounds, Matrix, affine_xy};

const SIMPLE_PRIMITIVE_FLAG: u32 = 1;
const DECORATED_OUTSET_FLAG: u32 = 2;
const RING_FLAG: u32 = 4;
const PROJECTED_AA_FLAG: u32 = 8;
const DASHED_FLAG: u8 = 1;
const GRADIENT_FLAG: u8 = 2;
const STYLED_SHADOW_FLAG: u8 = 4;

pub(super) struct PackedQuadStyle {
    pub(super) effects: [f32; 4],
    pub(super) contour: Option<QuadContour>,
    pub(super) decoration: Option<DecorationRecord>,
}

impl PackedQuadStyle {
    #[inline]
    pub(super) fn has_ring(&self) -> bool {
        self.effects[1].to_bits() & RING_FLAG != 0
    }

    /// Bounds the local paint during prepare using the nominal screen scale.
    #[inline]
    pub(super) fn padded_bounds(
        &self,
        bounds: Rect,
        scale: f32,
        transform: &Matrix,
    ) -> Option<Bounds> {
        if bounds.width <= 0.0 || bounds.height <= 0.0 {
            return None;
        }
        let [_, bits, _, mut pad] = self.effects;
        let flags = bits.to_bits();
        if flags & DECORATED_OUTSET_FLAG != 0 {
            // Allow for a one-pixel contact shadow and the edge coverage ramp.
            pad += 1.5 / scale.max(0.00001);
        }
        let [pad_x, pad_y] = if flags & PROJECTED_AA_FLAG != 0 && affine_xy(*transform) {
            projected_padding(scale, transform).map(|extra| pad + extra)
        } else {
            [pad; 2]
        };
        let min = [bounds.x - pad_x, bounds.y - pad_y];
        let max = [
            bounds.x + bounds.width + pad_x,
            bounds.y + bounds.height + pad_y,
        ];
        [bounds.width + 2.0 * pad_x, bounds.height + 2.0 * pad_y]
            .into_iter()
            .chain(min)
            .chain(max)
            .all(f32::is_finite)
            .then_some(Bounds { min, max })
    }
}

fn projected_padding(scale: f32, transform: &Matrix) -> [f32; 2] {
    let [x, y, ..] = transform;
    let [xx, xy, yx, yy] = [x[0], x[1], y[0], y[1]].map(f64::from);
    let area = (xx * yy - xy * yx).abs();
    if area == 0.0 {
        return [0.0; 2];
    }
    // An axis's normal scale is the projected area divided by the other axis's length.
    let margin = 1.5 / (area * f64::from(scale));
    let pad = [
        (yx.hypot(yy) * margin) as f32,
        (xx.hypot(xy) * margin) as f32,
    ];
    if pad.into_iter().all(f32::is_finite) {
        pad
    } else {
        [0.0; 2]
    }
}

#[inline]
pub(super) fn plain_quad_style(opacity: f32) -> [f32; 4] {
    [
        0.0,
        f32::from_bits(SIMPLE_PRIMITIVE_FLAG),
        unit_alpha(opacity),
        0.0,
    ]
}

#[inline]
pub(super) fn pack_quad_style(
    border_color: Color,
    border_width: BorderWidths,
    corners: Corners,
    shadow_blur: f32,
    opacity: f32,
    decoration: Option<(&QuadDecoration, bool, Option<f32>)>,
    projected: bool,
) -> PackedQuadStyle {
    let mut blur = finite_length(shadow_blur);
    let opacity = unit_alpha(opacity);
    let widths = border_width.0.map(|width| finite_length(width).max(0.0));
    let radii = [
        corners.top_left,
        corners.top_right,
        corners.bottom_right,
        corners.bottom_left,
    ]
    .map(|radius| finite_length(radius).max(0.0));
    let mut pad = 3.0 * blur.max(0.0);
    let mut flags = if projected { PROJECTED_AA_FLAG } else { 0 };
    let mut extra = None;
    if let Some((decoration, ring_visible, ring_scale)) = decoration {
        let rim = premultiplied(decoration.rim_color);
        let mut ring_width = finite_length(decoration.ring_width).max(0.0);
        let mut ring_offset = finite_length(decoration.ring_offset).max(0.0);
        let ring = if ring_visible {
            premultiplied(decoration.ring_color)
        } else {
            [0.0; 4]
        };
        let (ring, ring_width, ring_offset) = if ring_width > 0.0 && ring[3] > 0.0 {
            if let Some(scale) = ring_scale {
                let scale = f64::from(scale);
                let inner = (f64::from(ring_offset) * scale).round();
                let outer = ((f64::from(ring_offset) + f64::from(ring_width)) * scale).round();
                let width = (outer - inner).max(1.0) / scale;
                let offset = inner / scale;
                if (12.0 * width as f32).is_finite() && (12.0 * offset as f32).is_finite() {
                    ring_width = width as f32;
                    ring_offset = offset as f32;
                }
            }
            flags |= RING_FLAG | DECORATED_OUTSET_FLAG;
            (ring, ring_width, ring_offset)
        } else {
            ([0.0; 4], 0.0, 0.0)
        };
        let offset = decoration.shadow_offset.map(finite_length);
        let spread = finite_length(decoration.shadow_spread);
        let shadow = premultiplied(decoration.shadow_color);
        let shifted = offset != [0.0; 2] || spread != 0.0;
        let styled_shadow = shadow[3] > 0.0
            && (shifted
                || blur != 0.0
                    && decoration.shadow_color != QuadDecoration::default().shadow_color);
        if shadow[3] == 0.0 {
            blur = 0.0;
            pad = 0.0;
        }
        if styled_shadow && blur >= 0.0 {
            flags |= DECORATED_OUTSET_FLAG;
            pad += offset[0].abs().max(offset[1].abs()) + spread.max(0.0);
        }
        pad = pad.max(ring_offset + ring_width);
        let dashed = decoration.border_style == BorderStyle::Dashed
            && border_color.a > 0.0
            && widths != [0.0; 4];
        let mut features = if dashed { DASHED_FLAG } else { 0 };
        if styled_shadow {
            features |= STYLED_SHADOW_FLAG;
        }
        let (mut direction, mut start, mut end) = ([0.0; 2], [0.0; 4], [0.0; 4]);
        if let Some(gradient) = decoration.gradient {
            features |= GRADIENT_FLAG;
            let (sin, cos) = finite_length(gradient.angle).sin_cos();
            direction = [cos, sin];
            start = premultiplied(gradient.start);
            end = premultiplied(gradient.end);
        }
        if features != 0 || rim[3] > 0.0 || ring_width > 0.0 {
            extra = Some(DecorationRecord {
                rim,
                ring,
                shadow_color: shadow,
                gradient_start: start,
                gradient_end: end,
                geometry: [direction[0], direction[1], ring_width, ring_offset],
                shadow: [offset[0], offset[1], spread, f32::from(features)],
            });
        }
    }
    if blur > 0.0 {
        flags |= DECORATED_OUTSET_FLAG;
    }
    if !projected && extra.is_none() && blur == 0.0 && widths == [0.0; 4] && radii == [0.0; 4] {
        flags |= SIMPLE_PRIMITIVE_FLAG;
    }
    PackedQuadStyle {
        effects: [blur, f32::from_bits(flags), opacity, pad],
        contour: (widths != [0.0; 4] || radii != [0.0; 4]).then_some(QuadContour {
            border_color: border_color.to_array(),
            widths,
            radii,
        }),
        decoration: extra,
    }
}

fn finite_length(value: f32) -> f32 {
    // The padded span can include twice the sum of three blur lengths, offset and spread.
    if (12.0 * value).is_finite() {
        value
    } else {
        0.0
    }
}

fn unit_alpha(value: f32) -> f32 {
    if value.is_nan() {
        0.0
    } else {
        value.clamp(0.0, 1.0)
    }
}

fn premultiplied(color: Color) -> [f32; 4] {
    let alpha = unit_alpha(color.a);
    let channel = |value: f32| {
        if value.is_finite() {
            value * alpha
        } else {
            0.0
        }
    };
    [channel(color.r), channel(color.g), channel(color.b), alpha]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ring_snaps_both_edges_and_keeps_positive_width_at_fractional_dpi() {
        let pack = |ring_width, ring_offset, scale| {
            let decoration = QuadDecoration {
                ring_width,
                ring_offset,
                ring_color: Color::WHITE,
                ..Default::default()
            };
            pack_quad_style(
                Color::TRANSPARENT,
                BorderWidths::default(),
                Corners::default(),
                0.0,
                1.0,
                Some((&decoration, true, scale)),
                false,
            )
        };
        let scale = 1.5;
        for (width, offset, inner_px, outer_px) in [(1.6, 0.8, 1.0, 4.0), (0.1, 0.2, 0.0, 1.0)] {
            let style = pack(width, offset, Some(scale));
            let [_, _, width, offset] = style.decoration.unwrap().geometry;
            assert!((offset * scale - inner_px).abs() < 1e-6);
            assert!(((offset + width) * scale - outer_px).abs() < 1e-6);
            assert!(style.has_ring());
        }
        let projected = pack(1.6, 0.8, None).decoration.unwrap();
        assert_eq!(projected.geometry[2..], [1.6, 0.8]);
    }
}
