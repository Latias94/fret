//! Analytic cubic strokes for the existing quad material ABI.

use fret_render::{Color, DrawList, MaterialId, Rect, StrokeLineCap};

use super::geometry::{
    Bounds, Point, Wide, cross, dot, lerp, narrow, normal, offset, sub, unit, wide,
};

#[cfg(test)]
mod tests;

/// Append to `fret_render::QUAD_SHADER_PRELUDE`. Register `vs_main` / `fs_main` as a
/// batchable triangle strip with premultiplied blending and shader clipping.
pub const CURVE_SDF_SHADER_WGSL: &str = include_str!("curve_sdf.wgsl");

const MAX_PIECES: u32 = 64;
const QUADRATIC_ERROR: f64 = 0.048_112_522_432_468_82;
const ERROR_PX: f64 = 1.0 / 32.0;

/// One cubic's surface-local control points, stroke width, cap and linear RGBA16F tint.
/// A join instance uses the same four points for its convex outline.
/// The 48-byte encoding fits in Fret's existing inline material payload.
#[derive(Debug, Clone, Copy, PartialEq)]
#[repr(C)]
pub struct SdfCurveInstance {
    points: [Point; 4],
    half_width: f32,
    cap: u32,
    color: [u32; 2],
}

const _: () = assert!(size_of::<SdfCurveInstance>() == 48);

impl SdfCurveInstance {
    /// Byte length of one inline curve material payload.
    pub const BYTE_SIZE: usize = 48;

    /// Packs a stroke from surface-local controls and width. Inputs must be finite with positive width.
    pub fn new(points: [[f32; 2]; 4], width: f32, cap: StrokeLineCap, tint: Color) -> Option<Self> {
        if !width.is_finite()
            || width <= 0.0
            || !points.into_iter().flatten().all(f32::is_finite)
            || !tint.to_array().into_iter().all(f32::is_finite)
        {
            return None;
        }
        let pack = |low, high| u32::from(half_bits(low)) | (u32::from(half_bits(high)) << 16);
        Some(Self {
            points,
            half_width: width * 0.5,
            cap: match cap {
                StrokeLineCap::Round => 0,
                StrokeLineCap::Butt => 1,
                StrokeLineCap::Square => 2,
            },
            color: [pack(tint.r, tint.g), pack(tint.b, tint.a.clamp(0.0, 1.0))],
        })
    }

    /// Fills the outside corner between two butt-capped strokes. Uses a bevel when the miter
    /// would overshoot `miter_limit` times the half-width. Straight runs need no join instance.
    pub fn miter_join(
        previous: [f32; 2],
        joint: [f32; 2],
        next: [f32; 2],
        width: f32,
        miter_limit: f32,
        tint: Color,
    ) -> Option<Self> {
        if !miter_limit.is_finite() {
            return None;
        }
        let center = wide(joint);
        let incoming = unit(sub(center, wide(previous)))?;
        let outgoing = unit(sub(wide(next), center))?;
        let turn = cross(incoming, outgoing);
        if turn.abs() <= 1e-6 {
            return None;
        }
        let radius = f64::from(width) * 0.5 * -turn.signum();
        let first = normal(incoming);
        let second = normal(outgoing);
        let outer_first = offset(center, first, radius);
        let outer_second = offset(center, second, radius);
        let ratio = (2.0 / (1.0 + dot(incoming, outgoing))).sqrt();
        let tip = if ratio <= f64::from(miter_limit.max(1.0)) {
            let bisector = unit(offset(first, second, 1.0))?;
            offset(center, bisector, radius * ratio)
        } else {
            outer_second
        };
        let mut join = Self::new(
            [
                joint,
                narrow(outer_first),
                narrow(tip),
                narrow(outer_second),
            ],
            width,
            StrokeLineCap::Round,
            tint,
        )?;
        join.cap = 3;
        Some(join)
    }

    /// Serializes the instance in little-endian order for the quad shader.
    pub fn material_payload(self) -> [u8; Self::BYTE_SIZE] {
        let mut bytes = [0; Self::BYTE_SIZE];
        let words = self.points.into_iter().flatten().map(f32::to_bits).chain([
            self.half_width.to_bits(),
            self.cap,
            self.color[0],
            self.color[1],
        ]);
        for (destination, word) in bytes.as_chunks_mut::<4>().0.iter_mut().zip(words) {
            *destination = word.to_le_bytes();
        }
        bytes
    }

    /// Conservative control-hull bounds with stroke and AA fringe, in logical pixels.
    pub fn bounds(self, scale_factor: f32) -> Option<Rect> {
        let width = f64::from(self.half_width)
            * match self.cap {
                3 => 0.0,
                2 => std::f64::consts::SQRT_2,
                _ => 1.0,
            };
        Bounds::points(self.points.map(wide))?
            .expanded(width + 2.0 / physical_scale(scale_factor))
            .rect()
    }

    /// Appends a four-vertex material draw if the instance has representable surface bounds.
    pub fn emit(self, out: &mut DrawList, material: MaterialId, scale_factor: f32) -> bool {
        let Some(bounds) = self.bounds(scale_factor) else {
            return false;
        };
        out.push_material(bounds, material, &self.material_payload(), 1.0, 4);
        true
    }

    /// CPU oracle for the shader's piecewise analytic stroke. Each quadratic is evaluated at
    /// all stationary distances and endpoints. For ordinary surface sizes the cubic reduction
    /// has at most 1/32 physical pixel of error. Subdivision is capped for extreme coordinates.
    pub fn signed_distance(self, point: [f32; 2], scale_factor: f32) -> f32 {
        let query = wide(point);
        let points = self.points.map(|point| sub(wide(point), query));
        if self.cap == 3 {
            return join_distance(points) as f32;
        }
        let [start, first, second, end] = points;
        let cubic = offset(sub(end, start), sub(first, second), 3.0);
        let pieces = ((QUADRATIC_ERROR * cubic[0].hypot(cubic[1]) * physical_scale(scale_factor)
            / ERROR_PX)
            .cbrt()
            .ceil() as u32)
            .clamp(1, MAX_PIECES);
        let radius = f64::from(self.half_width);
        let start_tangent = [first, second, end]
            .into_iter()
            .find_map(|point| unit(sub(point, start)));
        let end_tangent = [second, first, start]
            .into_iter()
            .find_map(|point| unit(sub(point, end)));
        let mut best = f64::INFINITY;
        let mut from = start;
        for index in 0..pieces {
            let to = cubic_point(points, f64::from(index + 1) / f64::from(pieces));
            let midpoint = cubic_point(points, (f64::from(index) + 0.5) / f64::from(pieces));
            let control = offset(lerp(from, to, 0.5), sub(midpoint, lerp(from, to, 0.5)), 2.0);
            let mut distance = quadratic_distance(from, control, to) - radius;
            if self.cap != 0 {
                if index == 0
                    && let Some(tangent) = start_tangent
                {
                    distance = cap_distance(distance, start, tangent, radius, self.cap == 2);
                }
                if index + 1 == pieces
                    && let Some(tangent) = end_tangent
                {
                    distance = cap_distance(distance, end, tangent, radius, self.cap == 2);
                }
            }
            best = best.min(distance);
            from = to;
        }
        best as f32
    }

    /// Tests a surface-local point against the stroke with optional extra logical-pixel slop.
    pub fn hit_test(self, point: [f32; 2], scale_factor: f32, slop: f32) -> bool {
        point.into_iter().all(f32::is_finite)
            && self.signed_distance(point, scale_factor) <= slop.max(0.0)
    }

    /// Coverage for a one-pixel logical footprint. The shader projects this footprint with
    /// derivatives for nonuniform and perspective transforms.
    pub fn coverage(self, point: [f32; 2], scale_factor: f32) -> f32 {
        (0.5 - self.signed_distance(point, scale_factor) * physical_scale(scale_factor) as f32)
            .clamp(0.0, 1.0)
    }
}

fn physical_scale(scale_factor: f32) -> f64 {
    if scale_factor.is_finite() && scale_factor > 0.0 {
        f64::from(scale_factor)
    } else {
        1.0
    }
}

fn cubic_point([start, first, second, end]: [Wide; 4], fraction: f64) -> Wide {
    let left = lerp(start, first, fraction);
    let middle = lerp(first, second, fraction);
    let right = lerp(second, end, fraction);
    lerp(
        lerp(left, middle, fraction),
        lerp(middle, right, fraction),
        fraction,
    )
}

fn quadratic_distance(start: Wide, control: Wide, end: Wide) -> f64 {
    let linear = sub(control, start).map(|component| 2.0 * component);
    let quadratic = sub(sub(end, control), sub(control, start));
    let aa = 2.0 * dot(quadratic, quadratic);
    let bb = 3.0 * dot(quadratic, linear);
    let cc = dot(linear, linear) + 2.0 * dot(quadratic, start);
    let dd = dot(linear, start);
    let derivative = |fraction: f64| ((aa * fraction + bb) * fraction + cc) * fraction + dd;
    let mut best = dot(start, start).min(dot(end, end));
    let discriminant = bb * bb - 3.0 * aa * cc;
    let cuts = if aa > 0.0 && discriminant > 0.0 {
        let root = discriminant.sqrt();
        let stable = -bb - root.copysign(bb);
        let first = stable / (3.0 * aa);
        let second = cc / stable;
        [
            0.0,
            first.min(second).clamp(0.0, 1.0),
            first.max(second).clamp(0.0, 1.0),
            1.0,
        ]
    } else {
        [0.0, 0.0, 0.0, 1.0]
    };
    for [mut low, mut high] in cuts.array_windows::<2>().copied() {
        if low == high || derivative(low) > 0.0 || derivative(high) < 0.0 {
            continue;
        }
        for _ in 0..32 {
            let middle = (low + high) * 0.5;
            if derivative(middle) < 0.0 {
                low = middle;
            } else {
                high = middle;
            }
        }
        let fraction = (low + high) * 0.5;
        let point = offset(
            offset(start, linear, fraction),
            quadratic,
            fraction * fraction,
        );
        best = best.min(dot(point, point));
    }
    best.sqrt()
}

fn cap_distance(distance: f64, endpoint: Wide, tangent: Wide, radius: f64, square: bool) -> f64 {
    let along = -dot(endpoint, tangent);
    let across = (endpoint[0] * tangent[1] - endpoint[1] * tangent[0]).abs() - radius;
    let outside = -along;
    let butt = if outside > 0.0 {
        outside.hypot(across.max(0.0))
    } else {
        distance.max(outside)
    };
    if !square {
        return butt;
    }
    if along < 0.0 {
        let far = outside - radius;
        far.max(0.0).hypot(across.max(0.0)) + far.max(across).min(0.0)
    } else {
        distance.max(outside - radius)
    }
}

fn join_distance(points: [Wide; 4]) -> f64 {
    let mut best = f64::INFINITY;
    let mut positive = true;
    let mut negative = true;
    for (start, end) in points.into_iter().zip(points.into_iter().cycle().skip(1)) {
        let edge = sub(end, start);
        let size = dot(edge, edge);
        if size != 0.0 {
            let nearest = offset(start, edge, (-dot(start, edge) / size).clamp(0.0, 1.0));
            best = best.min(dot(nearest, nearest));
        }
        let side = cross(start, end);
        positive &= side >= 0.0;
        negative &= side <= 0.0;
    }
    best.sqrt() * if positive || negative { -1.0 } else { 1.0 }
}

fn half_bits(value: f32) -> u16 {
    let bits = value.abs().min(65_504.0).to_bits();
    let sign = ((value.to_bits() >> 16) & 0x8000) as u16;
    let exponent = (bits >> 23) as i32 - 112;
    let mantissa = bits & 0x007f_ffff;
    if exponent < -10 {
        sign
    } else if exponent <= 0 {
        let shift = (14 - exponent) as u32;
        let fraction = mantissa | 0x0080_0000;
        sign | ((fraction + (1 << (shift - 1)) - 1 + ((fraction >> shift) & 1)) >> shift) as u16
    } else {
        sign | ((((exponent as u32) << 10) + ((mantissa + 0xfff + ((mantissa >> 13) & 1)) >> 13))
            as u16)
    }
}
