use std::sync::{Arc, Mutex, Weak};

use fret_render::{Affine2d, Color, Rect};

use super::{
    ButtonPress, ButtonState, Capture, CueTrigger, DispatchOptions, DragEffect, DragKindId,
    DragPayload, DropDestination, DropHit, DropTarget, DropZone, DropZones, EventKind, HitFilter,
    InputFilters, InputResponse, Modifiers, PointerButton, PointerId, PointerInput, PointerPhase,
    SeatId, SurfaceOrigin, UiAction, take_by,
};
use crate::{
    DirtyFlags, NodeId, NodeKind, NodeStyle, PointerFilter, Transform2d, UiTree,
    behaviors::{Interaction, Layer, LayerKind},
    layout::{LayoutDirection, Length},
    semantics::{SemanticsFlags, SemanticsNode},
    spatial::TransformSpace,
    tree::{accessors, next_identity, records},
};

records! {
    #[derive(Clone)]
    /// Appearance and pointer-relative offset of a drag preview.
    pub struct DragPreview { pub content: DragPreviewContent, pub offset: [f32; 2] }
    #[derive(Clone)]
    pub enum DragPreviewContent {
        Node { kind: Option<NodeKind>, style: Box<NodeStyle> },
        /// Paints a laid-out subtree of the source tree without moving or cloning its nodes.
        /// A different tree uses the standard payload text preview until the drag returns.
        Subtree(NodeId),
    }
    #[derive()]
    pub(super) struct DragSource {
        payload: DragPayload, preview: Option<Arc<DragPreview>>, owner: Option<Weak<()>>,
        registration: u64, lifetime: Option<Arc<()>>,
    }
    #[derive()]
    pub(super) struct DropRegistration { target: DropTarget, owner: Option<Weak<()>> }
    #[derive()]
    /// An in-flight drag that can be moved to another tree by the host.
    pub struct DragSession {
        origin: SurfaceOrigin, source: NodeId, pointer: PointerId,
        payload: Box<DragPayload>, default_effect: DragEffect, effect_override: Option<DragEffect>,
        modifiers: Modifiers, preview: Option<Arc<DragPreview>>, subtree: Option<(NodeId, u64)>,
        lifetime: DragLifetime,
        completions: Option<Weak<DragCompletions>>,
    }
}

#[derive(Debug, Default)]
pub(super) struct DragCompletions(Mutex<Vec<CompletedDrag>>);

#[derive(Debug)]
struct DragLifetime {
    registration: u64,
    entity: u64,
    source: Weak<()>,
    owner: Option<Weak<()>>,
}

#[derive(Debug)]
struct CompletedDrag {
    action: UiAction,
    registration: u64,
    entity: u64,
    target_lifetime: Option<Weak<()>>,
}

/// A captured destination for a drop handled by the host.
#[derive(Debug)]
pub struct DropReceipt {
    destination: DropDestination,
    lifetime: Weak<()>,
}

impl DropReceipt {
    /// Whether the receiving tree still owns the captured target identity.
    pub fn is_live(&self) -> bool {
        self.lifetime.strong_count() != 0
    }
}

impl DropDestination {
    /// Checks the target identity in the receiving tree before applying a deferred drop.
    pub fn is_valid_in(&self, tree: &UiTree) -> bool {
        self.surface.tree == tree.id()
            && tree.kind(self.target).is_some()
            && tree.semantics_id(self.target) == self.target_identity
    }
}

#[derive(Debug, Clone, Copy)]
pub(super) struct DragPointer {
    pub(super) point: [f32; 2],
    pub(super) hit: Option<NodeId>,
    pub(super) needs_rehit: bool,
    hit_filtered: bool,
    drop_filtered: bool,
}

impl DragPointer {
    pub(super) fn has_custom_policy(self) -> bool {
        self.hit_filtered || self.drop_filtered
    }
}

impl Default for DragPreview {
    fn default() -> Self {
        Self::node(None, Self::default_style())
    }
}

impl DragPreview {
    fn default_style() -> NodeStyle {
        NodeStyle {
            background: Color::from_linear(1.0, 1.0, 1.0, 0.85),
            direction: LayoutDirection::Ltr,
            width: Length::Px(96.0),
            height: Length::Px(24.0),
            ..Default::default()
        }
    }

    pub fn node(kind: Option<NodeKind>, style: NodeStyle) -> Self {
        Self {
            content: DragPreviewContent::Node {
                kind,
                style: Box::new(style),
            },
            offset: [8.0; 2],
        }
    }

    pub fn subtree(root: NodeId) -> Self {
        Self {
            content: DragPreviewContent::Subtree(root),
            offset: [8.0; 2],
        }
    }

    #[must_use]
    pub fn with_offset(mut self, offset: [f32; 2]) -> Self {
        self.offset = offset;
        self
    }
}

impl DragSession {
    accessors! {
        pub fn pointer(&self) -> PointerId = self.pointer;
        pub fn payload(&self) -> &DragPayload = &self.payload;
        pub fn origin(&self) -> SurfaceOrigin = self.origin;
        /// The source node in the origin tree's namespace.
        pub fn source(&self) -> NodeId = self.source;
    }

    /// Applies an explicit modifier update while the host owns a detached drag.
    pub fn set_modifiers(&mut self, modifiers: Modifiers) {
        self.modifiers = modifiers;
        self.update_effect();
    }

    fn update_effect(&mut self) {
        let modified = match (self.modifiers.ctrl, self.modifiers.alt) {
            (true, true) => DragEffect::Link,
            (true, false) | (false, true) => DragEffect::Copy,
            _ => self.default_effect,
        };
        self.payload.effect = self.effect_override.unwrap_or(modified);
    }

    fn completion(
        &self,
        destination: Option<DropDestination>,
        target_lifetime: Option<Weak<()>>,
    ) -> CompletedDrag {
        let surface = self.origin;
        let source = self.source;
        let source_kind = self.pointer.source();
        let payload = (*self.payload).clone();
        let action = match destination {
            Some(destination) => UiAction::DragEnd {
                source,
                payload,
                destination,
                source_kind,
                surface,
            },
            None => UiAction::DragCancel {
                source,
                payload,
                source_kind,
                surface,
            },
        };
        CompletedDrag {
            action,
            registration: self.lifetime.registration,
            entity: self.lifetime.entity,
            target_lifetime,
        }
    }

    /// Completes a detached drag whose drop was handled by the host.
    pub fn complete(mut self, destination: DropReceipt) {
        self.notify_origin(Some(destination));
    }

    fn notify_origin(&mut self, destination: Option<DropReceipt>) {
        if let Some(inbox) = self.completions.take().and_then(|inbox| inbox.upgrade()) {
            let (destination, target_lifetime) = destination
                .filter(|_| self.is_live())
                .map(|receipt| (receipt.destination, receipt.lifetime))
                .unzip();
            inbox
                .0
                .lock()
                .unwrap_or_else(|error| error.into_inner())
                .push(self.completion(destination, target_lifetime));
        }
    }

    /// Whether the origin still owns this drag and can accept a successful completion.
    pub fn is_live(&self) -> bool {
        self.lifetime.source.strong_count() != 0 && route_is_live(&self.lifetime.owner)
    }

    fn local_preview_subtree(&self, tree: &UiTree) -> Option<NodeId> {
        let (node, identity) = self.subtree?;
        (self.origin.tree == tree.id()
            && tree.kind(node).is_some()
            && tree.semantics_id(node) == identity)
            .then_some(node)
    }
}

impl Drop for DragSession {
    fn drop(&mut self) {
        self.notify_origin(None);
    }
}

impl UiTree {
    accessors! {
        pub fn drag_session(&self) -> Option<&DragSession> = self.input.drag.as_ref();
        /// Whether the source has a live drag, including one transferred to another tree.
        pub fn drag_source_active(&self, source: NodeId) -> bool = self.drag_source(source)
            .and_then(|source| source.lifetime.as_ref()).is_some_and(|life| Arc::weak_count(life) > 0);
        pub fn drag_over(&self) -> Option<(NodeId, DropZone)> = self.input.drag_over;
        pub(super) fn pointer_drag(&self, id: PointerId) -> Option<&DragSession> = self.drag_session().filter(|drag| drag.pointer == id);
        pub(crate) fn drag_surface(&self) -> Option<NodeId> = self.layers().surface(self.input.drag_preview?);
        pub(super) fn local_drag_source(&self, drag: &DragSession) -> Option<NodeId> =
            (self.id() == drag.origin.tree && self.kind(drag.source).is_some()).then_some(drag.source);
        fn move_drag_preview(&mut self, [x, y]: [f32; 2]) -> () = {
            if let Some(preview) = self.input.drag_preview {
                let [dx, dy] = self.drag_session().and_then(|drag| drag.preview.as_ref()).map_or([8.0; 2], |preview| preview.offset);
                self.write_transform(preview, Transform2d { translate: [x + dx, y + dy], ..Default::default() });
            }
        };
    }

    /// Overrides the effect of the active drag. `None` restores modifier-based resolution.
    pub fn set_drag_effect_override(&mut self, effect: Option<DragEffect>) -> bool {
        let Some(drag) = &mut self.input.drag else {
            return false;
        };
        drag.effect_override = effect;
        drag.update_effect();
        true
    }

    pub(super) fn refresh_drag_effect(&mut self) {
        let modifiers = self.input_modifiers();
        if let Some(drag) = &mut self.input.drag {
            drag.set_modifiers(modifiers);
        }
    }

    pub(crate) fn drag_subtree_preview(
        &self,
        root: NodeId,
    ) -> Option<(NodeId, NodeId, TransformSpace)> {
        let drag = self.drag_session()?;
        if self.drag_surface() != Some(root) || !drag.is_live() {
            return None;
        }
        let subtree = drag.local_preview_subtree(self)?;
        let preview = self.input.drag_preview?;
        let anchor = self.visual_bounds(preview)?;
        let from = self.visual_bounds(subtree)?;
        let offset = TransformSpace::Affine(Affine2d::translation([
            anchor.x - from.x,
            anchor.y - from.y,
        ]));
        Some((
            subtree,
            preview,
            offset.compose(self.node_to_surface(subtree)?),
        ))
    }

    pub(crate) fn invalidate_recycled_drag_preview(&mut self, id: NodeId) {
        if let Some(preview) = self.input.drag_preview
            && let Some(drag) = self.drag_session()
            && drag.origin.tree == self.id()
            && drag.subtree.is_some_and(|(subtree, _)| subtree == id)
        {
            self.mark_dirty(preview, DirtyFlags::PAINT);
        }
    }

    /// Detaches the drag for transfer. Hover can resume before the originating window sees release.
    pub fn take_drag_session(&mut self) -> Option<DragSession> {
        let surface = self.drag_surface();
        let mut drag = self.detach_drag(false)?;
        if self.id() == drag.origin.tree && drag.completions.is_none() {
            let inbox = self
                .input
                .drag_completions
                .get_or_insert_with(Default::default);
            drag.completions = Some(Arc::downgrade(inbox));
        }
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
    /// Registers a source for future drags, superseding its previous registration.
    pub fn set_drag_source(&mut self, id: NodeId, payload: Option<DragPayload>) {
        self.register_drag_source(id, payload, None);
    }

    /// Registers a source that expires when its authored owner is retired.
    pub fn set_owned_drag_source(
        &mut self,
        id: NodeId,
        payload: Option<DragPayload>,
        owner: Weak<()>,
    ) {
        self.register_drag_source(id, payload, Some(owner));
    }

    fn register_drag_source(
        &mut self,
        id: NodeId,
        payload: Option<DragPayload>,
        owner: Option<Weak<()>>,
    ) {
        let payload = payload.filter(|payload| {
            payload.kind != DragKindId::EXTERNAL_FILES && self.kind(id).is_some()
        });
        if payload.is_none()
            && owner.is_some()
            && self
                .input
                .drag_sources
                .get(&id)
                .is_none_or(|source| !same_owner(&source.owner, &owner))
        {
            return;
        }
        if self
            .drag_session()
            .and_then(|drag| self.local_drag_source(drag))
            == Some(id)
        {
            self.cancel_drag();
        }
        if let Some(payload) = payload {
            if let Some(source) = self.input.drag_sources.get_mut(&id) {
                source.payload = payload;
                source.lifetime = None;
                source.owner = owner;
                source.registration = next_identity();
            } else {
                self.input.drag_sources.insert(
                    id,
                    DragSource {
                        payload,
                        preview: None,
                        owner,
                        registration: next_identity(),
                        lifetime: None,
                    },
                );
            }
        } else {
            self.input.drag_sources.remove(&id);
        }
    }

    pub(super) fn drag_source(&self, id: NodeId) -> Option<&DragSource> {
        self.input
            .drag_sources
            .get(&id)
            .filter(|source| route_is_live(&source.owner))
    }

    pub(super) fn drop_target(&self, id: NodeId) -> Option<&DropTarget> {
        self.input
            .drop_targets
            .get(&id)
            .filter(|registration| route_is_live(&registration.owner))
            .map(|registration| &registration.target)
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
        self.register_drop_target(id, target, None);
    }

    /// Registers a drop target that expires when its authored owner is retired.
    pub fn set_owned_drop_target(
        &mut self,
        id: NodeId,
        target: Option<DropTarget>,
        owner: Weak<()>,
    ) {
        self.register_drop_target(id, target, Some(owner));
    }

    fn register_drop_target(
        &mut self,
        id: NodeId,
        target: Option<DropTarget>,
        owner: Option<Weak<()>>,
    ) {
        let existing = self.input.drop_targets.get(&id);
        let unchanged = match target.as_ref() {
            Some(target) => existing.is_some_and(|previous| {
                *target == previous.target && same_owner(&owner, &previous.owner)
            }),
            None => existing
                .is_none_or(|previous| owner.is_some() && !same_owner(&owner, &previous.owner)),
        };
        if unchanged {
            return;
        }
        let target = target.filter(|_| self.kind(id).is_some());
        match target {
            Some(target) => self
                .input
                .drop_targets
                .insert(id, DropRegistration { target, owner }),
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
        if self.kind(root).is_none() || self.input.drag.is_some() || !drag.is_live() {
            return Err(drag);
        }
        let (kind, mut style) = match drag.preview.as_deref().map(|preview| &preview.content) {
            Some(DragPreviewContent::Node { kind, style }) => (kind.clone(), (**style).clone()),
            _ => {
                let mut style = DragPreview::default_style();
                if let Some(bounds) = drag
                    .local_preview_subtree(self)
                    .and_then(|id| self.visual_bounds(id))
                {
                    style.width = Length::Px(bounds.width);
                    style.height = Length::Px(bounds.height);
                }
                (None, style)
            }
        };
        let kind = kind.unwrap_or_else(|| {
            drag.payload
                .text
                .clone()
                .map_or(NodeKind::Box, NodeKind::Text)
        });
        style.pointer_filter = PointerFilter::IgnoreTree;
        style.focus_mode = crate::FocusMode::None;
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
        self.input.drag_pointer =
            Some(self.drag_pointer_at(root, point, DispatchOptions::default()));
        Ok(())
    }
    fn detach_drag(&mut self, suppress_release: bool) -> Option<DragSession> {
        let drag = self.input.drag.take()?;
        self.input.drag_pointer = None;
        self.set_drag_over(None);
        if suppress_release {
            self.retire_button(drag.pointer, PointerButton::Primary);
        }
        if let Some(id) = self.input.drag_preview.take() {
            let _ = self.remove_subtree(id);
        }
        Some(drag)
    }
    pub(crate) fn cancel_drag(&mut self) -> bool {
        let Some(drag) = self.detach_drag(true) else {
            return false;
        };
        self.finish_drag(drag, None);
        true
    }

    fn finish_drag(&mut self, mut drag: DragSession, destination: Option<DropDestination>) {
        if drag.origin.tree == self.id() {
            drag.completions = None;
            let completed = drag.completion(destination.filter(|_| drag.is_live()), None);
            drop(drag);
            self.publish_drag_completion(completed);
        } else {
            drag.notify_origin(destination.map(|destination| self.track_drop(destination)));
        }
    }

    /// Captures a live destination for [`DragSession::complete`].
    pub fn capture_drop_destination(
        &mut self,
        root: NodeId,
        target: NodeId,
        zone: DropZone,
    ) -> Option<DropReceipt> {
        self.kind(root)?;
        self.kind(target)?;
        let destination = self.drop_destination(root, target, zone);
        Some(self.track_drop(destination))
    }

    fn drop_destination(&self, root: NodeId, target: NodeId, zone: DropZone) -> DropDestination {
        DropDestination {
            surface: self.surface_origin(root),
            target,
            target_identity: self.semantics_id(target),
            zone,
        }
    }

    fn track_drop(&mut self, destination: DropDestination) -> DropReceipt {
        let targets = &mut self.input.pending_drop_targets;
        targets.retain(|_, lifetime| Arc::weak_count(lifetime) != 0);
        let lifetime = targets.entry(destination.target).or_default();
        DropReceipt {
            destination,
            lifetime: Arc::downgrade(lifetime),
        }
    }

    pub(crate) fn invalidate_drop_destination(&mut self, node: NodeId) {
        self.input.pending_drop_targets.remove(&node);
    }

    /// Whether another tree completed a transferred drag since the last drain.
    pub fn has_pending_drag_events(&self) -> bool {
        self.input.drag_completions.as_ref().is_some_and(|inbox| {
            !inbox
                .0
                .lock()
                .unwrap_or_else(|error| error.into_inner())
                .is_empty()
        })
    }

    /// Delivers terminal events from transferred drags before resolving authored actions.
    pub fn flush_drag_events(&mut self) {
        let Some(inbox) = &self.input.drag_completions else {
            return;
        };
        let events =
            std::mem::take(&mut *inbox.0.lock().unwrap_or_else(|error| error.into_inner()));
        if events.is_empty() {
            return;
        }
        for event in events {
            self.publish_drag_completion(event);
        }
    }

    fn publish_drag_completion(&mut self, completed: CompletedDrag) {
        let target_revoked = completed
            .target_lifetime
            .is_some_and(|lifetime| lifetime.strong_count() == 0);
        let action = match completed.action {
            UiAction::DragEnd {
                source,
                payload,
                destination,
                source_kind,
                surface,
            } if target_revoked
                || destination.surface.tree == self.id() && !destination.is_valid_in(self)
                || self.kind(source).is_some() && self.semantics_id(source) != completed.entity =>
            {
                UiAction::DragCancel {
                    source,
                    payload,
                    source_kind,
                    surface,
                }
            }
            action => action,
        };
        let (source, source_kind, surface, route) = match &action {
            UiAction::DragEnd {
                source,
                source_kind,
                surface,
                ..
            } => (*source, *source_kind, *surface, EventKind::DragEnd),
            UiAction::DragCancel {
                source,
                source_kind,
                surface,
                ..
            } => (*source, *source_kind, *surface, EventKind::DragCancel),
            _ => unreachable!("drag completion contains a terminal action"),
        };
        let registered = self
            .input
            .drag_sources
            .get_mut(&source)
            .is_some_and(|source| {
                source.lifetime.take_if(|life| Arc::weak_count(life) == 0);
                source.registration == completed.registration && route_is_live(&source.owner)
            });
        self.emit_action(action);
        if registered && self.semantics_id(source) == completed.entity {
            self.with_input_origin(surface.root, SeatId::PRIMARY, |tree| {
                let _ = tree.trigger(source, &route, source_kind);
            });
        }
    }
    pub(crate) fn invalidate_drag_registration(&mut self, id: NodeId) {
        if let Some(source) = self.input.drag_sources.get_mut(&id) {
            source.registration = next_identity();
        }
    }

    pub(super) fn retire_drag_sources(&mut self, root: NodeId, subtree: bool) {
        if subtree {
            let mut sources = std::mem::take(&mut self.input.drag_sources);
            for (&id, source) in &mut sources {
                if source.lifetime.is_some() && (id == root || self.is_within(id, root)) {
                    source.lifetime = None;
                }
            }
            self.input.drag_sources = sources;
        } else if let Some(source) = self.input.drag_sources.get_mut(&root) {
            source.lifetime = None;
        }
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
                self.drag_source(*id).is_some()
                    || self.owns_activation(*id)
                    || self.interactive_viewport(*id)
            })?;
        let config = self.input.drag_sources.get_mut(&source)?;
        if !route_is_live(&config.owner)
            || config
                .lifetime
                .as_ref()
                .is_some_and(|life| Arc::weak_count(life) != 0)
        {
            return None;
        }
        let payload = Box::new(config.payload.clone());
        let life = Arc::new(());
        let lifetime = Arc::downgrade(&life);
        config.lifetime = Some(life);
        let registration = config.registration;
        let owner = config.owner.clone();
        let preview = config.preview.clone();
        let subtree = match preview.as_deref().map(|preview| &preview.content) {
            Some(DragPreviewContent::Subtree(node)) => Some((*node, self.semantics_id(*node))),
            _ => None,
        };
        let pointer = capture.spec.id;
        let mut drag = DragSession {
            source,
            pointer,
            default_effect: payload.effect,
            payload,
            effect_override: None,
            modifiers: self.input_modifiers(),
            preview,
            subtree,
            origin: self.surface_origin(root),
            lifetime: DragLifetime {
                registration,
                entity: self.semantics_id(source),
                source: lifetime,
                owner,
            },
            completions: None,
        };
        drag.update_effect();
        if self.resume_drag_session(root, drag, point).is_err() {
            self.retire_drag_sources(source, false);
            return None;
        }
        let _ = self.trigger(source, &EventKind::DragStart, pointer.source());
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
        allowed: impl Fn(NodeId, DropZone, &DropTarget) -> bool,
    ) -> Option<DropHit> {
        let hit = self.layer_hit::<false>(root, point, filter).0?;
        self.drop_target_from_hit(root, hit, point, kind, allowed)
    }

    fn drop_target_from_hit(
        &self,
        root: NodeId,
        hit: NodeId,
        point: [f32; 2],
        kind: DragKindId,
        allowed: impl Fn(NodeId, DropZone, &DropTarget) -> bool,
    ) -> Option<DropHit> {
        let drop_hit = |id| {
            let target = self.drop_target(id)?;
            if !target.accepts.contains(&kind) || self.eligibility(id).is_disabled() {
                return None;
            }
            let [left, top] = self.layout_point(id, point)?;
            let rect = self.bounds(id)?;
            if rect.width <= 0.0
                || rect.height <= 0.0
                || !rect.contains(left, top)
                || !self.can_interact_in(root, id, Interaction::Pointer)
            {
                return None;
            }
            let y = (top - rect.y) / rect.height;
            let split = |fraction: f32, before: f32, after: f32| {
                if fraction < before {
                    DropZone::Before
                } else if fraction >= after {
                    DropZone::After
                } else {
                    DropZone::Inside
                }
            };
            let zone = match target.zones {
                DropZones::Inside => DropZone::Inside,
                DropZones::Horizontal => split((left - rect.x) / rect.width, 1.0 / 3.0, 2.0 / 3.0),
                DropZones::Vertical => split(y, 1.0 / 3.0, 2.0 / 3.0),
                DropZones::VerticalSplit => split(y, 0.5, 0.5),
                DropZones::VerticalInset => split(y, 0.25, 0.75),
            };
            allowed(id, zone, target).then_some((id, zone))
        };
        for id in self.routed_ancestors(root, hit) {
            if let Some(hit) = drop_hit(id) {
                return Some(hit);
            }
            if self.styles.flags[id].stop_propagation() {
                break;
            }
        }
        None
    }

    /// Picks a current drag target at a stationary pointer after layout or scrolling.
    /// Hosts can supply the same shape and acceptance policies used for pointer dispatch.
    pub fn reconcile_drag_over(
        &mut self,
        root: NodeId,
        pointer: PointerId,
        point: [f32; 2],
        options: DispatchOptions<'_>,
    ) {
        if self.drag_surface() != Some(root) {
            return;
        }
        let Some(drag) = self.pointer_drag(pointer) else {
            return;
        };
        if !drag.is_live() {
            self.cancel_drag();
            return;
        }
        let position = self.drag_pointer_at(root, point, options);
        let over = self.pick_drag_target(root, position, drag, options);
        self.input.drag_pointer = Some(position);
        self.set_drag_over(over);
    }

    /// Refreshes a stationary drag after edge scrolling. Supply the current hit and drop policies.
    /// If a previously used policy is missing, clears the highlight and leaves the pick pending.
    pub fn reconcile_scrolled_drag_over(&mut self, options: DispatchOptions<'_>) {
        let Some(position) = self
            .input
            .drag_pointer
            .filter(|position| position.needs_rehit)
        else {
            return;
        };
        let Some((root, pointer)) = self
            .drag_surface()
            .zip(self.drag_session().map(DragSession::pointer))
        else {
            return;
        };
        if position.hit_filtered && options.hit_filter.is_none()
            || position.drop_filtered && options.drop_allowed.is_none()
        {
            self.set_drag_over(None);
            return;
        }
        self.reconcile_drag_over(root, pointer, position.point, options);
    }

    fn drag_pointer_at(
        &self,
        root: NodeId,
        point: [f32; 2],
        options: DispatchOptions<'_>,
    ) -> DragPointer {
        DragPointer {
            point,
            hit: self.layer_hit::<false>(root, point, options.hit_filter).0,
            needs_rehit: false,
            hit_filtered: options.hit_filter.is_some(),
            drop_filtered: options.drop_allowed.is_some(),
        }
    }

    fn pick_drag_target(
        &self,
        root: NodeId,
        position: DragPointer,
        drag: &DragSession,
        options: DispatchOptions<'_>,
    ) -> Option<DropHit> {
        let source = self.local_drag_source(drag);
        self.drop_target_from_hit(
            root,
            position.hit?,
            position.point,
            drag.payload.kind,
            |target, zone, config| {
                !source.is_some_and(|source| {
                    source == target
                        || (!config.allow_ui_descendant && self.is_within(target, source))
                }) && options
                    .drop_allowed
                    .is_none_or(|allowed| allowed(self, source, target, &drag.payload, zone))
            },
        )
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
                let options = DispatchOptions {
                    hit_filter: filters.hit,
                    drop_allowed: filters.drop,
                };
                let position = self.drag_pointer_at(root, point, options);
                let hit = self.pick_drag_target(root, position, drag, options);
                if matches!(phase, Up(_)) {
                    let drag = self.detach_drag(false)?;
                    let surface = self.surface_origin(root);
                    let destination =
                        hit.map(|(target, zone)| self.drop_destination(root, target, zone));
                    if let Some(DropDestination { target, zone, .. }) = destination {
                        self.emit_action(UiAction::DragDrop {
                            source,
                            target,
                            payload: (*drag.payload).clone(),
                            zone,
                            source_kind: id.source(),
                            surface,
                        });
                        let _ = self.trigger(target, &EventKind::Drop, id.source());
                        let _ = self.emit_cue(
                            target,
                            CueTrigger::Drop,
                            id.source(),
                            SeatId::PRIMARY,
                            point,
                        );
                    }
                    self.finish_drag(drag, destination);
                } else {
                    self.input.drag_pointer = Some(position);
                    self.move_drag_preview(point);
                    self.set_drag_over(hit);
                }
                hit
            }
            _ => self.drag_over(),
        };
        Some(InputResponse::routed(over.map(|over| over.0), true))
    }
}

fn route_is_live(owner: &Option<Weak<()>>) -> bool {
    owner.as_ref().is_none_or(|owner| owner.strong_count() != 0)
}

fn same_owner(left: &Option<Weak<()>>, right: &Option<Weak<()>>) -> bool {
    match (left, right) {
        (Some(left), Some(right)) => left.ptr_eq(right),
        (None, None) => true,
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn drag_lifetimes_keep_live_transfers_but_prune_finished_sessions() {
        let mut origin = UiTree::new();
        let root = origin.spawn(NodeKind::Box, NodeStyle::default());
        let add_source = |tree: &mut UiTree, x| {
            let id = tree
                .spawn_child(root, NodeKind::Box, NodeStyle::default())
                .unwrap();
            tree.set_bounds(id, Rect::new(x, 0.0, 40.0, 40.0));
            tree.set_drag_source(id, Some(DragPayload::new(DragKindId(1), 1)));
            id
        };
        let source = add_source(&mut origin, 0.0);
        let other = add_source(&mut origin, 50.0);
        let pointer = PointerId::Mouse;
        let primary = PointerButton::Primary;
        let start = |tree: &mut UiTree, x| {
            let _ = tree.dispatch(
                root,
                PointerPhase::Down(primary).at(pointer, [x, 5.0]),
                Default::default(),
            );
            let _ = tree.dispatch(
                root,
                PointerPhase::Move([10.0, 0.0]).at(pointer, [x + 10.0, 5.0]),
                Default::default(),
            );
            assert!(tree.drag_session().is_some());
        };
        let release = |tree: &mut UiTree, root| {
            let _ = tree.dispatch(
                root,
                PointerPhase::Up(primary).at(pointer, [15.0, 5.0]),
                Default::default(),
            );
        };

        start(&mut origin, 5.0);
        assert!(origin.drag_source_active(source));
        release(&mut origin, root);
        assert!(!origin.drag_source_active(source));
        assert!(origin.input.drag_sources[&source].lifetime.is_none());

        start(&mut origin, 5.0);
        let session = origin.take_drag_session().unwrap();
        let mut receiver = UiTree::new();
        let receiver_root = receiver.spawn(NodeKind::Box, NodeStyle::default());
        receiver
            .resume_drag_session(receiver_root, session, [15.0, 5.0])
            .unwrap();
        assert!(origin.input.drag_sources[&source].lifetime.is_some());
        assert!(origin.drag_source_active(source));
        release(&mut receiver, receiver_root);
        assert!(!origin.drag_source_active(source));

        origin.flush_drag_events();
        start(&mut origin, 55.0);
        assert!(origin.input.drag_sources[&other].lifetime.is_some());
        assert!(origin.input.drag_sources[&source].lifetime.is_none());
    }

    #[test]
    fn plain_button_motion_leaves_unrelated_drag_lifetimes_untouched() {
        let mut tree = UiTree::new();
        let root = tree.spawn(NodeKind::Box, NodeStyle::default());
        let button = tree
            .spawn_child(root, NodeKind::Box, NodeStyle::default())
            .unwrap();
        tree.set_bounds(button, Rect::new(0.0, 0.0, 40.0, 40.0));
        tree.set_control_activation(button, true);
        let mut sources = Vec::new();
        for handle in 0..128 {
            let id = tree.spawn(NodeKind::Box, NodeStyle::default());
            tree.set_drag_source(id, Some(DragPayload::new(DragKindId(1), handle)));
            tree.input.drag_sources.get_mut(&id).unwrap().lifetime = Some(Arc::new(()));
            sources.push(id);
        }
        let _ = tree.dispatch(
            root,
            PointerPhase::Down(PointerButton::Primary).at(PointerId::Mouse, [5.0, 5.0]),
            Default::default(),
        );
        let _ = tree.dispatch(
            root,
            PointerPhase::Move([12.0, 0.0]).at(PointerId::Mouse, [17.0, 5.0]),
            Default::default(),
        );
        assert!(tree.drag_session().is_none());
        assert!(
            sources
                .iter()
                .all(|id| tree.input.drag_sources[id].lifetime.is_some())
        );
    }
}
