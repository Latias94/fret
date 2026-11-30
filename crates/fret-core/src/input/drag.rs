use std::sync::{Arc, Weak};

use fret_render::{Color, Rect};

use super::{
    ButtonPress, ButtonState, Capture, CueTrigger, CursorIcon, DragKindId, DragPayload, DropHit,
    DropTarget, DropZone, HitFilter, InputFilters, InputResponse, PointerButton, PointerId,
    PointerInput, PointerPhase, SeatId, UiAction, take_by,
};
use crate::{
    NodeId, NodeKind, NodeStyle, PointerEvents, Transform2d, TreeId, UiTree,
    behaviors::{Interaction, Layer, LayerKind},
    layout::{LayoutDirection, Length},
    semantics::{SemanticsFlags, SemanticsNode},
    tree::{accessors, records},
};

records! {
    #[derive(Clone)]
    /// Appearance and pointer-relative offset of a drag preview.
    pub struct DragPreview { pub kind: Option<NodeKind>, pub style: NodeStyle, pub offset: [f32; 2] }
    #[derive()]
    pub(super) struct DragSource { payload: DragPayload, preview: Option<Arc<DragPreview>> }
    #[derive()]
    /// An in-flight drag that can be moved to another tree by the host.
    pub struct DragSession {
        origin: TreeId, source: NodeId, pointer: PointerId, payload: DragPayload,
        preview: Option<Arc<DragPreview>>, pub(super) lifetime: Weak<()>,
    }
}

impl Default for DragPreview {
    fn default() -> Self {
        Self {
            kind: None,
            style: NodeStyle {
                background: Color::from_linear(1.0, 1.0, 1.0, 0.85),
                direction: LayoutDirection::Ltr,
                width: Length::Px(96.0),
                height: Length::Px(24.0),
                ..Default::default()
            },
            offset: [8.0; 2],
        }
    }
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
        pub(super) fn drag_surface(&self) -> Option<NodeId> = self.layers().surface(self.input.drag_preview?);
        pub(super) fn local_drag_source(&self, drag: &DragSession) -> Option<NodeId> =
            (self.id() == drag.origin && self.kind(drag.source).is_some()).then_some(drag.source);
        fn move_drag_preview(&mut self, [x, y]: [f32; 2]) -> () = {
            if let Some(preview) = self.input.drag_preview {
                let [dx, dy] = self.drag_session().and_then(|drag| drag.preview.as_ref()).map_or([8.0; 2], |preview| preview.offset);
                self.write_transform(preview, Transform2d { translate: [x + dx, y + dy], ..Default::default() });
            }
        };
    }

    /// Detaches the drag for transfer. Hover can resume before the originating window sees release.
    pub fn take_drag_session(&mut self) -> Option<DragSession> {
        let surface = self.drag_surface();
        let drag = self.end_drag(false)?;
        let key = (drag.pointer, PointerButton::Primary);
        take_by(&mut self.input.buttons, |entry| entry.key == key);
        if !matches!(drag.pointer, PointerId::Touch(_)) {
            self.input.buttons.push(ButtonPress {
                key,
                state: ButtonState::AwaitRelease,
                surface,
            });
        }
        Some(drag)
    }
    pub fn set_drag_source(&mut self, id: NodeId, payload: Option<DragPayload>) {
        if let Some(payload) = payload
            .filter(|payload| payload.kind != DragKindId::EXTERNAL_FILES && self.kind(id).is_some())
        {
            self.input
                .drag_sources
                .entry(id)
                .and_modify(|source| source.payload.clone_from(&payload))
                .or_insert(DragSource {
                    payload,
                    preview: None,
                });
        } else {
            self.input.drag_sources.remove(&id);
            self.input.drag_lifetimes.remove(&id);
        }
    }

    /// Sets the preview for future drags from this registered source.
    #[must_use]
    pub fn set_drag_preview(&mut self, id: NodeId, preview: Option<DragPreview>) -> bool {
        let Some(source) = self.input.drag_sources.get_mut(&id) else {
            return false;
        };
        source.preview = preview.map(Arc::new);
        true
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
        if self.input.file_hover.is_some() {
            self.invalidate_pointer_geometry();
            self.reconcile_active_pointer_hover();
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
        let DragPreview {
            kind, mut style, ..
        } = drag.preview.as_deref().cloned().unwrap_or_default();
        let kind = kind.unwrap_or_else(|| {
            drag.payload
                .text
                .clone()
                .map_or(NodeKind::Box, NodeKind::Text)
        });
        style.pointer_events = PointerEvents::None;
        style.focusable = false;
        style.tab_index = None;
        let pixels = |length| match length {
            Length::Px(px) if px.is_finite() => px.max(0.0),
            _ => 0.0,
        };
        let bounds = Rect::new(0.0, 0.0, pixels(style.width), pixels(style.height));
        let preview = self.spawn(kind, style);
        self.set_semantics(
            preview,
            Some(SemanticsNode {
                flags: SemanticsFlags::DEBUG_OVERLAY,
                ..Default::default()
            }),
        );
        self.set_bounds(preview, bounds);
        if self
            .open_layer(root, Layer::new(preview, LayerKind::Persistent))
            .is_err()
        {
            let _ = self.remove_subtree(preview);
            return Err(drag);
        }
        self.set_capture(drag.pointer, None);
        self.track_button(
            root,
            drag.pointer,
            PointerPhase::Down(PointerButton::Primary),
        );
        self.input.drag_preview = Some(preview);
        self.input.drag = Some(drag);
        self.move_drag_preview(point);
        Ok(())
    }
    pub(super) fn end_drag(&mut self, suppress_release: bool) -> Option<DragSession> {
        let drag = self.input.drag.take()?;
        self.set_drag_over(None);
        if suppress_release {
            self.suppress(drag.pointer, PointerButton::Primary);
        }
        if let Some(id) = self.input.drag_preview.take() {
            let _ = self.remove_subtree(id);
        }
        Some(drag)
    }
    pub(super) fn set_drag_over(&mut self, over: Option<DropHit>) {
        let old = std::mem::replace(&mut self.input.drag_over, over);
        self.update_drop_highlight(old.map(|hit| hit.0), over.map(|hit| hit.0));
    }
    pub(super) fn begin_drag(
        &mut self,
        root: NodeId,
        point: [f32; 2],
        capture: Capture,
    ) -> Option<()> {
        let [x, y] = capture.press.filter(|press| press.count > 0)?.point;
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
        let config = self.input.drag_sources.get(&source)?;
        let lifetime = Arc::downgrade(self.input.drag_lifetimes.entry(source).or_default());
        let pointer = capture.spec.id;
        let drag = DragSession {
            source,
            pointer,
            payload: config.payload.clone(),
            preview: config.preview.clone(),
            origin: self.id(),
            lifetime,
        };
        self.resume_drag_session(root, drag, point).ok()?;
        let _ = self.emit_cue(
            source,
            CueTrigger::DragStart,
            pointer.source(),
            SeatId::PRIMARY,
            point,
        );
        Some(())
    }
    pub(super) fn drop_target_at(
        &self,
        root: NodeId,
        point: [f32; 2],
        kind: DragKindId,
        filter: Option<&HitFilter<'_>>,
        allowed: impl Fn(NodeId, DropZone) -> bool,
    ) -> Option<DropHit> {
        let hit = self.layer_hit::<false>(root, point, filter).0?;
        if !self.can_interact_in(root, hit, Interaction::Pointer) {
            return None;
        }
        self.routed_ancestors(root, hit).find_map(|id| {
            let target = self.input.drop_targets.get(&id)?;
            if !target.accepts.contains(&kind) {
                return None;
            }
            let [x, y] = self.node_inverse(id)?.point(point);
            let rect = self.bounds(id)?;
            let third = (y - rect.y) / rect.height * 3.0;
            let zone = match target.vertical_zones {
                true if third < 1.0 => DropZone::Before,
                true if third >= 2.0 => DropZone::After,
                _ => DropZone::Inside,
            };
            (rect.width > 0.0 && rect.height > 0.0 && rect.contains(x, y) && allowed(id, zone))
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
                let hit = self.drop_target_at(
                    root,
                    point,
                    drag.payload.kind,
                    filters.hit,
                    |target, zone| {
                        !source.is_some_and(|source| self.is_within(target, source))
                            && (filters.drop)(self, source, target, &drag.payload, zone)
                    },
                );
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
                        let _ = self.emit_cue(
                            target,
                            CueTrigger::Drop,
                            id.source(),
                            SeatId::PRIMARY,
                            point,
                        );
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
