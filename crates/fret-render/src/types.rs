//! Core geometry, color, atlas, glyph, and resource handle types.

use bytemuck::{Pod, Zeroable};
use serde::{Deserialize, Serialize};

/// Linear RGB color with straight alpha.
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Default, Pod, Zeroable, Serialize, Deserialize)]
pub struct Color {
    /// Linear red channel.
    pub r: f32,
    /// Linear green channel.
    pub g: f32,
    /// Linear blue channel.
    pub b: f32,
    /// Opacity, from `0.0` to `1.0`.
    pub a: f32,
}

impl Color {
    /// Transparent black.
    pub const TRANSPARENT: Self = Self::from_linear(0.0, 0.0, 0.0, 0.0);
    /// Opaque black.
    pub const BLACK: Self = Self::from_linear(0.0, 0.0, 0.0, 1.0);
    /// Opaque white at unit intensity.
    pub const WHITE: Self = Self::from_linear(1.0, 1.0, 1.0, 1.0);

    /// Stores the supplied linear RGB and straight alpha channel values.
    #[inline]
    #[must_use]
    pub const fn from_linear(r: f32, g: f32, b: f32, a: f32) -> Self {
        Self { r, g, b, a }
    }

    /// Decodes the sRGB color channels. Alpha is already linear.
    #[must_use]
    pub fn from_srgb(r: f32, g: f32, b: f32, a: f32) -> Self {
        fn decode(channel: f32) -> f32 {
            if channel <= 0.04045 {
                channel / 12.92
            } else {
                ((channel + 0.055) / 1.055).powf(2.4)
            }
        }
        Self::from_linear(decode(r), decode(g), decode(b), a)
    }

    /// Decodes byte RGB as sRGB and scales alpha from `0..=255` to `0.0..=1.0`.
    #[must_use]
    pub fn from_srgb8(r: u8, g: u8, b: u8, a: u8) -> Self {
        let [r, g, b, a] = [r, g, b, a].map(|value| f32::from(value) / 255.0);
        Self::from_srgb(r, g, b, a)
    }

    /// Decodes a `#RGB`, `#RGBA`, `#RRGGBB`, or `#RRGGBBAA` sRGB color.
    pub fn from_hex(text: &str) -> Option<Self> {
        let hex = text.strip_prefix('#')?;
        if !matches!(hex.len(), 3 | 4 | 6 | 8) || !hex.bytes().all(|byte| byte.is_ascii_hexdigit())
        {
            return None;
        }
        let value = u32::from_str_radix(hex, 16).ok()?;
        let [r, g, b, a] = match hex.len() {
            3 | 4 => {
                let rgba = if hex.len() == 3 {
                    value << 4 | 0xf
                } else {
                    value
                };
                [12, 8, 4, 0].map(|shift| (((rgba >> shift) & 0xf) * 17) as u8)
            }
            6 => (value << 8 | 0xff).to_be_bytes(),
            _ => value.to_be_bytes(),
        };
        Some(Self::from_srgb8(r, g, b, a))
    }

    /// Applies the `opacity` multiplier to the alpha channel only.
    #[must_use]
    pub const fn modulate_alpha(self, opacity: f32) -> Self {
        Self::from_linear(self.r, self.g, self.b, self.a * opacity)
    }

    /// Returns the channels in `[red, green, blue, alpha]` order.
    #[inline]
    #[must_use]
    pub const fn to_array(self) -> [f32; 4] {
        [self.r, self.g, self.b, self.a]
    }
}

/// Axis-aligned rectangle in the caller's coordinate space.
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Default, Pod, Zeroable, Serialize, Deserialize)]
pub struct Rect {
    /// Left edge in the current coordinate space.
    pub x: f32,
    /// Top edge in the current coordinate space.
    pub y: f32,
    /// Width along the X axis.
    pub width: f32,
    /// Height along the Y axis.
    pub height: f32,
}

impl Rect {
    /// Constructs a rectangle from its top-left corner and size.
    #[inline]
    #[must_use]
    pub const fn new(x: f32, y: f32, width: f32, height: f32) -> Self {
        Self {
            x,
            y,
            width,
            height,
        }
    }

    pub(crate) fn enclosing(min: [f64; 2], max: [f64; 2]) -> Option<Self> {
        fn axis(min: f64, max: f64) -> Option<(f32, f32)> {
            let (mut start, mut end) = (min as f32, max as f32);
            if !start.is_finite() || !end.is_finite() || min > max {
                return None;
            }
            if f64::from(start) > min {
                start = start.next_down();
            }
            if f64::from(end) < max {
                end = end.next_up();
            }
            let mut span = end - start;
            if start + span < end {
                span = span.next_up();
            }
            (span.is_finite() && (start + span).is_finite()).then_some((start, span))
        }
        let (x, width) = axis(min[0], max[0])?;
        let (y, height) = axis(min[1], max[1])?;
        Some(Self::new(x, y, width, height))
    }

    /// Bounds both rectangles with outward rounding. Returns `None` if the
    /// result cannot be represented as a finite rectangle.
    #[must_use]
    pub fn bounding_union(self, other: Self) -> Option<Self> {
        let edges = |rect: Self| {
            let [x, y, width, height] = [rect.x, rect.y, rect.width, rect.height].map(f64::from);
            ([x, y], [x + width, y + height])
        };
        let (a_min, a_max) = edges(self);
        let (b_min, b_max) = edges(other);
        if ![a_min, a_max, b_min, b_max]
            .into_iter()
            .flatten()
            .all(f64::is_finite)
        {
            return None;
        }
        Self::enclosing(
            std::array::from_fn(|axis| a_min[axis].min(b_min[axis])),
            std::array::from_fn(|axis| a_max[axis].max(b_max[axis])),
        )
    }

    /// Tests whether the point is inside the rectangle, including each edge.
    #[inline]
    #[must_use]
    pub fn contains(&self, px: f32, py: f32) -> bool {
        px >= self.x && px <= self.x + self.width && py >= self.y && py <= self.y + self.height
    }

    /// The shared area of two rectangles, excluding edge-only contact.
    #[must_use]
    pub fn intersection(self, other: Self) -> Option<Self> {
        if !(self.x.is_finite()
            && self.y.is_finite()
            && self.width.is_finite()
            && self.height.is_finite()
            && other.x.is_finite()
            && other.y.is_finite()
            && other.width.is_finite()
            && other.height.is_finite())
        {
            return None;
        }
        let x = self.x.max(other.x);
        let y = self.y.max(other.y);
        let width = (self.x + self.width).min(other.x + other.width) - x;
        let height = (self.y + self.height).min(other.y + other.height) - y;
        (width > 0.0 && height > 0.0).then_some(Self::new(x, y, width, height))
    }

    /// Translates the rectangle by the supplied offset.
    #[inline]
    #[must_use]
    pub fn translated(self, [x, y]: [f32; 2]) -> Self {
        Self::new(self.x + x, self.y + y, self.width, self.height)
    }

    /// Extends each edge by its outset and the shared padding.
    #[must_use]
    pub fn outset(self, insets: BorderWidths, pad: f32) -> Self {
        let [left, right, top, bottom] = insets.0.map(|edge| edge.max(0.0) + pad);
        Self::new(
            self.x - left,
            self.y - top,
            self.width + left + right,
            self.height + top + bottom,
        )
    }
}

/// Column-major affine transform in surface-local logical pixels.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Affine2d([[f32; 2]; 3]);

impl Affine2d {
    /// Identity transform.
    pub const IDENTITY: Self = Self([[1.0, 0.0], [0.0, 1.0], [0.0; 2]]);

    /// Takes the transformed unit X and Y axes followed by the origin's translation.
    #[must_use]
    pub const fn from_cols(x: [f32; 2], y: [f32; 2], translation: [f32; 2]) -> Self {
        Self([x, y, translation])
    }

    /// Returns the two basis columns followed by the translation as six scalars.
    #[must_use]
    pub const fn to_cols_array(self) -> [f32; 6] {
        let [[a, b], [c, d], [e, f]] = self.0;
        [a, b, c, d, e, f]
    }

    /// Creates a translation by `[x, y]` logical units.
    #[must_use]
    pub const fn translation(offset: [f32; 2]) -> Self {
        Self([[1.0, 0.0], [0.0, 1.0], offset])
    }

    /// Maps a point through the affine transform.
    #[must_use]
    pub fn point(self, [x, y]: [f32; 2]) -> [f32; 2] {
        let [[a, b], [c, d], [e, f]] = self.0;
        [a * x + c * y + e, b * x + d * y + f]
    }

    /// Embeds the transform in a column-major 4×4 matrix acting on the XY plane.
    #[must_use]
    pub fn matrix(self) -> [[f32; 4]; 4] {
        let [[a, b], [c, d], [e, f]] = self.0;
        [
            [a, b, 0.0, 0.0],
            [c, d, 0.0, 0.0],
            [0.0, 0.0, 1.0, 0.0],
            [e, f, 0.0, 1.0],
        ]
    }

    /// Composes two transforms by applying `rhs` first, then `self`.
    #[must_use]
    pub fn compose(self, rhs: Self) -> Self {
        let [[a, b], [c, d], _] = self.0;
        let [x, y, t] = rhs.0;
        let vector = |[x, y]: [f32; 2]| [a * x + c * y, b * x + d * y];
        Self([vector(x), vector(y), self.point(t)])
    }

    /// Inverts the transform when the determinant magnitude meets `min_det` and the inverse is finite.
    #[must_use]
    pub fn inverse(self, min_det: f32) -> Option<Self> {
        let [[a, b], [c, d], t] = self.0;
        let det = a * d - b * c;
        if !det.is_finite() || det == 0.0 || det.abs() < min_det {
            return None;
        }
        let mut inverse = Self([[d / det, -b / det], [-c / det, a / det], [0.0; 2]]);
        inverse.0[2] = inverse.point(t.map(|f| -f));
        let finite = inverse.0.into_iter().flatten().all(f32::is_finite);
        finite.then_some(inverse)
    }
    /// Returns axis-aligned bounds for the transformed rectangle.
    #[must_use]
    pub fn bounds(self, r: Rect) -> Rect {
        let [[a, b], [c, d], _] = self.0;
        let [x, y] = self.point([r.x, r.y]);
        let axis = |origin, u: f32, v: f32| (origin + u.min(0.0) + v.min(0.0), u.abs() + v.abs());
        let (left, width) = axis(x, a * r.width, c * r.height);
        let (top, height) = axis(y, b * r.width, d * r.height);
        Rect::new(left, top, width, height)
    }
}

/// Per-corner border radii (`top_left`, `top_right`, `bottom_right`, `bottom_left`).
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Default, Pod, Zeroable, Serialize, Deserialize)]
pub struct Corners {
    /// Top-left radius in logical pixels.
    pub top_left: f32,
    /// Top-right radius in logical pixels.
    pub top_right: f32,
    /// Bottom-right radius in logical pixels.
    pub bottom_right: f32,
    /// Bottom-left radius in logical pixels.
    pub bottom_left: f32,
}

impl Corners {
    /// Uses the same radius at every corner.
    #[inline]
    #[must_use]
    pub const fn all(radius: f32) -> Self {
        Self {
            top_left: radius,
            top_right: radius,
            bottom_right: radius,
            bottom_left: radius,
        }
    }
}

/// Visual border widths in logical pixels, ordered left, right, top, bottom.
#[repr(transparent)]
#[derive(Debug, Clone, Copy, PartialEq, Default, Pod, Zeroable, Serialize, Deserialize)]
pub struct BorderWidths(pub [f32; 4]);

impl BorderWidths {
    /// Uses the same width on all four sides.
    #[must_use]
    pub const fn all(width: f32) -> Self {
        Self([width; 4])
    }

    /// Replaces negative or non-finite widths with zero.
    #[must_use]
    pub fn sanitized(self) -> Self {
        Self(self.0.map(|width| {
            if width.is_finite() {
                width.max(0.0)
            } else {
                0.0
            }
        }))
    }
}

/// Straight linear border colors in physical left, right, top, bottom order.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct BorderColors {
    /// Left edge color.
    pub left: Color,
    /// Right edge color.
    pub right: Color,
    /// Top edge color.
    pub top: Color,
    /// Bottom edge color.
    pub bottom: Color,
}

impl BorderColors {
    /// Uses the same color on all four sides.
    #[must_use]
    pub const fn uniform(color: Color) -> Self {
        Self {
            left: color,
            right: color,
            top: color,
            bottom: color,
        }
    }

    /// Whether all four sides have the same color.
    #[must_use]
    pub fn is_uniform(self) -> bool {
        self.left == self.right && self.left == self.top && self.left == self.bottom
    }

    /// Whether any side has positive alpha.
    #[must_use]
    pub fn any_visible(self) -> bool {
        self.to_array().into_iter().any(|color| color.a > 0.0)
    }

    /// Returns the colors in the same physical order as [`BorderWidths`].
    #[must_use]
    pub const fn to_array(self) -> [Color; 4] {
        [self.left, self.right, self.top, self.bottom]
    }
}

/// Size the sampled image within its destination rectangle.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
#[repr(u8)]
pub enum TextureFit {
    /// Stretch to the destination on both axes.
    #[default]
    Fill = 0,
    /// Center the entire image while preserving its aspect ratio.
    Contain = 1,
    /// Center the image while preserving its aspect ratio and covering the destination.
    Cover = 2,
    /// Center at natural size or shrink to contain the image if it is too large.
    ScaleDown = 3,
}

impl TextureFit {
    /// Computes the image rectangle. `Cover` can extend past `bounds` and needs a
    /// clip to the destination. `source` is the size of the sampled region in texels.
    #[must_use]
    pub fn fit_rect(self, bounds: Rect, source: [f32; 2]) -> Rect {
        if source.into_iter().any(|v| !v.is_finite() || v <= 0.0) {
            return bounds;
        }
        let [w, h] = source.map(f64::from);
        let [x, y] = [f64::from(bounds.width) / w, f64::from(bounds.height) / h];
        let scale = match self {
            Self::Contain => x.min(y),
            Self::Cover => x.max(y),
            Self::ScaleDown => x.min(y).min(1.0),
            Self::Fill => return bounds,
        };
        let [width, height] = [(w * scale) as f32, (h * scale) as f32];
        Rect::new(
            bounds.x + (bounds.width - width) * 0.5,
            bounds.y + (bounds.height - height) * 0.5,
            width,
            height,
        )
    }
}

/// Per-draw filtering for a sampled texture.
#[repr(u8)]
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub enum TextureSampling {
    /// Use the texture's registered sampler, normally configured for linear filtering.
    #[default]
    Linear = 0,
    /// Select the nearest texel from the base level.
    Nearest = 1,
}

/// Four-sided source insets (`left`, `right`, `top`, `bottom`) for 9-slice sprites.
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Pod, Zeroable, Serialize, Deserialize)]
pub struct NineSliceInsets {
    /// Left inset in source texels.
    pub left: f32,
    /// Right inset in source texels.
    pub right: f32,
    /// Top inset in source texels.
    pub top: f32,
    /// Bottom inset in source texels.
    pub bottom: f32,
    /// Source texels per logical pixel for a 9-slice sprite. Defaults to 1.0.
    #[serde(default = "NineSliceInsets::unit_scale")]
    pub inset_scale: f32,
}

impl Default for NineSliceInsets {
    fn default() -> Self {
        Self::all(0.0)
    }
}

impl NineSliceInsets {
    const fn unit_scale() -> f32 {
        1.0
    }

    /// Uses one source texel width on all four sides, with unit inset scale.
    #[inline]
    #[must_use]
    pub const fn all(v: f32) -> Self {
        Self::from_array([v; 4])
    }

    /// Constructs insets from left, right, top, and bottom source texel widths.
    #[must_use]
    pub const fn from_array([left, right, top, bottom]: [f32; 4]) -> Self {
        Self {
            left,
            right,
            top,
            bottom,
            inset_scale: Self::unit_scale(),
        }
    }

    /// Returns left, right, top, and bottom source texel widths.
    #[must_use]
    pub const fn to_array(self) -> [f32; 4] {
        [self.left, self.right, self.top, self.bottom]
    }

    /// Replaces invalid widths with zero and an invalid scale with one texel per logical pixel.
    /// Clamps finite inputs to keep shader reciprocals in the normal floating-point range.
    #[must_use]
    pub fn sanitized(self) -> Self {
        let max = f32::MIN_POSITIVE.recip();
        let [left, right, top, bottom] =
            [self.left, self.right, self.top, self.bottom].map(|width| {
                if width.is_finite() {
                    width.clamp(0.0, max)
                } else {
                    0.0
                }
            });
        let inset_scale = if self.inset_scale.is_finite() && self.inset_scale > 0.0 {
            self.inset_scale.clamp(f32::MIN_POSITIVE, max)
        } else {
            Self::unit_scale()
        };
        Self {
            left,
            right,
            top,
            bottom,
            inset_scale,
        }
    }
}

/// Normalized UV sub-rectangle (`0.0..=1.0`), directly compatible with `tex-packer` atlas regions.
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Pod, Zeroable, Serialize, Deserialize)]
pub struct UvRect {
    /// U coordinate at the destination's left edge.
    pub u0: f32,
    /// V coordinate at the destination's top edge.
    pub v0: f32,
    /// U coordinate at the destination's right edge.
    pub u1: f32,
    /// V coordinate at the destination's bottom edge.
    pub v1: f32,
}

impl Default for UvRect {
    fn default() -> Self {
        Self::FULL
    }
}

impl UvRect {
    /// The full texture, from `(0, 0)` to `(1, 1)`.
    pub const FULL: Self = Self {
        u0: 0.0,
        v0: 0.0,
        u1: 1.0,
        v1: 1.0,
    };

    /// Size of this region in texels, including mirrored or repeated UVs.
    #[must_use]
    pub fn texel_extent(self, [width, height]: [u32; 2]) -> [f32; 2] {
        [
            (self.u1 - self.u0).abs() * width as f32,
            (self.v1 - self.v0).abs() * height as f32,
        ]
    }
}

/// Opaque caller-managed texture or atlas handle (including zero-copy 3D viewport textures).
/// Zero denotes a pending texture in retained UI.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub struct TextureId(pub u32);

/// RGB transfer of the values returned by sampling an external texture view.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ColorTransfer {
    /// Linear samples, including samples decoded by an sRGB texture view.
    #[default]
    Linear,
    /// sRGB-encoded samples from a view that does not perform hardware decoding.
    Srgb,
}

/// Whether the sampled RGB is associated with its alpha channel.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum AlphaMode {
    /// RGB channels are stored independently of alpha.
    #[default]
    Straight,
    /// RGB channels have already been multiplied by alpha.
    Premultiplied,
}

/// Opaque caller-managed custom WGSL UI material handle.
/// Zero denotes a pending material in retained UI.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub struct MaterialId(pub u32);

/// Opaque font/glyph handle emitted inside a glyph run.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct GlyphKey {
    /// Font instance ID within the draw list's font scope.
    pub font_id: u32,
    /// Glyph index within the font face.
    pub glyph_id: u16,
    /// Physical font size in sixteenths of a pixel, before local transforms.
    pub size_px_q4: u16,
}

/// Positioned glyph instance in logical coordinates.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PositionedGlyph {
    /// The glyph, font instance, and raster size.
    pub key: GlyphKey,
    /// Horizontal pen position in logical pixels.
    pub x: f32,
    /// Vertical pen position in logical pixels.
    pub y: f32,
}

/// Per-glyph linear RGBA scales. Alpha applies to every pass sharing the glyph slice.
/// RGB applies to the fill so an authored shadow or stroke retains its own ink.
#[derive(Debug, Clone, Copy, PartialEq, Pod, Zeroable)]
#[repr(C)]
pub struct GlyphModulation {
    /// Multipliers in `[red, green, blue, alpha]` order.
    pub color_scale: [f32; 4],
}

impl GlyphModulation {
    /// Unit multipliers that preserve every channel.
    pub const IDENTITY: Self = Self {
        color_scale: [1.0; 4],
    };

    /// Scales alpha for every pass and RGB for the fill pass.
    pub fn apply(self, color: Color, fill: bool) -> Color {
        let [red, green, blue, alpha] = self.color_scale;
        let color = color.modulate_alpha(alpha);
        if fill {
            Color::from_linear(color.r * red, color.g * green, color.b * blue, color.a)
        } else {
            color
        }
    }
}

impl Default for GlyphModulation {
    fn default() -> Self {
        Self::IDENTITY
    }
}

const _: () = assert!(size_of::<GlyphModulation>() == 16);

#[cfg(test)]
mod tests {
    use super::{Color, Rect};

    #[test]
    fn srgb_constructors_decode_channels_and_keep_alpha_linear() {
        let color = Color::from_srgb8(128, 0, 255, 128);
        assert!((color.r - 0.215_860_5).abs() < 1e-6);
        assert_eq!(color.to_array()[1..], [0.0, 1.0, 128.0 / 255.0]);
        assert_eq!(Color::from_srgb(0.04, 0.0, 0.0, 1.0).r, 0.04 / 12.92);
        assert_eq!(Color::from_linear(2.0, 0.0, 0.0, 1.0).r, 2.0);
    }

    #[test]
    fn rect_intersection_rejects_non_finite_coordinates() {
        let valid = Rect::new(0.0, 0.0, 10.0, 10.0);
        assert_eq!(
            valid.intersection(Rect::new(f32::NAN, 0.0, 10.0, 10.0)),
            None
        );
        assert_eq!(
            Rect::new(0.0, 0.0, f32::INFINITY, 10.0).intersection(valid),
            None
        );
        assert_eq!(
            valid.intersection(Rect::new(4.0, 5.0, 10.0, 10.0)),
            Some(Rect::new(4.0, 5.0, 6.0, 5.0))
        );
    }
}
