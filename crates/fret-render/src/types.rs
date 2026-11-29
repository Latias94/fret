//! Core geometry, color, atlas, glyph, and resource handle types.

use bytemuck::{Pod, Zeroable};
use serde::{Deserialize, Serialize};

/// Linear RGBA color stored in `f32` channels (`0.0..=1.0`).
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Default, Pod, Zeroable, Serialize, Deserialize)]
pub struct Color {
    pub r: f32,
    pub g: f32,
    pub b: f32,
    pub a: f32,
}

impl Color {
    pub const TRANSPARENT: Self = Self::from_linear(0.0, 0.0, 0.0, 0.0);
    pub const BLACK: Self = Self::from_linear(0.0, 0.0, 0.0, 1.0);
    pub const WHITE: Self = Self::from_linear(1.0, 1.0, 1.0, 1.0);

    #[inline]
    pub const fn from_linear(r: f32, g: f32, b: f32, a: f32) -> Self {
        Self { r, g, b, a }
    }

    /// Decodes the sRGB color channels. Alpha is already linear.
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

    pub fn from_srgb8(r: u8, g: u8, b: u8, a: u8) -> Self {
        let [r, g, b, a] = [r, g, b, a].map(|value| f32::from(value) / 255.0);
        Self::from_srgb(r, g, b, a)
    }

    pub const fn modulate_alpha(self, opacity: f32) -> Self {
        Self::from_linear(self.r, self.g, self.b, self.a * opacity)
    }

    #[inline]
    pub const fn to_array(self) -> [f32; 4] {
        [self.r, self.g, self.b, self.a]
    }
}

/// Axis-aligned rectangle in surface-local logical pixels.
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Default, Pod, Zeroable)]
pub struct Rect {
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
}

impl Rect {
    #[inline]
    pub const fn new(x: f32, y: f32, width: f32, height: f32) -> Self {
        Self {
            x,
            y,
            width,
            height,
        }
    }

    #[inline]
    pub fn contains(&self, px: f32, py: f32) -> bool {
        px >= self.x && px <= self.x + self.width && py >= self.y && py <= self.y + self.height
    }

    /// The shared area of two rectangles, excluding edge-only contact.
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

    #[inline]
    pub fn translated(self, [x, y]: [f32; 2]) -> Self {
        Self::new(self.x + x, self.y + y, self.width, self.height)
    }

    /// Extends each edge by its outset and the shared padding.
    pub fn outset(self, insets: NineSliceInsets, pad: f32) -> Self {
        let [left, right, top, bottom] =
            [insets.left, insets.right, insets.top, insets.bottom].map(|edge| edge.max(0.0) + pad);
        Self::new(
            self.x - left,
            self.y - top,
            self.width + left + right,
            self.height + top + bottom,
        )
    }
}

/// Per-corner border radii (`top_left`, `top_right`, `bottom_right`, `bottom_left`).
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Default, Pod, Zeroable)]
pub struct Corners {
    pub top_left: f32,
    pub top_right: f32,
    pub bottom_right: f32,
    pub bottom_left: f32,
}

impl Corners {
    #[inline]
    pub const fn all(radius: f32) -> Self {
        Self {
            top_left: radius,
            top_right: radius,
            bottom_right: radius,
            bottom_left: radius,
        }
    }
}

/// Four-sided insets (`left`, `right`, `top`, `bottom`), used for 9-slice sprites and borders.
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Default, Pod, Zeroable)]
pub struct NineSliceInsets {
    pub left: f32,
    pub right: f32,
    pub top: f32,
    pub bottom: f32,
}

impl NineSliceInsets {
    #[inline]
    pub const fn all(v: f32) -> Self {
        Self {
            left: v,
            right: v,
            top: v,
            bottom: v,
        }
    }
}

/// Normalized UV sub-rectangle (`0.0..=1.0`), directly compatible with `tex-packer` atlas regions.
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Pod, Zeroable)]
pub struct UvRect {
    pub u0: f32,
    pub v0: f32,
    pub u1: f32,
    pub v1: f32,
}

impl Default for UvRect {
    fn default() -> Self {
        Self::FULL
    }
}

impl UvRect {
    pub const FULL: Self = Self {
        u0: 0.0,
        v0: 0.0,
        u1: 1.0,
        v1: 1.0,
    };
}

/// Opaque caller-managed texture or atlas handle (including zero-copy 3D viewport textures).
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
    #[default]
    Straight,
    Premultiplied,
}

/// Opaque caller-managed custom WGSL UI material handle.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct MaterialId(pub u32);

/// Opaque font/glyph handle emitted inside a glyph run.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct GlyphKey {
    pub font_id: u32,
    pub glyph_id: u16,
    /// Physical font size in sixteenths of a pixel, before local transforms.
    pub size_px_q4: u16,
}

/// Positioned glyph instance in logical coordinates.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PositionedGlyph {
    pub key: GlyphKey,
    pub x: f32,
    pub y: f32,
}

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
