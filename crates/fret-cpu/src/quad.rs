//! Analytical quad paint and clip coverage matching the shared quad shader geometry.

use std::f32::consts::{FRAC_2_SQRT_PI, FRAC_PI_2, SQRT_2, TAU};

use fret_render::{
    BackgroundClip, BorderStyle, BorderWidths, ClipBox, ClipContour, Color, DrawCmd, DrawList,
    GpuGradientPayload, GradientColorSpace, GradientView, MAX_BOX_SHADOWS, MAX_GRADIENT_STOPS,
    PixelSnap, QuadDecorationView, Rect, ResolvedShadow,
};

use crate::pixel::{Pixel, lerp, linear_to_srgb, premultiply, scale, src_over, srgb_to_linear};

const CLEAR: Pixel = [0.0; 4];
const MIN_AA: f32 = 0.00001;

/// Columns are the local displacements for one physical pixel along X and Y.
type Footprint = [[f32; 2]; 2];

#[derive(Debug)]
pub(crate) struct Quad {
    rect: Rect,
    paint_bounds: Rect,
    fill: Pixel,
    opacity: f32,
    footprint: Footprint,
    style: Option<QuadStyle>,
}

#[derive(Debug)]
struct QuadStyle {
    outer: RoundBox,
    padding: PaddingBox,
    padding_fill: bool,
    border: BorderPaint,
    dash_period_min: Option<f32>,
    ring: Option<Ring>,
    gradient: Option<PreparedGradient>,
    shadows: [ResolvedShadow; MAX_BOX_SHADOWS],
    shadow_count: usize,
}

#[derive(Debug)]
enum BorderPaint {
    Uniform(Pixel),
    PerSide {
        widths: [f32; 4],
        colors: [Pixel; 4],
    },
}

impl BorderPaint {
    fn sample(&self, [x, y]: [f32; 2], [half_x, half_y]: [f32; 2]) -> Pixel {
        match self {
            Self::Uniform(color) => *color,
            Self::PerSide { widths, colors } => {
                let distances = [x + half_x, half_x - x, y + half_y, half_y - y];
                let t = std::array::from_fn::<_, 4, _>(|side| {
                    let width = widths[side];
                    if width > 0.0 {
                        distances[side] / width.max(1e-6)
                    } else {
                        1e30
                    }
                });
                // Keep the first minimum, as in sdf_quad.wgsl.
                let mut side = 0;
                for candidate in 1..4 {
                    if t[candidate] < t[side] {
                        side = candidate;
                    }
                }
                colors[side]
            }
        }
    }
}

#[derive(Debug, Clone, Copy)]
enum PaddingBox {
    Borderless,
    Inset { shape: RoundBox, shift: [f32; 2] },
    Empty,
}

#[derive(Debug)]
struct Ring {
    width: f32,
    offset: f32,
    color: Pixel,
}

impl Quad {
    pub(crate) fn new(
        list: &DrawList,
        command: &DrawCmd,
        snap: Option<PixelSnap>,
        pixel_to_local: Footprint,
        ring_visible: impl FnOnce(Rect) -> bool,
    ) -> Option<Self> {
        let DrawCmd::SdfQuad {
            mut bounds,
            fill,
            mut border_width,
            paint: paint_id,
            opacity,
        } = *command
        else {
            return None;
        };
        if let Some(snap) = snap {
            bounds = snap.rect(bounds);
            border_width = snap.border(border_width);
        }
        if !valid_rect(bounds)
            || !pixel_to_local
                .iter()
                .flatten()
                .all(|value| value.is_finite())
        {
            return None;
        }
        let mut quad = Self {
            rect: bounds,
            paint_bounds: bounds,
            fill: premultiply(fill),
            opacity: unit(opacity),
            footprint: pixel_to_local,
            style: None,
        };

        let axis_aligned = axis_aligned(pixel_to_local);
        let widths = border_width.0.map(|width| finite_length(width).max(0.0));
        let has_border = widths != [0.0; 4];
        if paint_id.is_none() && !has_border && axis_aligned {
            return Some(quad);
        }
        let paint = match paint_id {
            Some(id) => *list.quad_paint(id)?,
            None => Default::default(),
        };
        let radii = ClipBox::new(bounds, paint.corners).resolve(None).radii;
        let decoration = match paint.decoration {
            Some(id) => Some(list.decoration(id)?),
            None => None,
        };
        let size = [bounds.width, bounds.height];
        let gradient = match paint_id.and_then(|id| list.quad_gradient(id)) {
            Some(index) => list
                .paint_payloads()
                .and_then(|buffer| buffer.gradient(index))
                .and_then(|gradient| PreparedGradient::from_payload(gradient, size)),
            None => decoration
                .and_then(|data| data.gradient)
                .and_then(|gradient| PreparedGradient::new(gradient, size)),
        };
        let ring = decoration
            .and_then(|data| Ring::new(data, snap))
            .filter(|_| ring_visible(bounds));
        let shadows = decoration.map_or(&[][..], |data| {
            &data.shadows[..data.shadows.len().min(MAX_BOX_SHADOWS)]
        });
        let dashed = decoration.is_some_and(|data| data.border_style == BorderStyle::Dashed);
        let padding_fill = !dashed
            && decoration.is_some_and(|data| data.background_clip == BackgroundClip::PaddingBox);
        if axis_aligned
            && !has_border
            && radii == [0.0; 4]
            && !dashed
            && !padding_fill
            && ring.is_none()
            && gradient.is_none()
            && shadows.is_empty()
        {
            return Some(quad);
        }

        let outset = shadows.iter().fold(
            ring.as_ref()
                .map_or(0.0, |ring| (ring.offset + ring.width).max(0.0)),
            |margin, shadow| margin.max(shadow.outer_outset()),
        );
        quad.paint_bounds = bounds.outset(BorderWidths::default(), outset);
        if !valid_rect(quad.paint_bounds) {
            return None;
        }
        let padding = if has_border {
            let contour =
                ClipBox::padding_box(bounds, paint.corners, BorderWidths(widths), [true; 2])
                    .resolve(None);
            if contour.is_empty() {
                PaddingBox::Empty
            } else {
                let [left, right, top, bottom] = widths;
                PaddingBox::Inset {
                    shape: RoundBox::from_clip(contour),
                    shift: [0.5 * (right - left), 0.5 * (bottom - top)],
                }
            }
        } else {
            PaddingBox::Borderless
        };
        let dash_period_min = (dashed && has_border).then(|| {
            // Use the widest local pixel step for the dash minimum under an affine transform.
            let pixel = length(pixel_to_local[0]).max(length(pixel_to_local[1]));
            let width = widths.into_iter().fold(0.0, f32::max);
            (6.0 * pixel).max(4.0 * width)
        });
        quad.style = Some(QuadStyle {
            outer: RoundBox {
                half: size.map(|side| 0.5 * side),
                radii: Radii::Circular(radii),
            },
            padding,
            padding_fill,
            border: decoration.and_then(|data| data.border_colors).map_or_else(
                || BorderPaint::Uniform(premultiply(paint.border_color)),
                |colors| BorderPaint::PerSide {
                    widths,
                    colors: colors.to_array().map(premultiply),
                },
            ),
            dash_period_min,
            ring,
            gradient,
            shadows: std::array::from_fn(|index| {
                shadows
                    .get(index)
                    .map_or_else(ResolvedShadow::default, |s| s.resolve(snap))
            }),
            shadow_count: shadows.len(),
        });
        Some(quad)
    }

    /// Conservative local paint bounds before the caller's physical-pixel AA margin.
    pub(crate) fn bounds(&self) -> Rect {
        self.paint_bounds
    }

    pub(crate) fn has_ring(&self) -> bool {
        self.style
            .as_ref()
            .is_some_and(|style| style.ring.is_some())
    }

    pub(crate) fn aa_padding(&self) -> f32 {
        if self.style.is_some() { 1.5 } else { 0.0 }
    }

    #[inline]
    pub(crate) fn paint(&self, point: [f32; 2], clip: f32) -> Pixel {
        let Some(style) = &self.style else {
            if clip > 0.0 && inside_rect(self.rect, [true; 2], point) {
                return scale(self.fill, clip * self.opacity);
            }
            return CLEAR;
        };
        if self.opacity == 0.0 || (clip <= 0.0 && style.ring.is_none()) {
            return CLEAR;
        }
        let point = centered(point, self.rect, style.outer.half);
        let color = style.paint(point, self.footprint, self.fill, clip);
        scale(color, self.opacity)
    }
}

impl QuadStyle {
    fn paint(&self, point: [f32; 2], footprint: Footprint, fill: Pixel, clip: f32) -> Pixel {
        let edge = self.outer.edge(point, footprint);
        let mut ring = CLEAR;
        let mut edges = [0.0; 2];
        let mut ring_alpha = 0.0;
        if let Some(style) = &self.ring {
            edges = [style.offset, style.offset + style.width]
                .map(|offset| ring_coverage(edge.coverage(offset)));
            ring_alpha = style.color[3];
            ring = scale(style.color, edges[1] - edges[0]);
        }
        let ring_overlap =
            |coverage: f32| (edges[1].min(coverage) - edges[0].min(coverage)) * ring_alpha;
        // The caller bounds focus rings to the surface. Their coverage skips ancestor clips.
        if clip <= 0.0 {
            return ring;
        }
        let coverage = if self.ring.is_some() {
            ring_coverage(edge.coverage(0.0))
        } else {
            edge.coverage(0.0)
        };
        let mut color = if coverage > 0.0 {
            self.paint_box(point, footprint, fill, edge, coverage, ring_overlap)
        } else {
            CLEAR
        };
        let shadow_weight = (1.0 - color[3] - ring[3]).max(0.0);
        if shadow_weight > 0.0 && self.shadow_count > 0 {
            let outer = paint_shadows(
                &self.shadows[..self.shadow_count],
                self.outer,
                point,
                footprint,
                None,
            );
            color = std::array::from_fn(|i| color[i] + outer[i] * shadow_weight);
        }
        std::array::from_fn(|i| ring[i] + color[i] * clip)
    }

    fn paint_box(
        &self,
        point: [f32; 2],
        footprint: Footprint,
        fill: Pixel,
        edge: Edge,
        coverage: f32,
        ring_overlap: impl Fn(f32) -> f32,
    ) -> Pixel {
        let fill = self.gradient.as_ref().map_or(fill, |gradient| {
            gradient.sample(point, self.outer.half.map(|half| 2.0 * half))
        });
        let (inner, inner_point, inner_coverage) = match self.padding {
            PaddingBox::Borderless => (self.outer, point, coverage),
            PaddingBox::Inset { shape, shift } => {
                let point = [point[0] + shift[0], point[1] + shift[1]];
                let weight = shape.edge(point, footprint).coverage(0.0);
                let weight = if self.ring.is_some() {
                    ring_coverage(weight)
                } else {
                    weight
                };
                let weight = weight.min(coverage);
                (shape, point, weight)
            }
            PaddingBox::Empty => (self.outer, point, 0.0),
        };
        let inset = if inner_coverage > 0.0 && self.shadow_count > 0 {
            paint_shadows(
                &self.shadows[..self.shadow_count],
                inner,
                inner_point,
                footprint,
                Some(inner_coverage),
            )
        } else {
            CLEAR
        };
        // Split the rounded contour into disjoint samples. Remove covered samples from
        // each band before placing the ring on top to preserve alpha at shared AA edges.
        let inner_weight = inner_coverage - ring_overlap(inner_coverage);
        let inner_fill = scale(src_over(inset, fill), inner_weight);
        let band = (coverage - ring_overlap(coverage) - inner_weight).max(0.0);
        if band == 0.0 {
            return inner_fill;
        }
        let border = self.border.sample(point, self.outer.half);
        if self.padding_fill {
            return std::array::from_fn(|i| inner_fill[i] + border[i] * band);
        }
        let border_coverage = self.dash_period_min.map_or(band, |period_min| {
            band * dash_coverage(point, self.outer, period_min, edge.aa)
        });
        let border_fill = src_over(border, fill);
        std::array::from_fn(|i| {
            inner_fill[i] + border_fill[i] * border_coverage + fill[i] * (band - border_coverage)
        })
    }
}

// A ten-bit coverage lattice is exactly representable in the GPU's half-float
// isolation attachment, including the complementary coverage of the box.
fn ring_coverage(coverage: f32) -> f32 {
    (coverage * 1024.0 + 0.5).floor() / 1024.0
}

impl Ring {
    fn new(data: QuadDecorationView<'_>, snap: Option<PixelSnap>) -> Option<Self> {
        let mut width = finite_length(data.ring_width).max(0.0);
        let mut offset = finite_length(data.ring_offset);
        let color = premultiply(data.ring_color);
        if width == 0.0 || color[3] <= 0.0 {
            return None;
        }
        if let Some([x, y]) = snap.map(PixelSnap::density)
            && x == y
            && x.is_finite()
            && x > 0.0
        {
            let density = f64::from(x);
            let near = (f64::from(offset) * density).round();
            let far = ((f64::from(offset) + f64::from(width)) * density).round();
            let snapped_width = ((far - near).max(1.0) / density) as f32;
            let snapped_offset = (near / density) as f32;
            if finite_length(snapped_width) > 0.0 && (12.0 * snapped_offset).is_finite() {
                width = snapped_width;
                offset = snapped_offset;
            }
        }
        Some(Self {
            width,
            offset,
            color,
        })
    }
}

pub(crate) fn clip_coverage(
    contour: ClipContour<'_>,
    point: [f32; 2],
    pixel_to_local: Footprint,
) -> f32 {
    if let Some(polygon) = contour.polygon() {
        let mut coverage = 1.0_f32;
        for &[nx, ny, offset] in polygon.planes() {
            let normal = [nx, ny];
            let distance = dot(normal, point) + offset;
            coverage = coverage.min(unit(0.5 - distance / normal_width(normal, pixel_to_local)));
            if coverage == 0.0 {
                break;
            }
        }
        return coverage;
    }
    if contour.is_empty() {
        return 0.0;
    }
    if contour.radii == [0.0; 4] {
        if axis_aligned(pixel_to_local) || contour.axes == [false; 2] {
            return if inside_rect(contour.bounds, contour.axes, point) {
                1.0
            } else {
                0.0
            };
        }
        let Rect {
            x,
            y,
            width,
            height,
        } = contour.bounds;
        let local = [point[0] - x, point[1] - y];
        let size = [width, height];
        return (0..2)
            .filter(|&axis| contour.axes[axis])
            .fold(1.0_f32, |coverage, axis| {
                let distance = -local[axis].min(size[axis] - local[axis]);
                let aa = length(pixel_to_local.map(|delta| delta[axis])).max(MIN_AA);
                coverage.min(Edge { distance, aa }.coverage(0.0))
            });
    }
    let shape = RoundBox::from_clip(contour);
    let coverage = shape
        .edge(centered(point, contour.bounds, shape.half), pixel_to_local)
        .coverage(0.0);
    contour.outer_boundary().map_or(coverage, |outer| {
        let shape = RoundBox::from_clip(outer);
        coverage.min(
            shape
                .edge(centered(point, outer.bounds, shape.half), pixel_to_local)
                .coverage(0.0),
        )
    })
}

#[derive(Debug, Clone, Copy)]
struct RoundBox {
    half: [f32; 2],
    radii: Radii,
}

#[derive(Debug, Clone, Copy)]
enum Radii {
    Circular([f32; 4]),
    Elliptical([[f32; 4]; 2]),
}

impl RoundBox {
    fn from_clip(contour: ClipContour<'_>) -> Self {
        let size = [contour.bounds.width, contour.bounds.height];
        let radii = if contour.is_elliptical() {
            let [lr, tb] = contour.insets;
            let [left, right, top, bottom] = [lr, lr >> 16, tb, tb >> 16].map(decode_inset);
            let horizontal = [left, right, right, left];
            let vertical = [top, top, bottom, bottom];
            Radii::Elliptical(fit_ellipses(
                size,
                [
                    std::array::from_fn(|i| (contour.radii[i] - horizontal[i]).max(0.0)),
                    std::array::from_fn(|i| (contour.radii[i] - vertical[i]).max(0.0)),
                ],
            ))
        } else {
            Radii::Circular(contour.radii)
        };
        Self {
            half: size.map(|side| 0.5 * side),
            radii,
        }
    }

    fn edge(self, point: [f32; 2], footprint: Footprint) -> Edge {
        match self.radii {
            Radii::Circular(radii) => round_edge(point, self.half, radii, footprint),
            Radii::Elliptical(radii) => ellipse_edge(point, self.half, radii, footprint),
        }
    }
}

#[derive(Clone, Copy)]
struct Edge {
    distance: f32,
    aa: f32,
}

impl Edge {
    fn coverage(self, outset: f32) -> f32 {
        unit(0.5 - (self.distance - outset) / self.aa)
    }
}

fn corner([x, y]: [f32; 2]) -> usize {
    match (x >= 0.0, y >= 0.0) {
        (false, false) => 0,
        (true, false) => 1,
        (true, true) => 2,
        (false, true) => 3,
    }
}

fn round_edge([x, y]: [f32; 2], [hw, hh]: [f32; 2], radii: [f32; 4], footprint: Footprint) -> Edge {
    let radius = radii[corner([x, y])].min(hw.min(hh));
    let qx = x.abs() - hw + radius;
    let qy = y.abs() - hh + radius;
    let (distance, normal) = if qx > 0.0 && qy > 0.0 {
        let hypotenuse = length([qx, qy]);
        (
            hypotenuse - radius,
            [signed(qx / hypotenuse, x), signed(qy / hypotenuse, y)],
        )
    } else if qx > qy {
        (qx - radius, [1.0, 0.0])
    } else {
        (qy - radius, [0.0, 1.0])
    };
    Edge {
        distance,
        aa: normal_width(normal, footprint),
    }
}

fn ellipse_edge(
    point: [f32; 2],
    half: [f32; 2],
    [rx, ry]: [[f32; 4]; 2],
    footprint: Footprint,
) -> Edge {
    let [w, h] = half.map(|side| 2.0 * side);
    let [x, y] = [point[0] + half[0], point[1] + half[1]];
    let dx = [x, w - x, w - x, x];
    let dy = [y, y, h - y, h - y];
    let mut edge = round_edge(point, half, [0.0; 4], footprint);
    let min_radius = (1e-6 * w.max(h)).max(1e-18);
    for i in 0..4 {
        let [x, y] = [rx[i], ry[i]];
        let [qx, qy] = [x - dx[i], y - dy[i]];
        if !(x > 0.0 && y > 0.0 && qx > 0.0 && qy > 0.0) {
            continue;
        }
        let shortest = x.min(y);
        let (distance, nx, ny) = if shortest <= min_radius {
            // Scale by the short radius before normalizing a thin ellipse's normal.
            let [wx, wy] = [shortest / x, shortest / y];
            let [sx, sy] = [qx * wx, qy * wy];
            let span = sx.max(sy).max(1e-20);
            let [ux, uy] = [sx / span, sy / span];
            let radius = length([ux, uy]);
            let [gx, gy] = [ux * wx, uy * wy];
            let magnitude = length([gx, gy]).max(1e-20);
            (
                (span * radius - shortest) * (radius / magnitude),
                gx / magnitude,
                gy / magnitude,
            )
        } else {
            let [ux, uy] = [qx / x, qy / y];
            let radius = length([ux, uy]);
            let [gx, gy] = [ux / x, uy / y];
            let magnitude = length([gx, gy]);
            (
                radius * (radius - 1.0) / magnitude,
                gx / magnitude,
                gy / magnitude,
            )
        };
        if distance > edge.distance {
            let normal = [
                if i == 1 || i == 2 { nx } else { -nx },
                if i >= 2 { ny } else { -ny },
            ];
            edge = Edge {
                distance,
                aa: normal_width(normal, footprint),
            };
        }
    }
    edge
}

fn fit_ellipses([width, height]: [f32; 2], [x, y]: [[f32; 4]; 2]) -> [[f32; 4]; 2] {
    let span_x = (x[0] + x[1]).max(x[2] + x[3]).max(1e-20);
    let span_y = (y[0] + y[3]).max(y[1] + y[2]).max(1e-20);
    let scale = (width / span_x).min(height / span_y).min(1.0);
    [x, y].map(|axis| axis.map(|radius| radius * scale))
}

fn decode_inset(bits: u32) -> f32 {
    // ClipBox packs nonnegative binary16 insets. Subnormals are multiples of 2^-24.
    let bits = bits & 0xffff;
    if bits < 0x0400 {
        bits as f32 / 16_777_216.0
    } else {
        f32::from_bits((bits << 13) + (112 << 23))
    }
}

fn dash_coverage([x, y]: [f32; 2], shape: RoundBox, min_period: f32, aa: f32) -> f32 {
    let Radii::Circular(radii) = shape.radii else {
        return 1.0;
    };
    let [tl, tr, br, bl] = radii;
    let [hw, hh] = shape.half;
    let [w, h] = [2.0 * hw, 2.0 * hh];
    let lengths = [w - (tl + tr), h - (tr + br), w - (br + bl), h - (bl + tl)];
    let right_start = lengths[0] + FRAC_PI_2 * tr;
    let bottom_start = right_start + lengths[1] + FRAC_PI_2 * br;
    let left_start = bottom_start + lengths[2] + FRAC_PI_2 * bl;
    let starts = [0.0, right_start, bottom_start, left_start];
    let ends = std::array::from_fn::<_, 4, _>(|i| starts[i] + lengths[i]);
    let perimeter = ends[3] + FRAC_PI_2 * tl;
    let c = corner([x, y]);
    let edge = [x.abs() - hw, y.abs() - hh];
    let [qx, qy] = edge.map(|distance| distance + radii[c]);
    let along = if qx > 0.0 && qy > 0.0 {
        let angle = qy.atan2(qx);
        let angle = if c.is_multiple_of(2) {
            angle
        } else {
            FRAC_PI_2 - angle
        };
        ends[(c + 3) % 4] + angle * radii[c]
    } else {
        let [px, py] = [x + hw, y + hh];
        let (side, t) = if edge[1] >= edge[0] {
            if y < 0.0 {
                (0, px - tl)
            } else {
                (2, w - br - px)
            }
        } else if x >= 0.0 {
            (1, py - tr)
        } else {
            (3, h - bl - py)
        };
        starts[side] + t.clamp(0.0, lengths[side])
    };
    let count = (perimeter / min_period).round_ties_even().max(1.0);
    let period = (perimeter / count).max(MIN_AA);
    let phase = ((along / period + 0.5).fract() - 0.5).abs();
    unit(0.5 - (phase - 0.3) * period / aa)
}

fn paint_shadows(
    shadows: &[ResolvedShadow],
    shape: RoundBox,
    point: [f32; 2],
    footprint: Footprint,
    inset_coverage: Option<f32>,
) -> Pixel {
    let mut color = CLEAR;
    for &shadow in shadows {
        if shadow.inset != inset_coverage.is_some()
            || shadow.color.a <= 0.0
            || shadow.color.a.is_nan()
        {
            continue;
        }
        let mask = shadow_mask(shadow, shape, point, footprint);
        let weight = match inset_coverage {
            // A sharp hole and its enclosing padding contour share the same edge coverage.
            Some(coverage) if shadow.blur == 0.0 => (coverage - mask).max(0.0) / coverage,
            Some(_) => 1.0 - mask,
            None => mask,
        };
        color = src_over(scale(premultiply(shadow.color), weight), color);
    }
    color
}

fn shadow_mask(
    shadow: ResolvedShadow,
    shape: RoundBox,
    point: [f32; 2],
    footprint: Footprint,
) -> f32 {
    let outset = shadow
        .spread
        .map(|spread| if shadow.inset { -spread } else { spread });
    let half = std::array::from_fn(|axis| shape.half[axis] + outset[axis]);
    let size = half.map(|side| 2.0 * side);
    if size.iter().any(|&side| side <= 0.0 || !side.is_finite()) {
        return 0.0;
    }
    let point = [point[0] - shadow.offset[0], point[1] - shadow.offset[1]];
    let spread =
        |radii: [f32; 4], axis: usize| radii.map(|radius| (radius + outset[axis]).max(0.0));
    let radii = match shape.radii {
        Radii::Circular(radii) if outset[0] == outset[1] => Radii::Circular(spread(radii, 0)),
        Radii::Circular(radii) => Radii::Elliptical([spread(radii, 0), spread(radii, 1)]),
        Radii::Elliptical([x, y]) => Radii::Elliptical([spread(x, 0), spread(y, 1)]),
    };
    if shadow.blur > 0.0 {
        let radii = match radii {
            Radii::Circular(radii) => radii,
            Radii::Elliptical([x, y]) => std::array::from_fn(|i| x[i].min(y[i])),
        };
        return blurred_box(point, size, radii, shadow.blur);
    }
    let radii = match radii {
        Radii::Elliptical(radii) if outset != [0.0; 2] => {
            Radii::Elliptical(fit_ellipses(size, radii))
        }
        _ => radii,
    };
    RoundBox { half, radii }
        .edge(point, footprint)
        .coverage(0.0)
}

// The same Gaussian approximation and error function used by the SDF quad shader.
fn blurred_box([x, y]: [f32; 2], [w, h]: [f32; 2], radii: [f32; 4], sigma: f32) -> f32 {
    let s = (sigma * SQRT_2).max(MIN_AA);
    let min_edge = w.min(h);
    let radius = radii[corner([x, y])].min(0.5 * min_edge);
    let r0 = length([radius, 1.15 * s]).min(0.5 * min_edge);
    let r1 = length([radius, 2.0 * s]).min(0.5 * min_edge);
    let exponent = 2.0 * r1 / r0.max(MIN_AA);
    let [sx, sy] = [w, h].map(|extent| extent / (2.0 * s));
    let delta = 1.25 * s * ((-sx * sx).exp() - (-sy * sy).exp());
    let [w, h] = [w + delta.min(0.0), h - delta.max(0.0)];
    let peak = (w.max(h) - 0.5 * radius) / (2.0 * s);
    let [qx, qy] = [x.abs() - 0.5 * w + r1, y.abs() - 0.5 * h + r1];
    let major = qx.max(qy).max(0.0);
    let minor = qx.min(qy).max(0.0);
    let mut outer = major;
    if minor > 0.0 {
        let ratio = minor / major;
        if ratio > 0.0 {
            outer *= (1.0 + ratio.powf(exponent)).powf(1.0 / exponent);
        }
    }
    let distance = outer + qx.max(qy).min(0.0) - r1;
    unit(0.5 * erf7(peak) * (erf7((min_edge + distance) / s) - erf7(distance / s)))
}

fn erf7(input: f32) -> f32 {
    let x = input.clamp(-10.0, 10.0) * FRAC_2_SQRT_PI;
    let xx = x * x;
    let y = x + (0.24295 + (0.03395 + 0.0104 * xx) * xx) * x * xx;
    y / (1.0 + y * y).sqrt()
}

#[derive(Debug)]
enum GradientPosition {
    Linear { direction: [f32; 2], span: f32 },
    Radial { center: [f32; 2], radii: [f32; 2] },
    Conic { center: [f32; 2], turns: f32 },
}

impl GradientPosition {
    fn linear(angle: f32, size: [f32; 2]) -> Self {
        let (sin, cos) = finite_length(angle).sin_cos();
        let direction = [cos, sin];
        Self::Linear {
            direction,
            span: dot(direction.map(f32::abs), size).max(MIN_AA),
        }
    }

    fn radial(center: [f32; 2], radius: [f32; 2]) -> Self {
        Self::Radial {
            center: center.map(Self::normalized_coord),
            radii: radius.map(|value| Self::normalized_coord(value).max(MIN_AA)),
        }
    }

    fn conic(center: [f32; 2], start_angle: f32) -> Self {
        Self::Conic {
            center: center.map(Self::normalized_coord),
            turns: (finite_length(start_angle) / TAU).rem_euclid(1.0),
        }
    }

    fn normalized_coord(value: f32) -> f32 {
        if value.is_finite() {
            finite_length(value)
        } else {
            0.5
        }
    }
}

#[derive(Debug, Clone, Copy, Default)]
struct GradientStop {
    offset: f32,
    color: Pixel,
}

#[derive(Debug)]
struct PreparedGradient {
    position: GradientPosition,
    space: GradientColorSpace,
    stops: [GradientStop; MAX_GRADIENT_STOPS],
    count: usize,
    clamp_oklab_rgb: bool,
}

impl PreparedGradient {
    fn new(gradient: GradientView<'_>, size: [f32; 2]) -> Option<Self> {
        let count = gradient.stops().len().min(MAX_GRADIENT_STOPS);
        if count == 0 {
            return None;
        }
        let position = match gradient {
            GradientView::Linear { angle, .. } => GradientPosition::linear(angle, size),
            GradientView::Radial { center, radius, .. } => GradientPosition::radial(center, radius),
            GradientView::Conic {
                center,
                start_angle,
                ..
            } => GradientPosition::conic(center, start_angle),
        };
        let space = gradient.color_space();
        let mut stops = [GradientStop::default(); MAX_GRADIENT_STOPS];
        for (index, stop) in gradient.stops()[..count].iter().enumerate() {
            let stop = GradientStop {
                offset: unit(stop.offset),
                color: gradient_color(stop.color, space),
            };
            // Stable insertion order preserves hard stops at duplicate offsets without allocating.
            let mut index = index;
            while index > 0 && stops[index - 1].offset > stop.offset {
                stops[index] = stops[index - 1];
                index -= 1;
            }
            stops[index] = stop;
        }
        Some(Self {
            position,
            space,
            stops,
            count,
            clamp_oklab_rgb: false,
        })
    }

    fn from_payload(payload: &GpuGradientPayload, size: [f32; 2]) -> Option<Self> {
        let [kind, count, flags, _] = payload.header_packed.to_le_bytes();
        let count = usize::from(count);
        if !(2..=MAX_GRADIENT_STOPS).contains(&count) {
            return None;
        }
        let center = [payload.center_x, payload.center_y];
        let position = match kind {
            0 => GradientPosition::linear(payload.angle_or_from_rad, size),
            1 => GradientPosition::radial(center, [0.5; 2]),
            2 => GradientPosition::conic(center, payload.angle_or_from_rad),
            _ => return None,
        };
        let space = if flags & 1 != 0 {
            GradientColorSpace::Oklab
        } else {
            GradientColorSpace::Linear
        };
        let mut stops = [GradientStop::default(); MAX_GRADIENT_STOPS];
        for (i, stop) in stops[..count].iter_mut().enumerate() {
            let mut color = payload.stop_colors[i];
            let [r, g, b, alpha] = color;
            if space == GradientColorSpace::Oklab && alpha > 0.0 {
                // Oklab conversion takes straight RGB. Weight the converted stop by alpha.
                color = gradient_color(
                    Color::from_linear(r / alpha, g / alpha, b / alpha, alpha),
                    space,
                );
            }
            *stop = GradientStop {
                offset: payload.stop_positions[i],
                color,
            };
        }
        Some(Self {
            position,
            space,
            stops,
            count,
            clamp_oklab_rgb: true,
        })
    }

    fn sample(&self, [x, y]: [f32; 2], [w, h]: [f32; 2]) -> Pixel {
        let amount = match self.position {
            GradientPosition::Linear { direction, span } => 0.5 + dot([x, y], direction) / span,
            GradientPosition::Radial {
                center: [cx, cy],
                radii: [rx, ry],
            } => length([(x / w + 0.5 - cx) / rx, (y / h + 0.5 - cy) / ry]),
            GradientPosition::Conic {
                center: [cx, cy],
                turns,
            } => {
                let [dx, dy] = [(x / w + 0.5 - cx) * w, (y / h + 0.5 - cy) * h];
                if dx == 0.0 && dy == 0.0 {
                    0.0
                } else {
                    let angle = dy.atan2(dx) * TAU.recip() - turns;
                    angle - angle.floor()
                }
            }
        };
        let mut left = self.stops[0];
        let mut color = left.color;
        if amount >= left.offset {
            for &right in &self.stops[1..self.count] {
                if amount < right.offset {
                    color = lerp(
                        left.color,
                        right.color,
                        (amount - left.offset) / (right.offset - left.offset),
                    );
                    break;
                }
                color = right.color;
                left = right;
            }
        }
        let [r, g, b, alpha] = color;
        if self.space == GradientColorSpace::Linear || alpha <= 0.0 {
            return color;
        }
        let rgb = [r, g, b].map(|channel| channel / alpha);
        let [r, g, b] = match self.space {
            GradientColorSpace::Srgb => rgb.map(srgb_to_linear),
            GradientColorSpace::Oklab if self.clamp_oklab_rgb => {
                oklab_to_linear(rgb).map(|channel| channel.max(0.0))
            }
            GradientColorSpace::Oklab => oklab_to_linear(rgb),
            GradientColorSpace::Linear => rgb,
        };
        [r * alpha, g * alpha, b * alpha, alpha]
    }
}

fn gradient_color(color: Color, space: GradientColorSpace) -> Pixel {
    let alpha = unit(color.a);
    if alpha == 0.0 {
        return CLEAR;
    }
    let rgb = [color.r, color.g, color.b].map(|value| if value.is_finite() { value } else { 0.0 });
    let [r, g, b] = match space {
        GradientColorSpace::Linear => rgb,
        GradientColorSpace::Srgb => rgb.map(linear_to_srgb),
        GradientColorSpace::Oklab => linear_to_oklab(rgb),
    };
    [r * alpha, g * alpha, b * alpha, alpha]
}

fn linear_to_oklab([r, g, b]: [f32; 3]) -> [f32; 3] {
    let l = (0.412_221_46 * r + 0.536_332_55 * g + 0.051_445_995 * b).cbrt();
    let m = (0.211_903_5 * r + 0.680_699_5 * g + 0.107_396_96 * b).cbrt();
    let s = (0.088_302_46 * r + 0.281_718_85 * g + 0.629_978_7 * b).cbrt();
    [
        0.210_454_26 * l + 0.793_617_8 * m - 0.004_072_047 * s,
        1.977_998_5 * l - 2.428_592_2 * m + 0.450_593_7 * s,
        0.025_904_037 * l + 0.782_771_77 * m - 0.808_675_77 * s,
    ]
}

fn oklab_to_linear([l, a, b]: [f32; 3]) -> [f32; 3] {
    let [l, m, s] = [
        l + 0.396_337_78 * a + 0.215_803_76 * b,
        l - 0.105_561_346 * a - 0.063_854_17 * b,
        l - 0.089_484_18 * a - 1.291_485_5 * b,
    ]
    .map(|root| root * root * root);
    [
        4.076_741_7 * l - 3.307_711_6 * m + 0.230_969_94 * s,
        -1.268_438 * l + 2.609_757_4 * m - 0.341_319_38 * s,
        -0.004_196_086_3 * l - 0.703_418_6 * m + 1.707_614_7 * s,
    ]
}

#[inline]
fn inside_rect(rect: Rect, [clip_x, clip_y]: [bool; 2], [x, y]: [f32; 2]) -> bool {
    (!clip_x || (x >= rect.x && x < rect.x + rect.width))
        && (!clip_y || (y >= rect.y && y < rect.y + rect.height))
}

fn valid_rect(rect: Rect) -> bool {
    rect.width > 0.0
        && rect.height > 0.0
        && rect.x.is_finite()
        && rect.y.is_finite()
        && (rect.x + rect.width).is_finite()
        && (rect.y + rect.height).is_finite()
}

fn axis_aligned([[xx, xy], [yx, yy]]: Footprint) -> bool {
    (xy == 0.0 && yx == 0.0) || (xx == 0.0 && yy == 0.0)
}

fn centered([x, y]: [f32; 2], rect: Rect, [hw, hh]: [f32; 2]) -> [f32; 2] {
    [x - rect.x - hw, y - rect.y - hh]
}

fn dot([x, y]: [f32; 2], [u, v]: [f32; 2]) -> f32 {
    x * u + y * v
}

fn length([x, y]: [f32; 2]) -> f32 {
    let length = (x * x + y * y).sqrt();
    if length.is_finite() && (length > 0.0 || (x == 0.0 && y == 0.0)) {
        length
    } else {
        x.hypot(y)
    }
}

fn normal_width(normal: [f32; 2], footprint: Footprint) -> f32 {
    length(footprint.map(|step| dot(normal, step))).max(MIN_AA)
}

fn signed(value: f32, source: f32) -> f32 {
    if source >= 0.0 { value } else { -value }
}

fn unit(value: f32) -> f32 {
    if value.is_nan() {
        0.0
    } else {
        value.clamp(0.0, 1.0)
    }
}

fn finite_length(value: f32) -> f32 {
    if (12.0 * value).is_finite() {
        value
    } else {
        0.0
    }
}

#[cfg(test)]
mod tests;
