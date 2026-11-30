use fret_render::{BorderStyle, Color, Corners, NineSliceInsets, QuadDecoration, Rect};

use super::{Bounds, Matrix, QuadInstance, affine_xy};

const SIMPLE_PRIMITIVE_FLAG: u32 = 1;
const DECORATED_OUTSET_FLAG: u32 = 2;
const RING_FLAG: u32 = 4;
const PROJECTED_AA_FLAG: u32 = 8;
const DASHED_FLAG: u8 = 1;
const GRADIENT_FLAG: u8 = 2;
const STYLED_SHADOW_FLAG: u8 = 4;

pub(super) struct PackedQuadStyle {
    pub(super) params: [[f32; 4]; 5],
    pub(super) decoration: Option<QuadInstance>,
}

impl PackedQuadStyle {
    #[inline]
    pub(super) fn has_ring(&self) -> bool {
        self.params[4][1].to_bits() & RING_FLAG != 0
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
        let [_, bits, _, mut pad] = self.params[4];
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
pub(super) fn plain_quad_style(fill: Color, opacity: f32) -> [[f32; 4]; 5] {
    [
        fill.to_array(),
        [0.0; 4],
        [0.0; 4],
        [0.0; 4],
        [
            0.0,
            f32::from_bits(SIMPLE_PRIMITIVE_FLAG),
            unit_alpha(opacity),
            0.0,
        ],
    ]
}

/// Packs the base instance and the optional storage record addressed by `meta.y`.
#[inline]
pub(super) fn pack_quad_style(
    [fill, border_color]: [Color; 2],
    border_width: NineSliceInsets,
    corners: Corners,
    shadow_blur: f32,
    opacity: f32,
    decoration: Option<(&QuadDecoration, bool)>,
    projected: bool,
) -> PackedQuadStyle {
    let mut blur = finite_length(shadow_blur);
    let opacity = unit_alpha(opacity);
    let widths = [
        border_width.left,
        border_width.right,
        border_width.top,
        border_width.bottom,
    ]
    .map(|width| finite_length(width).max(0.0));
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
    if let Some((decoration, ring_visible)) = decoration {
        let rim = premultiplied(decoration.rim_color);
        let ring_width = finite_length(decoration.ring_width).max(0.0);
        let ring_offset = finite_length(decoration.ring_offset).max(0.0);
        let ring = if ring_visible {
            premultiplied(decoration.ring_color)
        } else {
            [0.0; 4]
        };
        let (ring, ring_width, ring_offset) = if ring_width > 0.0 && ring[3] > 0.0 {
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
            extra = Some(QuadInstance {
                // A decoration record is addressed directly, so these lanes hold colors.
                bounds: rim,
                clip_rect: ring,
                params: [
                    shadow,
                    start,
                    end,
                    [direction[0], direction[1], ring_width, ring_offset],
                    [offset[0], offset[1], spread, f32::from(features)],
                ],
                ..QuadInstance::default()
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
        params: [
            fill.to_array(),
            border_color.to_array(),
            radii,
            widths,
            [blur, f32::from_bits(flags), opacity, pad],
        ],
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
