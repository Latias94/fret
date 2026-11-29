use std::sync::{Arc, Weak};

use fret_render::{Color, Rect};

use super::{
    ButtonState, Capture, CursorIcon, DragPayload, DropHit, DropTarget, DropZone, InputFilters,
    InputResponse, PointerButton, PointerId, PointerInput, PointerPhase, UiAction, take_by,
};
use crate::{
    NodeId, NodeKind, NodeStyle, PointerEvents, PseudoState, Transform2d, TreeId, UiTree,
    behaviors::{Interaction, Layer, LayerKind},
    layout::{LayoutDirection, Length},
    semantics::{SemanticsFlags, SemanticsNode},
    tree::{accessors, records},
};

records! {
    #[derive()]
    /// An in-flight drag that can be moved to another tree by the host.
    pub struct DragSession { origin: TreeId, source: NodeId, pointer: PointerId, payload: DragPayload, pub(super) lifetime: Weak<()> }
}

impl DragSession {
    accessors! {
        pub fn pointer(&self) -> PointerId = self.pointer;
        pub fn payload(&self) -> &DragPayload = &self.payload;
    }
}

impl UiTree {
    accessors! {
        pub fn drag_session(&self) -> Option<&DragSession> = self.input.drag.as_ref();
        pub fn drag_over(&self) -> Option<(NodeId, DropZone)> = self.input.drag_over;
        pub(super) fn pointer_drag(&self, id: PointerId) -> Option<&DragSession> = self.drag_session().filter(|drag| drag.pointer == id);
        pub(super) fn local_drag_source(&self, drag: &DragSession) -> Option<NodeId> =
            (self.id() == drag.origin && self.kind(drag.source).is_some()).then_some(drag.source);
        fn move_drag_preview(&mut self, [x, y]: [f32; 2]) -> () = {
            if let Some(preview) = self.input.drag_preview {
                self.write_transform(preview, Transform2d { translate: [x + 8.0, y + 8.0], ..Default::default() });
            }
        };
    }

    /// Detaches the drag for transfer. Hover can resume before the originating window sees release.
    pub fn take_drag_session(&mut self) -> Option<DragSession> {
        let drag = self.end_drag(false)?;
        let key = (drag.pointer, PointerButton::Primary);
        take_by(&mut self.input.buttons, |entry| entry.0 == key);
        if !matches!(drag.pointer, PointerId::Touch(_)) {
            self.input.buttons.push((key, ButtonState::AwaitRelease));
        }
        Some(drag)
    }
    pub fn set_drag_source(&mut self, id: NodeId, payload: Option<DragPayload>) {
        if let Some(payload) = payload.filter(|_| self.kind(id).is_some()) {
            self.input.drag_sources.insert(id, payload);
        } else {
            self.input.drag_sources.remove(&id);
            self.input.drag_lifetimes.remove(&id);
        }
    }
    pub fn set_drop_target(&mut self, id: NodeId, target: Option<DropTarget>) {
        let target = target.filter(|_| self.kind(id).is_some());
        if self.input.drop_targets.get(&id) == target.as_ref() {
            return;
        }
        match target {
            Some(target) => self.input.drop_targets.insert(id, target),
            None => self.input.drop_targets.remove(&id),
        };
        if self.drag_over().is_some_and(|(over, _)| over == id) {
            self.set_drag_over(None);
        }
    }
    /// Attaches a detached drag at the receiver's surface-local position.
    /// Returns the session if its source expired or this tree already owns a drag.
    pub fn resume_drag_session(
        &mut self,
        root: NodeId,
        drag: DragSession,
        point: [f32; 2],
    ) -> Result<(), DragSession> {
        if self.kind(root).is_none()
            || self.input.drag.is_some()
            || drag.lifetime.strong_count() == 0
        {
            return Err(drag);
        }
        self.set_capture(drag.pointer, None, None);
        self.track_button(drag.pointer, PointerPhase::Down(PointerButton::Primary));
        let label = drag.payload.text.clone();
        let kind = label.map_or(NodeKind::Box, NodeKind::Text);
        let style = NodeStyle {
            background: Color::from_linear(1.0, 1.0, 1.0, 0.85),
            pointer_events: PointerEvents::None,
            direction: LayoutDirection::Ltr,
            width: Length::Px(96.0),
            height: Length::Px(24.0),
            ..Default::default()
        };
        let preview = self.spawn(kind, style);
        self.set_semantics(
            preview,
            Some(SemanticsNode {
                flags: SemanticsFlags::DEBUG_OVERLAY,
                ..Default::default()
            }),
        );
        self.set_bounds(preview, Rect::new(0.0, 0.0, 96.0, 24.0));
        self.open_layer(
            root,
            Layer {
                root: preview,
                kind: LayerKind::Persistent,
                anchor: None,
                parent_layer: None,
                placement: None,
                click_through_dismiss: false,
                light_dismiss: false,
                block_shortcuts: false,
                hide_on_close: false,
            },
        )
        .expect("fresh drag preview");
        self.input.drag_preview = Some(preview);
        self.move_drag_preview(point);
        self.input.drag = Some(drag);
        Ok(())
    }
    pub(super) fn end_drag(&mut self, suppress_release: bool) -> Option<DragSession> {
        let drag = self.input.drag.take()?;
        self.set_drag_over(None);
        if suppress_release {
            self.suppress(drag.pointer, PointerButton::Primary);
        }
        if let Some(id) = self.input.drag_preview.take() {
            self.remove_subtree(id);
        }
        Some(drag)
    }
    pub(super) fn set_drag_over(&mut self, over: Option<DropHit>) {
        let old = std::mem::replace(&mut self.input.drag_over, over);
        if old.map(|over| over.0) != over.map(|over| over.0) {
            for (hit, enabled) in [(old, false), (over, true)] {
                if let Some((id, _)) = hit {
                    self.set_pseudo_state(id, PseudoState::DRAG_OVER, enabled);
                }
            }
        }
    }
    pub(super) fn begin_drag(
        &mut self,
        root: NodeId,
        point: [f32; 2],
        capture: Capture,
    ) -> Option<()> {
        let [x, y] = capture.press?.point;
        let [dx, dy] = [point[0] - x, point[1] - y];
        let distance = dx * dx + dy * dy;
        let slop = self.gesture_slop(capture.spec.id);
        if !distance.is_finite() || distance <= slop * slop || capture.spec.pointer_lock {
            return None;
        }
        let source = self
            .routed_ancestors(root, capture.spec.target)
            .find(|id| {
                self.input.drag_sources.contains_key(id)
                    || self.owns_activation(*id)
                    || self.interactive_viewport(*id)
            })?;
        let payload = self.input.drag_sources.get(&source)?.clone();
        let lifetime = Arc::downgrade(self.input.drag_lifetimes.entry(source).or_default());
        let pointer = capture.spec.id;
        let drag = DragSession {
            source,
            pointer,
            payload,
            origin: self.id(),
            lifetime,
        };
        self.resume_drag_session(root, drag, point).ok()
    }
    fn drop_at(
        &self,
        root: NodeId,
        point: [f32; 2],
        source: Option<NodeId>,
        payload: &DragPayload,
        filters: InputFilters<'_>,
    ) -> Option<DropHit> {
        let hit = self.layer_hit::<false>(root, point, filters.hit).0?;
        if !self.can_interact_in(root, hit, Interaction::Pointer) {
            return None;
        }
        self.routed_ancestors(root, hit).find_map(|id| {
            let target = self.input.drop_targets.get(&id)?;
            if !target.accepts.contains(&payload.kind)
                || source.is_some_and(|s| self.is_within(id, s))
            {
                return None;
            }
            let [x, y] = self.node_inverse(id)?.point(point);
            let rect = self.bounds[id];
            let third = (y - rect.y) / rect.height * 3.0;
            let zone = match target.vertical_zones {
                true if third < 1.0 => DropZone::Before,
                true if third >= 2.0 => DropZone::After,
                _ => DropZone::Inside,
            };
            (rect.width > 0.0
                && rect.height > 0.0
                && rect.contains(x, y)
                && (filters.drop)(self, source, id, payload, zone))
            .then_some((id, zone))
        })
    }
    pub(super) fn route_drag(
        &mut self,
        root: NodeId,
        event: PointerInput,
        filters: InputFilters<'_>,
    ) -> Option<InputResponse> {
        use PointerPhase::{Move, Up};
        let PointerInput { id, point, phase } = event;
        let drag = self.pointer_drag(id)?;
        let over = match phase {
            Move(_) | Up(PointerButton::Primary) => {
                let source = self.local_drag_source(drag);
                let hit = self.drop_at(root, point, source, &drag.payload, filters);
                if matches!(phase, Up(_)) {
                    let payload = self.end_drag(false)?.payload;
                    if let Some((target, zone)) = hit {
                        self.emit_action(UiAction::DragDrop {
                            source,
                            target,
                            payload,
                            zone,
                            source_kind: id.source(),
                        });
                    }
                } else {
                    self.move_drag_preview(point);
                    self.set_drag_over(hit);
                }
                hit
            }
            _ => self.drag_over(),
        };
        Some(InputResponse {
            cursor: CursorIcon::Grabbing,
            ..InputResponse::routed(over.map(|over| over.0), true)
        })
    }
}
