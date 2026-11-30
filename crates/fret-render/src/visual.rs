//! Backend-neutral decorations for an SDF quad.

use crate::Color;

/// How an isolated group combines its premultiplied output with the destination.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Hash)]
pub enum BlendMode {
    #[default]
    SrcOver,
    Multiply,
    Screen,
    Additive,
}

/// Whether a node paints into an isolated group independent of its surroundings.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub enum Isolation {
    #[default]
    Auto,
    Isolate,
}

/// Pattern painted within the quad's border area.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum BorderStyle {
    /// Paint a continuous border.
    #[default]
    Solid,
    /// Repeat dashes along the perimeter of the quad.
    Dashed,
}

/// Two-stop fill interpolated between the extreme projections of the quad.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LinearGradient {
    /// Angle in radians, measured from positive X towards positive Y.
    pub angle: f32,
    pub start: Color,
    pub end: Color,
}

/// Additional paint on a single quad. Colors include their own alpha before subtree opacity.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct QuadDecoration {
    /// One physical pixel of highlight along the top inner contour.
    pub rim_color: Color,
    /// Width of the outer ring in logical pixels. A visible quad's ring is clipped to the surface.
    pub ring_width: f32,
    /// Nonnegative gap between the border and ring in logical pixels.
    pub ring_offset: f32,
    pub ring_color: Color,
    /// Translation of the shadow caster in logical pixels.
    pub shadow_offset: [f32; 2],
    /// Outset of the outer shadow or inset of the hole in an inset shadow.
    pub shadow_spread: f32,
    /// Color of the ambient shadow. Transparent disables the ambient and contact shadows.
    pub shadow_color: Color,
    /// Replaces the solid fill when present.
    pub gradient: Option<LinearGradient>,
    pub border_style: BorderStyle,
}

impl Default for QuadDecoration {
    fn default() -> Self {
        Self {
            rim_color: Color::TRANSPARENT,
            ring_width: 0.0,
            ring_offset: 0.0,
            ring_color: Color::TRANSPARENT,
            shadow_offset: [0.0; 2],
            shadow_spread: 0.0,
            shadow_color: Color::from_linear(0.0, 0.0, 0.0, 0.5),
            gradient: None,
            border_style: BorderStyle::Solid,
        }
    }
}
