//! Backend-neutral decorations for an SDF quad.

use smallvec::SmallVec;

use crate::{BorderColors, Color, PixelSnap};

/// Maximum number of shadows painted for one quad.
pub const MAX_BOX_SHADOWS: usize = 8;
/// Maximum number of stops sampled for one gradient.
pub const MAX_GRADIENT_STOPS: usize = 8;

/// How an isolated group combines its premultiplied output with the destination.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Hash)]
pub enum BlendMode {
    /// Composites the source over the destination using source alpha.
    #[default]
    SrcOver,
    /// Multiplies overlapping colors, preserving the contributions outside the overlap.
    Multiply,
    /// Combines the colors using the complements of their channel values.
    Screen,
    /// Adds the premultiplied source and destination RGB channels.
    Additive,
    /// Takes the lower premultiplied RGB value on each channel.
    Darken,
    /// Takes the higher premultiplied RGB value on each channel.
    Lighten,
    /// Subtracts source RGB from destination RGB and preserves destination alpha.
    Subtract,
    /// Keeps the destination scaled by the source alpha.
    DstIn,
}

/// Whether a node paints into an isolated group independent of its surroundings.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub enum Isolation {
    /// Lets the renderer determine whether the group's effects require isolation.
    #[default]
    Auto,
    /// Forces the subtree to paint as a separate group.
    Isolate,
}

/// Pattern painted within the quad's border area.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub enum BorderStyle {
    /// Paint a continuous border.
    #[default]
    Solid,
    /// Repeat dashes along the perimeter of the quad.
    Dashed,
}

/// Box used to clip a quad's background fill.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub enum BackgroundClip {
    /// Extends the fill under the border to the outer contour.
    #[default]
    BorderBox,
    /// Constrains the fill to the inner contour of the painted border.
    PaddingBox,
}

/// Shadow cast by a quad or painted inside it.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct BoxShadow {
    /// Logical displacement `[x, y]` of the shadow.
    pub offset: [f32; 2],
    /// Non-negative Gaussian blur radius in logical pixels. `0.0` produces a crisp shadow or bevel.
    pub blur: f32,
    /// Signed expansion of the shadow shape in logical pixels.
    pub spread: f32,
    /// Straight linear shadow color.
    pub color: Color,
    /// Whether the shadow paints inside the quad's padding contour.
    pub inset: bool,
}

impl BoxShadow {
    /// Resolves a shadow's physical contour before paint. Hard inset strokes
    /// share the border's width rule and keep both edges on the pixel grid.
    pub fn resolve(self, snap: Option<PixelSnap>) -> ResolvedShadow {
        let shadow = self.sanitized();
        let (spread, offset) = snap
            .filter(|_| shadow.inset && shadow.blur == 0.0 && shadow.spread != 0.0)
            .map(|snap| snap.hard_inset(shadow.spread, shadow.offset))
            .filter(|(spread, offset)| spread.iter().chain(offset).all(|v| (12.0 * v).is_finite()))
            .unwrap_or(([shadow.spread; 2], shadow.offset));
        ResolvedShadow {
            offset,
            blur: shadow.blur,
            spread,
            color: shadow.color,
            inset: shadow.inset,
        }
    }

    /// Sanitizes lengths before expanding or uploading the caster geometry.
    pub fn sanitized(self) -> Self {
        let finite = |value: f32| {
            if (12.0 * value).is_finite() {
                value
            } else {
                0.0
            }
        };
        Self {
            offset: self.offset.map(finite),
            blur: finite(self.blur).max(0.0) + 0.0,
            spread: finite(self.spread),
            ..self
        }
    }

    /// Conservative symmetric paint margin, excluding rasterization coverage.
    pub fn outer_outset(self) -> f32 {
        if self.inset || self.color.a.is_nan() || self.color.a <= 0.0 {
            return 0.0;
        }
        let shadow = self.sanitized();
        3.0 * shadow.blur
            + shadow.spread.max(0.0)
            + shadow.offset[0].abs().max(shadow.offset[1].abs())
    }
}

/// Shadow parameters after resolving the contour against the pixel grid.
#[derive(Debug, Clone, Copy, Default)]
pub struct ResolvedShadow {
    /// Resolved logical displacement along X and Y.
    pub offset: [f32; 2],
    /// Gaussian blur radius in logical pixels.
    pub blur: f32,
    /// Resolved signed expansion in logical pixels along X and Y.
    pub spread: [f32; 2],
    /// Straight linear shadow color.
    pub color: Color,
    /// Whether the shadow paints inside the padding contour.
    pub inset: bool,
}

/// Color space used to interpolate between gradient stops.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub enum GradientColorSpace {
    /// Interpolates linear RGB channels.
    #[default]
    Linear,
    /// Interpolates sRGB-encoded RGB channels.
    Srgb,
    /// Interpolates in the perceptual Oklab color space.
    Oklab,
}

/// A color at one position along a gradient.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct GradientStop {
    /// Straight linear color at the stop.
    pub color: Color,
    /// Position along the gradient, normally in `0.0..=1.0`.
    pub offset: f32,
}

/// An authored gradient with owned stops.
pub type Gradient = GradientData<SmallVec<[GradientStop; 4]>>;

/// A gradient borrowing the frame's contiguous stop storage.
pub type GradientView<'a> = GradientData<&'a [GradientStop]>;

/// Gradient geometry parameterized by its owned or borrowed stop storage.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum GradientData<Stops> {
    /// A ramp along an axis across the quad.
    Linear {
        /// Angle in radians, measured from positive X towards positive Y.
        angle: f32,
        /// Colors and positions along the ramp.
        stops: Stops,
        /// Interpolation space for the stop colors.
        color_space: GradientColorSpace,
    },
    /// An elliptical ramp measured outward from a center.
    Radial {
        /// Center in normalized quad coordinates.
        center: [f32; 2],
        /// Radii along X and Y in normalized quad coordinates.
        radius: [f32; 2],
        /// Colors and positions along the ramp.
        stops: Stops,
        /// Interpolation space for the stop colors.
        color_space: GradientColorSpace,
    },
    /// An angular ramp that makes one turn around a center.
    Conic {
        /// Center in normalized quad coordinates.
        center: [f32; 2],
        /// Start angle in radians, measured from positive X towards positive Y.
        start_angle: f32,
        /// Colors and positions around the turn.
        stops: Stops,
        /// Interpolation space for the stop colors.
        color_space: GradientColorSpace,
    },
}

impl<Stops: AsRef<[GradientStop]>> GradientData<Stops> {
    /// Borrows the gradient's stops in their stored order.
    pub fn stops(&self) -> &[GradientStop] {
        match self {
            Self::Linear { stops, .. } | Self::Radial { stops, .. } | Self::Conic { stops, .. } => {
                stops.as_ref()
            }
        }
    }
}

impl<Stops> GradientData<Stops> {
    /// Returns the color space used for interpolation.
    pub fn color_space(&self) -> GradientColorSpace {
        match *self {
            Self::Linear { color_space, .. }
            | Self::Radial { color_space, .. }
            | Self::Conic { color_space, .. } => color_space,
        }
    }

    pub(crate) fn map_stops<'a, Mapped>(
        &'a self,
        map: impl FnOnce(&'a Stops) -> Mapped,
    ) -> GradientData<Mapped> {
        match *self {
            Self::Linear {
                angle,
                ref stops,
                color_space,
            } => GradientData::Linear {
                angle,
                stops: map(stops),
                color_space,
            },
            Self::Radial {
                center,
                radius,
                ref stops,
                color_space,
            } => GradientData::Radial {
                center,
                radius,
                stops: map(stops),
                color_space,
            },
            Self::Conic {
                center,
                start_angle,
                ref stops,
                color_space,
            } => GradientData::Conic {
                center,
                start_angle,
                stops: map(stops),
                color_space,
            },
        }
    }
}

/// Additional paint on a single quad. Colors include their own alpha before subtree opacity.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct QuadDecoration {
    /// Width of the outer ring in logical pixels. A visible quad's ring is clipped to the surface.
    pub ring_width: f32,
    /// Nonnegative gap between the border and ring in logical pixels.
    pub ring_offset: f32,
    /// Straight linear color of the outer ring.
    pub ring_color: Color,
    /// Shadows in paint order. Only the first [`MAX_BOX_SHADOWS`] are rendered.
    pub shadows: SmallVec<[BoxShadow; 2]>,
    /// Replaces the solid fill when present.
    pub gradient: Option<Gradient>,
    /// Pattern filling the border area.
    pub border_style: BorderStyle,
    /// Optional colors for the physical sides of the border.
    pub border_colors: Option<BorderColors>,
    /// Clip for the background fill or gradient.
    pub background_clip: BackgroundClip,
}

/// Additional quad paint borrowing flat frame-local storage.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct QuadDecorationView<'a> {
    /// Outer ring width in logical pixels.
    pub ring_width: f32,
    /// Nonnegative gap between the border and ring in logical pixels.
    pub ring_offset: f32,
    /// Straight linear color of the outer ring.
    pub ring_color: Color,
    /// Shadows in paint order. Only the first [`MAX_BOX_SHADOWS`] are rendered.
    pub shadows: &'a [BoxShadow],
    /// Optional gradient replacing the solid fill.
    pub gradient: Option<GradientView<'a>>,
    /// Pattern filling the border area.
    pub border_style: BorderStyle,
    /// Optional colors for the physical sides of the border.
    pub border_colors: Option<BorderColors>,
    /// Clip for the background fill or gradient.
    pub background_clip: BackgroundClip,
}

impl QuadDecoration {
    /// Borrows the decoration for frame extraction or backend consumption.
    pub fn as_view(&self) -> QuadDecorationView<'_> {
        QuadDecorationView {
            ring_width: self.ring_width,
            ring_offset: self.ring_offset,
            ring_color: self.ring_color,
            shadows: &self.shadows,
            gradient: self
                .gradient
                .as_ref()
                .map(|gradient| gradient.map_stops(SmallVec::as_slice)),
            border_style: self.border_style,
            border_colors: self.border_colors,
            background_clip: self.background_clip,
        }
    }
}
