//! Logical allocation, clip, clearance, and pane-local input coordinates.

use dockspace::{ItemId, LogicalRect, SolvedPane, SurfaceId};
use fret_core::{
    NodeId,
    layout::{RootSizing, ViewportMetrics},
};
use fret_data::frame::SurfaceFrameInput;
use fret_render::{Rect, UiSurface};

pub use fret_base::UiSurfaceRuntime;

/// Whether a pointer edge is unobstructed by application overlays or modal guards.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum PointerClearance {
    #[default]
    Unobstructed,
    Blocked,
}

/// An application's pane in the dockspace surface's logical coordinates.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PanePlacement {
    pub surface: SurfaceId,
    pub item: ItemId,
    pub layout_bounds: Rect,
    pub clip: Rect,
}

impl PanePlacement {
    pub fn from_solved(surface: SurfaceId, pane: &SolvedPane) -> Self {
        Self {
            surface,
            item: pane.item,
            layout_bounds: rect(pane.layout_bounds),
            clip: rect(pane.clip_bounds),
        }
    }

    /// Lays out in the full pane allocation; composition offsets pane-local draws by
    /// `layout_bounds`' origin, then clips them to `clip`. Pass the same `epoch` to all
    /// panes sharing a tree so Fret advances its animation clock only once.
    /// [`UiSurfaceRuntime`] instances have their own controller advance per step. If panes
    /// share controllers as well as a tree, use one shared controller frame for the epoch.
    pub fn frame_input(
        self,
        root: NodeId,
        target: UiSurface,
        delta_seconds: f32,
        epoch: u64,
    ) -> SurfaceFrameInput {
        let mut input = SurfaceFrameInput::new(
            root,
            ViewportMetrics::new([self.layout_bounds.width, self.layout_bounds.height]),
            target.scale_factor(),
            delta_seconds,
        )
        .for_surface(target)
        .with_frame_epoch(epoch);
        input.root_sizing = RootSizing::Pane;
        input
    }

    /// Returns the visible intersection of `layout_bounds` and `clip`, if non-empty.
    pub fn visible_bounds(self) -> Option<Rect> {
        self.layout_bounds
            .intersection(self.clip)
            .filter(|rect| rect.width > 0.0 && rect.height > 0.0)
    }

    /// Maps a fresh hit only within the visible allocation. Far edges are exclusive.
    pub fn hit_point(self, point: [f32; 2]) -> Option<[f32; 2]> {
        let visible = self.visible_bounds()?;
        contains(visible, point).then(|| self.captured_point(point))
    }

    /// Maps captured input without clipping or clamping the position.
    pub fn captured_point(self, [x, y]: [f32; 2]) -> [f32; 2] {
        [x - self.layout_bounds.x, y - self.layout_bounds.y]
    }
}

pub(crate) fn rect(bounds: LogicalRect) -> Rect {
    Rect::new(
        bounds.x() as f32,
        bounds.y() as f32,
        bounds.width() as f32,
        bounds.height() as f32,
    )
}

pub(crate) fn contains(bounds: Rect, [x, y]: [f32; 2]) -> bool {
    (bounds.x..bounds.x + bounds.width).contains(&x)
        && (bounds.y..bounds.y + bounds.height).contains(&y)
}

#[cfg(test)]
mod tests {
    use super::*;
    use fret_core::{
        NodeKind, UiTree,
        behaviors::{Animation, Curve, KeyframeTrack, MotionProperty},
        paint::PaintCache,
        text::TextLayoutCache,
    };
    use fret_data::{DataStore, frame::SurfaceFrame};
    use fret_render::DrawList;

    #[test]
    fn clipped_allocation_preserves_origin_and_advances_a_shared_tree_once() {
        let placement = PanePlacement {
            surface: SurfaceId::new(1),
            item: ItemId::new(1),
            layout_bounds: Rect::new(-20.0, 10.0, 100.0, 80.0),
            clip: Rect::new(0.0, 10.0, 70.0, 65.0),
        };
        assert_eq!(placement.hit_point([0.0, 10.0]), Some([20.0, 0.0]));
        assert_eq!(placement.hit_point([70.0, 10.0]), None);
        assert_eq!(placement.hit_point([-10.0, 15.0]), None);
        assert_eq!(placement.captured_point([-25.0, 100.0]), [-5.0, 90.0]);

        let mut tree = UiTree::new();
        let first = tree.spawn(NodeKind::Box, Default::default());
        let second = tree.spawn(NodeKind::Box, Default::default());
        tree.set_animation(
            first,
            Some(Animation {
                duration: 1.0,
                curve: Curve::Linear,
                tracks: vec![
                    KeyframeTrack::new(
                        MotionProperty::Opacity,
                        vec![(0.0, 0.0.into()), (1.0, 1.0.into())],
                    )
                    .unwrap(),
                ],
                ..Animation::default()
            }),
        );
        let target = UiSurface::ScreenOverlay {
            width: 500.0,
            height: 400.0,
            scale_factor: 2.0,
        };
        let mut store = DataStore::new();
        let mut text = TextLayoutCache::new();
        let mut paint_cache = PaintCache::default();
        let mut draw_list = DrawList::new();
        let mut frame = |root, epoch| {
            let input = placement.frame_input(root, target, 0.25, epoch);
            assert_eq!(input.viewport.size, [100.0, 80.0]);
            assert_eq!(input.scale_factor(), 2.0);
            SurfaceFrame {
                tree: &mut tree,
                store: &mut store,
                text: &mut text,
                paint_cache: &mut paint_cache,
                draw_list: &mut draw_list,
            }
            .finish(input, |input, tree, text| {
                input.layout(tree, text);
                None
            });
            tree.style(first).unwrap().opacity
        };
        assert_eq!(frame(first, 1), 0.25);
        assert_eq!(frame(second, 1), 0.25);
        assert_eq!(frame(first, 2), 0.5);
    }
}
