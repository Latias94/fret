use fret_render::{BorderStyle, Color, Corners, NineSliceInsets, QuadDecoration, Rect};

use super::{Bounds, QuadInstance};

const SIMPLE_PRIMITIVE_FLAG: u32 = 1;
const DECORATED_OUTSET_FLAG: u32 = 2;
const RING_FLAG: u32 = 4;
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

    /// Matches the vertex expansion used by the SDF shader before any transforms.
    #[inline]
    pub(super) fn padded_bounds(&self, bounds: Rect, scale: f32) -> Option<Bounds> {
        if bounds.width <= 0.0 || bounds.height <= 0.0 {
            return None;
        }
        let [_, flags, _, mut pad] = self.params[4];
        if flags.to_bits() & DECORATED_OUTSET_FLAG != 0 {
            // Allow for a one-pixel contact shadow and the edge coverage ramp.
            pad += 1.5 / scale.max(0.00001);
        }
        let min = [bounds.x - pad, bounds.y - pad];
        let max = [
            bounds.x + bounds.width + pad,
            bounds.y + bounds.height + pad,
        ];
        [bounds.width + 2.0 * pad, bounds.height + 2.0 * pad]
            .into_iter()
            .chain(min)
            .chain(max)
            .all(f32::is_finite)
            .then_some(Bounds { min, max })
    }
}

/// Packs the base instance and the optional storage record addressed by `meta.y`.
#[inline]
pub(super) fn pack_quad_style(
    fill: Color,
    border_color: Color,
    border_width: NineSliceInsets,
    corners: Corners,
    shadow_blur: f32,
    opacity: f32,
    decoration: QuadDecoration,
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
    let mut flags = 0;
    let mut extra = None;
    let default = QuadDecoration::default();
    if decoration != default {
        let rim = premultiplied(decoration.rim_color, opacity);
        let ring_width = finite_length(decoration.ring_width).max(0.0);
        let ring_offset = finite_length(decoration.ring_offset).max(0.0);
        let ring = premultiplied(decoration.ring_color, opacity);
        let (ring, ring_width, ring_offset) = if ring_width > 0.0 && ring[3] > 0.0 {
            flags |= RING_FLAG | DECORATED_OUTSET_FLAG;
            (ring, ring_width, ring_offset)
        } else {
            ([0.0; 4], 0.0, 0.0)
        };
        let offset = decoration.shadow_offset.map(finite_length);
        let spread = finite_length(decoration.shadow_spread);
        let shadow = premultiplied(decoration.shadow_color, opacity);
        let shifted = offset != [0.0; 2] || spread != 0.0;
        let styled_shadow = shadow[3] > 0.0
            && (shifted || blur != 0.0 && decoration.shadow_color != default.shadow_color);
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
            start = premultiplied(gradient.start, opacity);
            end = premultiplied(gradient.end, opacity);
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
    if extra.is_none() && blur == 0.0 && widths == [0.0; 4] && radii == [0.0; 4] {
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
    if (6.0 * value).is_finite() {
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

fn premultiplied(color: Color, opacity: f32) -> [f32; 4] {
    let alpha = unit_alpha(color.a) * opacity;
    let channel = |value: f32| {
        if value.is_finite() {
            value * alpha
        } else {
            0.0
        }
    };
    [channel(color.r), channel(color.g), channel(color.b), alpha]
}
