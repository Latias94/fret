use fret_canvas::{CanvasCmd, Painter2D, ViewPanner};
use fret_core::{
    DirtyFlags, EditMode, EditPhase, InputEvent, NodeId, NodeStateMap, PathId, PointerButton,
    RemovalCursor, RemovalLagged, UiTree,
    input::PointerCapture,
    paint::{PaintOverlay, PaintOverlayContext},
};
use fret_render::{ClipShape, Color, DrawCmd, DrawList, Rect};

const RADIUS: f32 = 6.0;
const PRIMARY: PointerButton = PointerButton::Primary;

pub(crate) struct Timeline {
    views: NodeStateMap<ViewPanner>,
    removals: RemovalCursor,
    drag: Option<KeyDrag>,
    painter: Painter2D,
    path: PathId,
    time: f64,
}

#[derive(Clone, Copy)]
struct KeyDrag {
    capture: PointerCapture,
    grab_offset: f64,
}

impl KeyDrag {
    fn captured(self, tree: &UiTree) -> bool {
        tree.pointer_capture(self.capture.id) == Some(self.capture)
    }
}

impl Timeline {
    pub(crate) fn new(tree: &UiTree, path: PathId, time: f64) -> Self {
        Self {
            views: NodeStateMap::new(),
            removals: tree.removal_cursor(),
            drag: None,
            painter: Painter2D::new(),
            path,
            time,
        }
    }

    pub(crate) fn reconcile(
        &mut self,
        tree: &mut UiTree,
        removed: &[NodeId],
        sessions_reset: &[NodeId],
        tracks_spawned: impl IntoIterator<Item = NodeId>,
    ) {
        if self.drag.is_some_and(|drag| {
            let node = drag.capture.target;
            removed.contains(&node) || sessions_reset.contains(&node)
        }) {
            let _ = self.cancel(tree);
        }
        for &node in removed {
            self.views.remove(node);
        }
        for node in tracks_spawned {
            let view = ViewPanner::new(Rect::new(0.0, 0.0, 1.0, 1.0), 0.25, 8.0).unwrap();
            self.views.insert(node, view);
        }
    }

    fn prune_removals(&mut self, tree: &mut UiTree) -> Result<(), RemovalLagged> {
        if self.drag.is_some_and(|drag| !drag.captured(tree)) {
            let _ = self.cancel(tree);
        }
        let Ok(removed) = tree.drain_removals(&mut self.removals) else {
            self.views.retain(|node, _| tree.kind(node).is_some());
            return Err(RemovalLagged);
        };
        for node in removed {
            self.views.remove(node);
        }
        Ok(())
    }

    // Route after dispatch so core clipping, layers and capture determine the target.
    fn route(
        &mut self,
        tree: &mut UiTree,
        event: &InputEvent,
        target: Option<NodeId>,
    ) -> Option<()> {
        use EditPhase::{Begin, Commit, Live};
        use InputEvent::{PointerDown, PointerMove, PointerUp, Wheel};

        let node = self.drag.map(|drag| drag.capture.target).or(target)?;
        let (&id, &point, phase) = match (self.drag, event) {
            (None, Wheel { id, point, .. }) => (id, point, None),
            (None, PointerDown { id, button, point }) if *button == PRIMARY => {
                (id, point, Some(Begin))
            }
            // Core releases capture before returning the owner as the target of this event.
            (Some(drag), PointerUp { id, button, point })
                if (*id, *button, target) == (drag.capture.id, PRIMARY, Some(node)) =>
            {
                (id, point, Some(Commit))
            }
            (Some(drag), _) if !drag.captured(tree) => return self.cancel(tree),
            (Some(drag), PointerMove { id, point, .. }) if *id == drag.capture.id => {
                (id, point, Some(Live))
            }
            _ => return None,
        };
        let view = self.views.get_mut(node)?;
        let point = tree
            .layout_point(node, point)
            .filter(|_| tree.bounds(node).is_some_and(|pane| view.set_pane(pane)));
        let Some(point) = point else {
            return self.cancel(tree);
        };
        let point = point.map(f64::from);
        let Some(phase) = phase else {
            let [pan, zoom] = event.scroll_delta()?.map(f64::from);
            let changed = if pan == 0.0 {
                view.zoom_wheel(point, zoom)
            } else {
                let [time, lane] = view.center();
                view.set_view([time + pan / view.zoom(), lane], view.zoom())
            };
            changed.then_some(())?;
            tree.mark_dirty(node, DirtyFlags::PAINT);
            return Some(());
        };

        let data_time = view.screen_to_data(point)[0];
        let time = if let Some(drag) = self.drag {
            data_time + drag.grab_offset
        } else {
            let [x, y] = view.data_to_screen([self.time, 0.0]);
            if (x - point[0]).hypot(y - point[1]) > f64::from(RADIUS) {
                return None;
            }
            let capture = PointerCapture {
                id,
                button: PRIMARY,
                target: node,
                pointer_lock: false,
                cancel_on_escape: true,
            };
            tree.capture_controller_edit_pointer(capture)
                .then_some(())?;
            self.drag = Some(KeyDrag {
                capture,
                grab_offset: self.time - data_time,
            });
            self.time
        };
        let value = EditMode::Absolute(time.into());
        tree.emit_path_edit(node, self.path, value, phase, id.source());
        if phase == Commit {
            self.drag = None;
        }
        Some(())
    }

    fn cancel(&mut self, tree: &mut UiTree) -> Option<()> {
        tree.cancel_node_edits(self.drag.take()?.capture.target);
        Some(())
    }
}

impl PaintOverlay for Timeline {
    fn bounds(&self, node: NodeId, bounds: Rect) -> Option<Rect> {
        self.views.contains_key(node).then_some(bounds)
    }

    fn paint(&mut self, _: &UiTree, context: PaintOverlayContext, out: &mut DrawList) {
        let bounds = context.bounds;
        let view = &mut self.views[context.node];
        if !view.set_pane(bounds) {
            return;
        }
        let center = view.data_to_screen([self.time, 0.0]).map(|v| v as f32);
        let color = Color::from_srgb8(94, 190, 255, 255).modulate_alpha(context.opacity);
        self.painter.clear();
        self.painter.push(CanvasCmd::Circle {
            center,
            radius: RADIUS,
            fill_color: color,
            stroke: None,
        });
        out.push(DrawCmd::PushClip(ClipShape::rect(bounds)));
        self.painter.emit_draw_list(out, 0.25);
        out.push(DrawCmd::PopClip);
    }
}

pub(crate) mod fixture {
    use super::*;
    use fret_core::{
        ChangeSource, PointerId, SeatId, TransactionId, UiAction,
        input::PointerPhase,
        layout::{LayoutPass, ViewportMetrics},
    };

    pub(crate) const START: f64 = 20.0;

    pub(crate) struct Scene {
        pub(crate) tree: UiTree,
        pub(crate) root: NodeId,
        pub(crate) track: NodeId,
        pub(crate) timeline: Timeline,
        pub(crate) time: f64,
        pub(crate) undo: Vec<(f64, f64)>,
        edit: Option<(TransactionId, f64)>,
    }

    impl Scene {
        pub(crate) fn new(tree: UiTree, root: NodeId, track: NodeId, timeline: Timeline) -> Self {
            let mut scene = Self {
                tree,
                root,
                track,
                timeline,
                time: START,
                edit: None,
                undo: Vec::new(),
            };
            scene.layout();
            scene
        }

        pub(crate) fn layout(&mut self) {
            self.tree
                .layout(LayoutPass::new(ViewportMetrics::new([240.0, 140.0])));
        }

        pub(crate) fn send(&mut self, phase: PointerPhase, point: [f32; 2]) -> bool {
            let event = phase.at(PointerId::Mouse, point);
            let response = self
                .tree
                .dispatch(self.root, event.clone(), Default::default());
            self.timeline
                .route(&mut self.tree, &event, response.target)
                .is_some()
        }

        pub(crate) fn key_point(&mut self) -> [f32; 2] {
            let view = &mut self.timeline.views[self.track];
            assert!(view.set_pane(self.tree.bounds(self.track).unwrap()));
            view.data_to_screen([self.time, 0.0])
                .map(|value| value as f32)
        }

        pub(crate) fn view(&self) -> Option<&ViewPanner> {
            self.timeline.views.get(self.track)
        }

        pub(crate) fn settle(&mut self, actions: Vec<UiAction>) -> Vec<EditPhase> {
            let mut phases = Vec::new();
            for action in actions {
                let UiAction::SetPath {
                    source,
                    path,
                    mode,
                    phase,
                    source_kind,
                    seat,
                    surface,
                    tx,
                    channel,
                    ..
                } = action
                else {
                    panic!("unexpected timeline action {action:?}")
                };
                assert_eq!(
                    (source, path, channel),
                    (self.track, self.timeline.path, None)
                );
                assert_eq!(
                    (source_kind, seat, surface),
                    (
                        ChangeSource::Mouse,
                        SeatId::PRIMARY,
                        self.tree.surface_origin(self.root)
                    )
                );
                match phase {
                    EditPhase::Begin => {
                        assert!(self.edit.replace((tx, self.time)).is_none());
                        assert_eq!(mode, EditMode::Absolute(self.time.into()));
                    }
                    EditPhase::Live => {
                        assert_eq!(self.edit.unwrap().0, tx);
                        self.time = mode.apply_to(&self.time.into()).unwrap().as_f64().unwrap();
                    }
                    EditPhase::Commit => {
                        let (started, before) = self.edit.take().unwrap();
                        assert_eq!(started, tx);
                        self.time = mode.apply_to(&self.time.into()).unwrap().as_f64().unwrap();
                        if before != self.time {
                            self.undo.push((before, self.time));
                        }
                    }
                    EditPhase::Cancel => {
                        let (started, before) = self.edit.take().unwrap();
                        assert_eq!(started, tx);
                        self.time = before;
                    }
                }
                self.timeline.time = self.time;
                self.tree.mark_dirty(self.track, DirtyFlags::PAINT);
                phases.push(phase);
            }
            phases
        }
    }
}

mod regression {
    use super::{
        fixture::{START, Scene},
        *,
    };
    use fret_core::{
        NodeKind, NodeStyle, PointerId,
        input::PointerPhase,
        layout::Length,
        paint::{PaintCache, extract_draw_list_with_overlay},
        text::TextLayoutCache,
    };

    fn scene() -> Scene {
        let mut tree = UiTree::new();
        let track = tree.spawn(
            NodeKind::Box,
            NodeStyle::default().with(|style| {
                style.width = Length::Px(200.0);
                style.height = Length::Px(100.0);
            }),
        );
        let mut timeline = Timeline::new(&tree, PathId(1), START);
        timeline.reconcile(&mut tree, &[], &[], [track]);
        Scene::new(tree, track, track, timeline)
    }

    fn settle(scene: &mut Scene) -> Vec<EditPhase> {
        let actions = scene.tree.drain_actions().collect();
        scene.settle(actions)
    }

    #[test]
    fn wheel_navigation_and_captured_key_drag_make_one_edit() {
        use PointerPhase::{Down, Move, Up, Wheel};

        let mut scene = scene();
        let mut draw = DrawList::new();
        extract_draw_list_with_overlay(
            &scene.tree,
            scene.root,
            &mut TextLayoutCache::new(),
            &mut PaintCache::new(),
            1.0,
            &mut draw,
            &mut scene.timeline,
        );
        let [x, y] = scene.key_point();
        assert!(
            draw.commands()
                .iter()
                .any(|cmd| matches!(cmd, DrawCmd::SdfQuad { bounds, .. }
            if *bounds == Rect::new(x - RADIUS, y - RADIUS, 2.0 * RADIUS, 2.0 * RADIUS)))
        );
        assert!(!scene.send(Down(PRIMARY), [6.0, 8.0]));
        assert!(!scene.send(Up(PRIMARY), [6.0, 8.0]));
        assert!(settle(&mut scene).is_empty());

        let pivot = [80.0, 35.0];
        let anchor = scene.view().unwrap().screen_to_data(pivot.map(f64::from));
        assert!(scene.send(Wheel([0.0, 50.0], Default::default()), pivot));
        let view = scene.view().unwrap();
        let zoom = view.zoom();
        assert!(zoom > 1.0);
        let [actual_x, actual_y] = view.screen_to_data(pivot.map(f64::from));
        assert!((actual_x - anchor[0]).abs() < 1e-5 && (actual_y - anchor[1]).abs() < 1e-5);
        let [time, lane] = view.center();
        assert!(scene.send(Wheel([20.0, 0.0], Default::default()), pivot));
        assert_eq!(scene.view().unwrap().center(), [time + 20.0 / zoom, lane]);
        assert!(settle(&mut scene).is_empty());

        let [x, y] = scene.key_point();
        let grab_x = x + 2.0;
        assert!(scene.send(Down(PRIMARY), [grab_x, y]));
        assert_eq!(
            scene.tree.pointer_capture(PointerId::Mouse).unwrap().target,
            scene.track
        );
        assert_eq!(settle(&mut scene), [EditPhase::Begin]);
        assert!(scene.send(Move([24.0, 0.0]), [grab_x + 24.0, y]));
        assert_eq!(settle(&mut scene), [EditPhase::Live]);
        assert!((scene.time - (START + 24.0 / zoom)).abs() < 1e-5);
        assert!(scene.undo.is_empty());

        let outside = 220.0;
        assert!(scene.send(Up(PRIMARY), [outside, y]));
        assert_eq!(settle(&mut scene), [EditPhase::Commit]);
        assert!((scene.time - (START + f64::from(outside - grab_x) / zoom)).abs() < 1e-5);
        assert_eq!(scene.undo, [(START, scene.time)]);
        assert!(scene.tree.pointer_capture(PointerId::Mouse).is_none());
    }

    #[test]
    fn removal_lag_prunes_tracked_nodes_and_resumes_incremental_retirement() {
        let mut scene = scene();
        let expired = scene.tree.spawn(NodeKind::Box, Default::default());
        scene
            .timeline
            .reconcile(&mut scene.tree, &[], &[], [expired]);
        assert!(scene.tree.remove_subtree(expired));
        for _ in 0..4096 {
            let node = scene.tree.spawn(NodeKind::Box, Default::default());
            assert!(scene.tree.remove_subtree(node));
        }
        assert!(scene.timeline.views.contains_key(expired));
        assert_eq!(
            scene.timeline.prune_removals(&mut scene.tree),
            Err(RemovalLagged)
        );
        assert_eq!(
            scene.timeline.views.keys().collect::<Vec<_>>(),
            [scene.track]
        );

        assert!(scene.tree.remove_subtree(scene.track));
        scene.timeline.prune_removals(&mut scene.tree).unwrap();
        assert!(scene.timeline.views.is_empty());
    }
}
