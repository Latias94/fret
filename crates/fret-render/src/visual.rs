//! Backend-neutral decorations for an SDF quad.

use smallvec::SmallVec;

use crate::{Color, PixelSnap};

pub const MAX_BOX_SHADOWS: usize = 8;
pub const MAX_GRADIENT_STOPS: usize = 8;

/// How an isolated group combines its premultiplied output with the destination.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Hash)]
pub enum BlendMode {
    #[default]
    SrcOver,
    Multiply,
    Screen,
    Additive,
    Darken,
    Lighten,
    Subtract,
    /// Keeps the destination scaled by the source alpha.
    DstIn,
}

/// Whether a node paints into an isolated group independent of its surroundings.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub enum Isolation {
    #[default]
    Auto,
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

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub enum BackgroundClip {
    #[default]
    BorderBox,
    PaddingBox,
}

#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct BoxShadow {
    pub offset: [f32; 2],
    /// Non-negative Gaussian blur radius in logical pixels. `0.0` produces a crisp shadow or bevel.
    pub blur: f32,
    pub spread: f32,
    pub color: Color,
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

#[derive(Debug, Clone, Copy, Default)]
pub struct ResolvedShadow {
    pub offset: [f32; 2],
    pub blur: f32,
    pub spread: [f32; 2],
    pub color: Color,
    pub inset: bool,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub enum GradientColorSpace {
    #[default]
    Linear,
    Srgb,
    Oklab,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct GradientStop {
    pub color: Color,
    pub offset: f32,
}

/// An authored gradient with owned stops.
pub type Gradient = GradientData<SmallVec<[GradientStop; 4]>>;

/// A gradient borrowing the frame's contiguous stop storage.
pub type GradientView<'a> = GradientData<&'a [GradientStop]>;

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum GradientData<Stops> {
    Linear {
        /// Angle in radians, measured from positive X towards positive Y.
        angle: f32,
        stops: Stops,
        color_space: GradientColorSpace,
    },
    Radial {
        /// Center and radii in normalized quad coordinates.
        center: [f32; 2],
        radius: [f32; 2],
        stops: Stops,
        color_space: GradientColorSpace,
    },
    Conic {
        /// Center in normalized quad coordinates.
        center: [f32; 2],
        /// Start angle in radians, measured from positive X towards positive Y.
        start_angle: f32,
        stops: Stops,
        color_space: GradientColorSpace,
    },
}

impl<Stops: AsRef<[GradientStop]>> GradientData<Stops> {
    pub fn stops(&self) -> &[GradientStop] {
        match self {
            Self::Linear { stops, .. } | Self::Radial { stops, .. } | Self::Conic { stops, .. } => {
                stops.as_ref()
            }
        }
    }
}

impl<Stops> GradientData<Stops> {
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
    pub ring_color: Color,
    /// Shadows in paint order. Only the first [`MAX_BOX_SHADOWS`] are rendered.
    pub shadows: SmallVec<[BoxShadow; 2]>,
    /// Replaces the solid fill when present.
    pub gradient: Option<Gradient>,
    pub border_style: BorderStyle,
    pub background_clip: BackgroundClip,
}

/// Additional quad paint borrowing flat frame-local storage.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct QuadDecorationView<'a> {
    pub ring_width: f32,
    pub ring_offset: f32,
    pub ring_color: Color,
    pub shadows: &'a [BoxShadow],
    pub gradient: Option<GradientView<'a>>,
    pub border_style: BorderStyle,
    pub background_clip: BackgroundClip,
}

impl QuadDecoration {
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
            background_clip: self.background_clip,
        }
    }
}
