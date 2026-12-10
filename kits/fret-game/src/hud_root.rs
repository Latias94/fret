//! Safe-area and anchor geometry in surface-local logical pixels.

use fret_core::{
    NodeId, UiTree,
    layout::{AxisSizing, EdgeInsets, Edges, Length, Position, ViewportMetrics},
};
use fret_render::Rect;

use crate::valid_rect;

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct HudRoot {
    max_aspect: f32,
}

impl Default for HudRoot {
    fn default() -> Self {
        Self {
            max_aspect: 16.0 / 9.0,
        }
    }
}

impl HudRoot {
    /// Creates a HUD with the given maximum width-to-height ratio.
    pub fn new(max_aspect: f32) -> Option<Self> {
        (max_aspect.is_finite() && max_aspect > 0.0).then_some(Self { max_aspect })
    }

    /// Fits the HUD inside the platform safe area. It stays centered horizontally on the
    /// viewport when there is room, and shifts inward as needed to clear asymmetric insets.
    pub fn safe_rect(self, viewport: Rect, platform_insets: Edges<f32>) -> Option<Rect> {
        let safe = inset_rect(viewport, platform_insets)?;
        let width = safe.width.min(safe.height * self.max_aspect);
        let centered = (viewport.width - width) * 0.5 - (safe.x - viewport.x);
        let x = safe.x + centered.clamp(0.0, safe.width - width);
        let rect = Rect::new(x, safe.y, width, safe.height);
        (width > 0.0 && valid_rect(rect)).then_some(rect)
    }

    pub fn safe_rect_for_viewport(self, viewport: ViewportMetrics) -> Option<Rect> {
        let [width, height] = viewport.size;
        self.safe_rect(Rect::new(0.0, 0.0, width, height), viewport.safe_area)
    }

    /// Places the HUD content in its containing pane. Supply that pane's logical size
    /// and safe insets before layout, and update them when the pane or platform resizes.
    pub fn apply_layout(
        self,
        tree: &mut UiTree,
        content: NodeId,
        pane: ViewportMetrics,
    ) -> Option<Rect> {
        let safe = self.safe_rect_for_viewport(pane)?;
        tree.node_mut(content)
            .ok()?
            .edit_style(|style| {
                style.position = Position::Absolute;
                style.inset = EdgeInsets {
                    left: Some(Length::Px(safe.x)),
                    top: Length::Px(safe.y),
                    ..EdgeInsets::default()
                };
                style.w = Some(AxisSizing::Length(Length::Px(safe.width)));
                style.h = Some(AxisSizing::Length(Length::Px(safe.height)));
            })
            .ok()?;
        Some(safe)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HudAnchor {
    TopLeft,
    TopCenter,
    TopRight,
    CenterLeft,
    Center,
    CenterRight,
    BottomLeft,
    BottomCenter,
    BottomRight,
}

impl HudAnchor {
    /// Places a rectangle inside the HUD safe area after applying margins. Oversized content
    /// is clamped to the available size.
    pub fn place(self, safe: Rect, size: [f32; 2], margins: Edges<f32>) -> Option<Rect> {
        let area = inset_rect(safe, margins)?;
        let [width, height] = size;
        if ![width, height]
            .into_iter()
            .all(|size| size.is_finite() && size > 0.0)
        {
            return None;
        }
        let width = width.min(area.width);
        let height = height.min(area.height);
        let x = match self {
            Self::TopLeft | Self::CenterLeft | Self::BottomLeft => 0.0,
            Self::TopCenter | Self::Center | Self::BottomCenter => (area.width - width) * 0.5,
            Self::TopRight | Self::CenterRight | Self::BottomRight => area.width - width,
        };
        let y = match self {
            Self::TopLeft | Self::TopCenter | Self::TopRight => 0.0,
            Self::CenterLeft | Self::Center | Self::CenterRight => (area.height - height) * 0.5,
            Self::BottomLeft | Self::BottomCenter | Self::BottomRight => area.height - height,
        };
        let rect = Rect::new(area.x + x, area.y + y, width, height);
        valid_rect(rect).then_some(rect)
    }
}

fn inset_rect(rect: Rect, insets: Edges<f32>) -> Option<Rect> {
    if !valid_rect(rect) {
        return None;
    }
    let inset = |value: f32, span: f32| {
        if value.is_finite() {
            value.clamp(0.0, span)
        } else {
            0.0
        }
    };
    let left = inset(insets.left, rect.width);
    let top = inset(insets.top, rect.height);
    let width = rect.width - left - inset(insets.right, rect.width);
    let height = rect.height - top - inset(insets.bottom, rect.height);
    let inner = Rect::new(rect.x + left, rect.y + top, width, height);
    (width > 0.0 && height > 0.0 && valid_rect(inner)).then_some(inner)
}

/// Broadcast TV overscan safe-area bands (90% title-safe, 95% action-safe).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TvSafeArea {
    /// 5% inset per edge (90% centered title-safe region).
    TitleSafe90,
    /// 2.5% inset per edge (95% centered action-safe region).
    ActionSafe95,
}

impl TvSafeArea {
    /// Returns per-edge logical pixel insets for the supplied viewport size.
    pub fn insets(self, viewport: Rect) -> Edges<f32> {
        if !valid_rect(viewport) {
            return Edges::default();
        }
        let ratio = match self {
            Self::TitleSafe90 => 0.05,
            Self::ActionSafe95 => 0.025,
        };
        let x = viewport.width * ratio;
        let y = viewport.height * ratio;
        Edges {
            left: x,
            right: x,
            top: y,
            bottom: y,
        }
    }

    /// Computes the inset rectangle inside `viewport`.
    pub fn rect(self, viewport: Rect) -> Option<Rect> {
        inset_rect(viewport, self.insets(viewport))
    }
}

/// Standard couch co-op split-screen pane partitions.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SplitScreenPreset {
    Single,
    Horizontal2P,
    Vertical2P,
    Quad4P,
}

impl SplitScreenPreset {
    /// Number of seat viewports in this preset.
    pub const fn seat_count(self) -> usize {
        match self {
            Self::Single => 1,
            Self::Horizontal2P | Self::Vertical2P => 2,
            Self::Quad4P => 4,
        }
    }

    /// Returns the viewport pane for zero-based `seat_index`, or `None` if out of bounds.
    pub fn pane(self, viewport: Rect, seat_index: usize) -> Option<Rect> {
        if !valid_rect(viewport) || viewport.width <= 0.0 || viewport.height <= 0.0 {
            return None;
        }
        let half_w = viewport.width * 0.5;
        let half_h = viewport.height * 0.5;
        let rect = match (self, seat_index) {
            (Self::Single, 0) => viewport,
            (Self::Horizontal2P, 0) => Rect::new(viewport.x, viewport.y, viewport.width, half_h),
            (Self::Horizontal2P, 1) => {
                Rect::new(viewport.x, viewport.y + half_h, viewport.width, half_h)
            }
            (Self::Vertical2P, 0) => Rect::new(viewport.x, viewport.y, half_w, viewport.height),
            (Self::Vertical2P, 1) => {
                Rect::new(viewport.x + half_w, viewport.y, half_w, viewport.height)
            }
            (Self::Quad4P, 0) => Rect::new(viewport.x, viewport.y, half_w, half_h),
            (Self::Quad4P, 1) => Rect::new(viewport.x + half_w, viewport.y, half_w, half_h),
            (Self::Quad4P, 2) => Rect::new(viewport.x, viewport.y + half_h, half_w, half_h),
            (Self::Quad4P, 3) => {
                Rect::new(viewport.x + half_w, viewport.y + half_h, half_w, half_h)
            }
            _ => return None,
        };
        valid_rect(rect).then_some(rect)
    }
}
