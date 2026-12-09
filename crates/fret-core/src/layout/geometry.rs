//! Geometry and constraint values shared with host measurement callbacks.
#![deny(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

/// A width and height in the same coordinate space.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub struct Size<T> {
    /// Horizontal extent.
    pub width: T,
    /// Vertical extent.
    pub height: T,
}

impl<T> Size<T> {
    /// Maps each axis independently.
    pub fn map<U>(self, mut f: impl FnMut(T) -> U) -> Size<U> {
        Size {
            width: f(self.width),
            height: f(self.height),
        }
    }
}

impl Size<f32> {
    /// Two zero extents.
    pub const ZERO: Self = Self {
        width: 0.0,
        height: 0.0,
    };
    /// Creates a size in logical pixels.
    pub const fn new(width: f32, height: f32) -> Self {
        Self { width, height }
    }
}

impl<T> Size<Option<T>> {
    /// Two unspecified extents.
    pub const NONE: Self = Self {
        width: None,
        height: None,
    };
}

impl<T> Size<T> {
    pub(super) fn from_solver(taffy::Size { width, height }: taffy::Size<T>) -> Self {
        Self { width, height }
    }

    pub(super) fn into_solver(self) -> taffy::Size<T> {
        taffy::Size {
            width: self.width,
            height: self.height,
        }
    }
}

/// The four physical edges of a box.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub struct Edges<T> {
    /// Left edge.
    pub left: T,
    /// Right edge.
    pub right: T,
    /// Top edge.
    pub top: T,
    /// Bottom edge.
    pub bottom: T,
}

impl<T> Edges<T> {
    /// Maps each edge independently.
    pub fn map<U>(self, mut f: impl FnMut(T) -> U) -> Edges<U> {
        Edges {
            left: f(self.left),
            right: f(self.right),
            top: f(self.top),
            bottom: f(self.bottom),
        }
    }
}

impl Edges<f32> {
    /// Four zero edges.
    pub const fn zero() -> Self {
        Self {
            left: 0.0,
            right: 0.0,
            top: 0.0,
            bottom: 0.0,
        }
    }
}

impl<T> std::ops::Add for Edges<T>
where
    T: std::ops::Add<Output = T>,
{
    type Output = Self;

    fn add(self, rhs: Self) -> Self {
        Self {
            left: self.left + rhs.left,
            right: self.right + rhs.right,
            top: self.top + rhs.top,
            bottom: self.bottom + rhs.bottom,
        }
    }
}

impl<T> Edges<T> {
    pub(super) fn from_solver(
        taffy::Rect {
            left,
            right,
            top,
            bottom,
        }: taffy::Rect<T>,
    ) -> Self {
        Self {
            left,
            right,
            top,
            bottom,
        }
    }

    pub(super) fn into_solver(self) -> taffy::Rect<T> {
        let Self {
            left,
            right,
            top,
            bottom,
        } = self;
        taffy::Rect {
            left,
            right,
            top,
            bottom,
        }
    }
}

/// Start and end positions on one axis.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub struct Line<T> {
    /// Start position.
    pub start: T,
    /// End position.
    pub end: T,
}

/// Space supplied to a leaf's content measurement.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum AvailableSpace {
    /// A finite limit in logical pixels.
    Definite(f32),
    /// The smallest intrinsic contribution.
    MinContent,
    /// The largest intrinsic contribution.
    MaxContent,
}

impl AvailableSpace {
    /// Returns the supplied limit if the axis is definite.
    pub const fn into_option(self) -> Option<f32> {
        match self {
            Self::Definite(value) => Some(value),
            Self::MinContent | Self::MaxContent => None,
        }
    }

    /// Whether the axis carries a definite limit.
    pub const fn is_definite(self) -> bool {
        matches!(self, Self::Definite(_))
    }

    pub(super) fn from_solver(space: taffy::AvailableSpace) -> Self {
        match space {
            taffy::AvailableSpace::Definite(value) => Self::Definite(value),
            taffy::AvailableSpace::MinContent => Self::MinContent,
            taffy::AvailableSpace::MaxContent => Self::MaxContent,
        }
    }
}
