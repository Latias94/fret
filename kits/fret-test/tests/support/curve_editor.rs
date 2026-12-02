use fret_core::{
    InputEvent, InputResponse, NavDirection, NodeId, NodeKind, NodeStyle, PointerButton, UiTree,
    behaviors::{NavNeighbors, NavTarget},
    input::PointerCapture,
    layout::Length,
    semantics::{SemanticsNode, SemanticsNumeric, SemanticsRole},
};
use fret_render::{MaterialId, Rect};

use crate::support::{CapturedInput, captured_input, claim_press};

const STEP: f32 = 0.125;

struct PointDrag {
    capture: PointerCapture,
    press: [f32; 2],
    original: [f32; 2],
}

pub(super) struct CurveEditor {
    pub node: NodeId,
    points: [[f32; 2]; 3],
    selected: usize,
    drag: Option<PointDrag>,
}

impl CurveEditor {
    pub(super) fn mount(tree: &mut UiTree, parent: NodeId, material: MaterialId) -> Self {
        let node = tree.spawn(
            NodeKind::custom(material),
            NodeStyle::default().with(|style| {
                style.width = Length::Percent(100.0);
                style.height = Length::Percent(100.0);
                style.focus_mode = fret_core::FocusMode::All;
            }),
        );
        tree.append_child(parent, node).unwrap();
        tree.set_nav_neighbors(
            node,
            Some(NavNeighbors {
                up: NavTarget::Block,
                down: NavTarget::Block,
                left: NavTarget::Block,
                right: NavTarget::Block,
                up_left: NavTarget::Block,
                up_right: NavTarget::Block,
                down_left: NavTarget::Block,
                down_right: NavTarget::Block,
            }),
        );
        let editor = Self {
            node,
            points: [[0.125, 0.25], [0.5, 0.75], [0.875, 0.5]],
            selected: 0,
            drag: None,
        };
        editor.publish(tree);
        editor
    }

    pub(super) fn input(
        &mut self,
        tree: &mut UiTree,
        event: &InputEvent,
        response: &mut InputResponse,
    ) {
        let Some(bounds) = tree.visual_bounds(self.node) else {
            self.drag = None;
            return;
        };
        if let Some(drag) = self.drag.take() {
            match captured_input(tree, drag.capture, event, response) {
                CapturedInput::Move { point, .. } => {
                    self.drag_point(tree, bounds, &drag, point);
                    self.drag = Some(drag);
                }
                CapturedInput::Release(point) => self.drag_point(tree, bounds, &drag, point),
                CapturedInput::Cancel => self.update(tree, drag.original),
                CapturedInput::Other => self.drag = Some(drag),
            }
            return;
        }
        if response.target != Some(self.node) {
            return;
        }
        if let InputEvent::PointerDown {
            id,
            button: PointerButton::Primary,
            point: [x, y],
        } = *event
            && let Some(index) = self.hit_point(bounds, [x, y])
            && let Some(capture) = claim_press(tree, self.node, id, false)
        {
            self.selected = index;
            self.drag = Some(PointDrag {
                capture,
                press: [x, y],
                original: self.points[index],
            });
            self.publish(tree);
            response.consumed = true;
        } else if tree.focused() == Some(self.node)
            && let Some(direction) = tree.input_navigation()
        {
            let [x, y] = self.points[self.selected];
            let next = match direction {
                NavDirection::Up => [x, y + STEP],
                NavDirection::Down => [x, y - STEP],
                NavDirection::Left => [x - STEP, y],
                NavDirection::Right => [x + STEP, y],
                NavDirection::UpLeft => [x - STEP, y + STEP],
                NavDirection::UpRight => [x + STEP, y + STEP],
                NavDirection::DownLeft => [x - STEP, y - STEP],
                NavDirection::DownRight => [x + STEP, y - STEP],
            };
            self.update(tree, next);
            response.consumed = true;
        }
    }

    fn hit_point(&self, bounds: Rect, [x, y]: [f32; 2]) -> Option<usize> {
        if !bounds.contains(x, y) {
            return None;
        }
        self.points
            .iter()
            .enumerate()
            .filter_map(|(index, &[px, py])| {
                let dx = bounds.x + px * bounds.width - x;
                let dy = bounds.y + (1.0 - py) * bounds.height - y;
                let distance = dx.hypot(dy);
                (distance <= 6.0).then_some((index, distance))
            })
            .min_by(|(_, a), (_, b)| a.total_cmp(b))
            .map(|(index, _)| index)
    }

    fn drag_point(&mut self, tree: &mut UiTree, bounds: Rect, drag: &PointDrag, [x, y]: [f32; 2]) {
        let [original_x, original_y] = drag.original;
        if bounds.width > 0.0 && bounds.height > 0.0 && x.is_finite() && y.is_finite() {
            self.update(
                tree,
                [
                    original_x + (x - drag.press[0]) / bounds.width,
                    original_y - (y - drag.press[1]) / bounds.height,
                ],
            );
        }
    }

    fn update(&mut self, tree: &mut UiTree, point: [f32; 2]) {
        let point = point.map(|value| value.clamp(0.0, 1.0));
        if self.points[self.selected] != point {
            self.points[self.selected] = point;
            self.publish(tree);
        }
    }

    fn publish(&self, tree: &mut UiTree) {
        // WGSL reads three vec2 control points followed by the selected index as an f32.
        let mut payload = [0; 28];
        let parameters = self
            .points
            .iter()
            .flatten()
            .copied()
            .chain([self.selected as f32]);
        for (bytes, value) in payload.as_chunks_mut::<4>().0.iter_mut().zip(parameters) {
            *bytes = value.to_ne_bytes();
        }
        tree.node_mut(self.node)
            .and_then(|mut node| node.set_material_parameters(Some(&payload)))
            .unwrap();
        let [x, y] = self.points[self.selected];
        tree.node_mut(self.node)
            .and_then(|mut node| {
                node.set_semantics(Some(SemanticsNode::new(SemanticsRole::Custom).with(
                    |node| {
                        node.label = Some("Curve editor".into());
                        node.value = Some(
                            format!("Point {} of 3, X {x:.3}, Y {y:.3}", self.selected + 1).into(),
                        );
                        node.numeric = Some(SemanticsNumeric {
                            value: f64::from(y),
                            min: 0.0,
                            max: 1.0,
                            step: f64::from(STEP),
                        });
                    },
                )))
            })
            .unwrap();
    }
}
