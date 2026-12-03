use std::iter::successors;

use fret_base::{BaseRuntime, ControlId, PartId, TreeView, ValuePort};
use fret_core::{
    InputEvent, Modifiers, NodeId, PointerButton, PointerId, PseudoState, UiTree,
    behaviors::{Interaction, SelectionMode, SelectionModel, SelectionOp},
    input::PointerCapture,
    semantics::{ControlSemantics, SemanticsActions, SemanticsRole},
};
use fret_render::Rect;

use super::{AssetId, AssetPickerError};

#[derive(Debug)]
pub(super) struct Browser {
    pub(super) control: ControlId,
    pub(super) visible: Vec<AssetId>,
    pub(super) selection: SelectionModel<AssetId>,
    root: NodeId,
    content: NodeId,
    viewport: NodeId,
    drag: Option<Marquee>,
}

#[derive(Debug, Clone, Copy)]
struct Marquee {
    pointer: PointerId,
    start: [f32; 2],
    point: [f32; 2],
    toggle: bool,
}

impl Marquee {
    fn bounds(self) -> Rect {
        let [x0, y0] = self.start;
        let [x1, y1] = self.point;
        Rect::new(x0.min(x1), y0.min(y1), (x1 - x0).abs(), (y1 - y0).abs())
    }
}

impl Browser {
    pub(super) fn attach(
        runtime: &BaseRuntime,
        tree: &UiTree,
        root: NodeId,
    ) -> Result<Self, AssetPickerError> {
        let control = runtime
            .control(root)
            .filter(|&id| runtime.tree_view(id).is_some())
            .ok_or(AssetPickerError::Part {
                part: "results",
                requirement: "must be a tree view",
            })?;
        let content = runtime
            .state(control)
            .filter(|state| matches!(state.port(), ValuePort::Local(_)))
            .and_then(|state| state.part(PartId("content")))
            .ok_or(AssetPickerError::Part {
                part: "results",
                requirement: "must have a local value and a content part",
            })?;
        let viewport = ancestors(tree, content)
            .take_while(|&node| node != root)
            .chain([root])
            .find(|&node| tree.scroll_axes(node)[1])
            .ok_or(AssetPickerError::Part {
                part: "results",
                requirement: "must contain a vertical scroll viewport",
            })?;
        Ok(Self {
            control,
            visible: Vec::new(),
            selection: SelectionModel::new(SelectionMode::Multiple),
            root,
            content,
            viewport,
            drag: None,
        })
    }

    pub(super) fn is_live(&self, runtime: &BaseRuntime) -> bool {
        runtime.state(self.control).is_some_and(|state| {
            state.node() == self.root
                && state.part(PartId("content")) == Some(self.content)
                && matches!(state.port(), ValuePort::Local(_))
        })
    }

    pub(super) fn revision(&self, runtime: &BaseRuntime) -> Option<u64> {
        runtime.state(self.control).map(|state| state.revision())
    }

    pub(super) fn activation(&self, runtime: &BaseRuntime, before: Option<u64>) -> Option<AssetId> {
        let state = runtime.state(self.control)?;
        if Some(state.revision()) == before {
            return None;
        }
        AssetId::from_key(state.accepted_value().as_str()?)
    }

    pub(super) fn click(&mut self, id: AssetId, modifiers: Modifiers) {
        let op = if modifiers.shift {
            SelectionOp::Extend
        } else if toggle_modifier(modifiers) {
            SelectionOp::Toggle
        } else {
            SelectionOp::Replace
        };
        self.selection.select(id, &self.visible, op);
    }

    pub(super) fn marquee(&self) -> Option<Rect> {
        self.drag.map(Marquee::bounds)
    }

    pub(super) fn has_capture(&self, tree: &UiTree) -> bool {
        self.drag.is_some_and(|drag| {
            tree.pointer_capture(drag.pointer)
                .is_some_and(|capture| capture.target == self.root)
        })
    }

    pub(super) fn cancel_marquee(&mut self, tree: &mut UiTree) {
        if let Some(drag) = self.drag.take() {
            let _ = tree.release_pointer_capture(drag.pointer, self.root);
        }
    }

    pub(super) fn route_marquee(
        &mut self,
        tree: &mut UiTree,
        runtime: &BaseRuntime,
        surface: NodeId,
        event: &InputEvent,
        target: Option<NodeId>,
        captured: bool,
    ) -> bool {
        if let Some(mut drag) = self.drag {
            let matches_pointer = |id| drag.pointer == id;
            return match *event {
                InputEvent::PointerUp {
                    id,
                    point,
                    button: PointerButton::Primary,
                } if captured && matches_pointer(id) => {
                    drag.point = point;
                    self.cancel_marquee(tree);
                    self.finish_marquee(tree, runtime, surface, drag);
                    true
                }
                _ if !self.has_capture(tree) => {
                    self.drag = None;
                    captured
                }
                InputEvent::PointerMove { id, point, .. } if matches_pointer(id) => {
                    drag.point = point;
                    self.drag = Some(drag);
                    true
                }
                _ => false,
            };
        }

        let InputEvent::PointerDown {
            id,
            point,
            button: PointerButton::Primary,
        } = *event
        else {
            return false;
        };
        if !matches!(id, PointerId::Mouse | PointerId::Pen(_))
            || !self
                .viewport_bounds(tree)
                .is_some_and(|bounds| bounds.contains(point[0], point[1]))
            || !target.is_some_and(|node| self.is_blank(tree, runtime, node))
            || !tree.capture_pointer(PointerCapture {
                id,
                target: self.root,
                button: PointerButton::Primary,
                pointer_lock: false,
                cancel_on_escape: true,
            })
        {
            return false;
        }
        let _ = tree.set_focus_for_seat(surface, event.seat(), self.root);
        self.drag = Some(Marquee {
            pointer: id,
            start: point,
            point,
            toggle: toggle_modifier(tree.input_modifiers()),
        });
        true
    }

    fn is_blank(&self, tree: &UiTree, runtime: &BaseRuntime, node: NodeId) -> bool {
        let Some(view) = runtime.tree_view(self.control) else {
            return false;
        };
        for part in ancestors(tree, node) {
            if view.row_key(part).is_some() {
                return false;
            }
            if part == self.viewport {
                return true;
            }
        }
        false
    }

    fn viewport_bounds(&self, tree: &UiTree) -> Option<Rect> {
        tree.world_homography(self.viewport)?
            .bounds(tree.scroll_viewport_rect(self.viewport)?)
    }

    fn finish_marquee(
        &mut self,
        tree: &UiTree,
        runtime: &BaseRuntime,
        surface: NodeId,
        drag: Marquee,
    ) {
        if !tree.can_interact_in(surface, self.root, Interaction::Pointer)
            || !drag.point.into_iter().all(f32::is_finite)
        {
            return;
        }
        if !drag.toggle {
            self.selection.clear();
        }
        let distance = drag.bounds();
        if distance.width.hypot(distance.height) < tree.gesture_slop(drag.pointer) {
            return;
        }
        let Some(bounds) = self
            .viewport_bounds(tree)
            .and_then(|viewport| viewport.intersection(distance))
        else {
            return;
        };
        let Some(view) = runtime.tree_view(self.control) else {
            return;
        };
        for node in mounted_rows(tree, view, self.content) {
            if tree.can_interact_in(surface, node, Interaction::Pointer)
                && tree
                    .visual_bounds(node)
                    .is_some_and(|row| row.intersection(bounds).is_some())
                && let Some(id) = view.row_key(node).and_then(|key| AssetId::from_key(key))
            {
                self.selection.select(id, &[], SelectionOp::Toggle);
            }
        }
    }

    pub(super) fn project(&self, tree: &mut UiTree, runtime: &BaseRuntime) {
        let Some(view) = runtime.tree_view(self.control) else {
            return;
        };
        let active = tree
            .semantic_node(self.root)
            .and_then(|root| root.active_descendant);
        tree.set_control_semantics(
            self.root,
            Some(ControlSemantics {
                role: SemanticsRole::Tree,
                owned: PseudoState::INVALID,
                state: tree.pseudo_state(self.root) & PseudoState::INVALID,
                active_descendant: active,
                multiselectable: true,
                ..Default::default()
            }),
        );
        for node in mounted_rows(tree, view, self.content) {
            let Some((id, info)) = view
                .row_key(node)
                .and_then(|key| Some((AssetId::from_key(key)?, view.row_info(key)?)))
            else {
                continue;
            };
            let owned = PseudoState::SELECTED | PseudoState::OPEN | PseudoState::DISABLED;
            let mut state = tree.pseudo_state(node) & owned;
            state.set(PseudoState::SELECTED, self.selection.contains(&id));
            tree.set_control_semantics(
                node,
                Some(ControlSemantics {
                    role: SemanticsRole::TreeItem,
                    actions: SemanticsActions::ACTIVATE,
                    owned,
                    state,
                    label: Some(info.row.label.clone()),
                    level: Some(info.depth),
                    position_in_set: Some(info.position_in_set),
                    size_of_set: Some(info.size_of_set),
                    ..Default::default()
                }),
            );
        }
    }
}

fn toggle_modifier(modifiers: Modifiers) -> bool {
    modifiers.ctrl || modifiers.meta
}

fn ancestors(tree: &UiTree, node: NodeId) -> impl Iterator<Item = NodeId> + '_ {
    successors(Some(node), |&node| tree.parent(node))
}

fn mounted_rows(tree: &UiTree, view: &TreeView, content: NodeId) -> Vec<NodeId> {
    let mut rows = Vec::with_capacity(view.resident_slots());
    let mut pending = vec![content];
    while let Some(node) = pending.pop() {
        if view.row_key(node).and_then(|key| view.row_node(key)) == Some(node) {
            rows.push(node);
        } else {
            pending.extend(tree.children(node).iter().rev().copied());
        }
    }
    rows
}
