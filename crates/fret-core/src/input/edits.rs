use std::sync::{
    Arc, Mutex, Weak,
    atomic::{AtomicU64, Ordering},
};

use super::{
    ChangeReason, ChangeSource, CommandContext, EditMode, EditPhase, EventKind, SeatId,
    SurfaceOrigin, TransactionId, UiAction,
};
use crate::{NodeId, PathId, UiTree};
use slotmap::SparseSecondaryMap;
use smallvec::SmallVec;

/// A retained node event awaiting evaluation by the owner of its data bindings.
#[derive(Debug, Clone)]
pub struct AuthoredEvent {
    pub source: NodeId,
    pub origin: NodeId,
    origin_entity: u64,
    pub handler: u64,
    pub payload: Option<crate::UiValue>,
    pub source_kind: ChangeSource,
    pub seat: SeatId,
    pub surface: SurfaceOrigin,
    pub tx: TransactionId,
    pub point: Option<[f32; 2]>,
    pub command_context: Option<Arc<CommandContext>>,
    pub entity: u64,
    pub transition_epoch: Option<u64>,
    input_stamp: Option<InputStamp>,
}

/// Immutable input captured when a controller delivers a mounted event route.
#[derive(Debug)]
pub struct AuthoredEventInput {
    pub source_kind: ChangeSource,
    pub seat: SeatId,
    pub surface: SurfaceOrigin,
    pub tx: TransactionId,
    pub point: Option<[f32; 2]>,
    pub command_context: Option<Arc<CommandContext>>,
    pub payload: Option<crate::UiValue>,
}

#[derive(Debug)]
pub struct InputRoleBinding(Mutex<(SeatId, u64)>);

impl InputRoleBinding {
    pub fn new(seat: SeatId) -> Self {
        Self(Mutex::new((seat, 0)))
    }

    pub fn rebind(&self, seat: SeatId) -> bool {
        let mut state = self
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if state.0 == seat {
            return false;
        }
        *state = (seat, state.1 + 1);
        true
    }

    fn snapshot(&self) -> (SeatId, u64) {
        *self
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    pub fn seat(&self) -> SeatId {
        self.snapshot().0
    }
}

#[derive(Debug, Clone)]
pub struct AuthoredInputRoute {
    pub surface_generation: Arc<AtomicU64>,
    pub origin_seat: bool,
    pub roles: SmallVec<[Arc<InputRoleBinding>; 2]>,
}

#[derive(Debug, Clone)]
struct InputStamp {
    surface_generation: (Arc<AtomicU64>, u64),
    seat_generation: Option<u64>,
    roles: SmallVec<[RoleStamp; 2]>,
}

#[derive(Debug, Clone)]
struct RoleStamp {
    role: Arc<InputRoleBinding>,
    seat: SeatId,
    role_generation: u64,
    seat_generation: u64,
}

impl AuthoredInputRoute {
    fn stamp(&self, tree: &UiTree, seat: SeatId) -> InputStamp {
        InputStamp {
            surface_generation: (
                self.surface_generation.clone(),
                self.surface_generation.load(Ordering::Relaxed),
            ),
            seat_generation: self.origin_seat.then(|| tree.input_seat_generation(seat)),
            roles: self
                .roles
                .iter()
                .map(|role| {
                    let (seat, role_generation) = role.snapshot();
                    RoleStamp {
                        role: role.clone(),
                        seat,
                        role_generation,
                        seat_generation: tree.input_seat_generation(seat),
                    }
                })
                .collect(),
        }
    }
}

impl AuthoredEvent {
    pub fn input_is_current(&self, tree: &UiTree) -> bool {
        (self.origin == self.source
            || tree.kind(self.origin).is_some()
                && tree.semantics_id(self.origin) == self.origin_entity)
            && self.input_stamp.as_ref().is_none_or(|stamp| {
                stamp.surface_generation.0.load(Ordering::Relaxed) == stamp.surface_generation.1
                    && tree.kind(self.surface.root).is_some()
                    && stamp.seat_generation.is_none_or(|generation| {
                        generation == tree.input_seat_generation(self.seat)
                    })
                    && stamp.roles.iter().all(|stamp| {
                        stamp.role.snapshot() == (stamp.seat, stamp.role_generation)
                            && tree.input_seat_generation(stamp.seat) == stamp.seat_generation
                    })
            })
    }
}

#[derive(Debug, Clone, Copy)]
struct EditOrigin {
    path: PathId,
    seat: SeatId,
    surface: SurfaceOrigin,
    tx: TransactionId,
    source_kind: ChangeSource,
}

#[derive(Debug)]
struct ActiveEdit {
    origin: EditOrigin,
    baseline: EditMode,
}

#[derive(Debug, Default)]
pub(super) struct Edits(SparseSecondaryMap<NodeId, SmallVec<[ActiveEdit; 1]>>);

type HandlerIds = SmallVec<[(EventKind, u64); 1]>;

#[derive(Debug)]
struct NodeHandlers {
    ids: HandlerIds,
    owner: Weak<()>,
    input: SmallVec<[(u64, AuthoredInputRoute); 1]>,
}

pub type CompletionStamps = SmallVec<[(usize, NodeId, u64); 2]>;

#[derive(Debug, Default)]
pub(super) struct Handlers {
    nodes: SparseSecondaryMap<NodeId, NodeHandlers>,
    pub(super) pending: Vec<(usize, AuthoredEvent)>,
    completions: CompletionStamps,
}

impl Handlers {
    pub(super) fn retain_actions(
        &mut self,
        actions: &mut Vec<UiAction>,
        mut keep: impl FnMut(&UiAction, Option<(NodeId, u64)>) -> bool,
    ) {
        let mut events = self.pending.iter_mut().peekable();
        let mut completions = std::mem::take(&mut self.completions).into_iter().peekable();
        let mut original = 0;
        let mut retained = 0;
        actions.retain(|action| {
            while let Some((offset, _)) = events.next_if(|(offset, _)| *offset <= original) {
                *offset = retained;
            }
            let completion = completions.next_if(|(offset, _, _)| *offset == original);
            let keep = keep(action, completion.map(|(_, node, epoch)| (node, epoch)));
            if keep && let Some((_, node, epoch)) = completion {
                self.completions.push((retained, node, epoch));
            }
            original += 1;
            retained += usize::from(keep);
            keep
        });
        for (offset, _) in events {
            *offset = retained;
        }
    }
}

impl UiTree {
    pub(crate) fn invalidate_transition_completions(&mut self, node: NodeId, epoch: u64) {
        let handlers = &mut self.input.handlers;
        handlers
            .pending
            .retain(|(_, event)| event.source != node || event.transition_epoch != Some(epoch));
        if handlers
            .completions
            .iter()
            .any(|&(_, id, serial)| id == node && serial == epoch)
        {
            handlers.retain_actions(&mut self.input.actions, |_, stamp| {
                stamp != Some((node, epoch))
            });
        }
    }

    pub(crate) fn trigger_transition_completion(
        &mut self,
        node: NodeId,
        event: &EventKind,
        source: ChangeSource,
        seat: SeatId,
        epoch: u64,
    ) {
        let offset = self.input.actions.len();
        let deferred = self.input.handlers.pending.len();
        let _ = self.trigger_for_seat(node, event, source, seat);
        if self.input.actions.len() > offset {
            self.input.handlers.completions.push((offset, node, epoch));
        }
        if self.input.handlers.pending.len() > deferred {
            self.input.handlers.pending[deferred].1.transition_epoch = Some(epoch);
        }
    }

    pub(super) fn clear_completion_stamps(&mut self) {
        self.input.handlers.completions.clear();
    }

    /// Returns the epoch for a naturally completed branch and releases its live stamp.
    /// A branch's node identity cannot be reopened once its owner removes it.
    pub fn finish_branch_exit(&mut self, node: NodeId) -> Option<u64> {
        if self.layers.contains(node)
            || !self
                .pseudo_state(node)
                .contains(crate::PseudoState::EXITING)
            || self.animation_running(node)
        {
            return None;
        }
        self.motion.transition_epochs.remove(&node)
    }

    pub fn has_transition_completion(&self, node: NodeId, epoch: u64) -> bool {
        self.input
            .handlers
            .pending
            .iter()
            .any(|(_, event)| event.source == node && event.transition_epoch == Some(epoch))
    }

    pub(crate) fn retire_recycled_output(&mut self, nodes: &rustc_hash::FxHashSet<NodeId>) {
        self.input
            .handlers
            .pending
            .retain(|(_, event)| !nodes.contains(&event.source));
        let tree = self.id();
        self.retain_actions(|action| match action {
            UiAction::Trigger {
                source,
                command_context,
                ..
            } => {
                !nodes.contains(source)
                    && command_context.as_ref().is_none_or(|context| {
                        std::iter::successors(Some(context.as_ref()), |context| context.opener())
                            .all(|context| {
                                !nodes.contains(&context.target())
                                    && context.focus().is_none_or(|focus| !nodes.contains(&focus))
                            })
                    })
            }
            UiAction::SetPath { source, phase, .. } => {
                *phase == EditPhase::Cancel || !nodes.contains(source)
            }
            UiAction::DragDrop { source, target, .. } => {
                !nodes.contains(target) && source.is_none_or(|source| !nodes.contains(&source))
            }
            UiAction::DragEnd {
                source,
                destination,
                ..
            } => {
                !nodes.contains(source)
                    && (destination.surface.tree != tree || !nodes.contains(&destination.target))
            }
            UiAction::ExternalFileDrop { target, .. } => !nodes.contains(target),
            UiAction::DragCancel { .. } => true,
        });
    }

    /// Queues an edit with the current input origin. A continuous edit keeps its `Begin` origin.
    pub fn emit_path_edit(
        &mut self,
        source: NodeId,
        path: PathId,
        mode: EditMode,
        phase: EditPhase,
        source_kind: ChangeSource,
    ) {
        self.emit_path_edit_with_reason(
            source,
            path,
            mode,
            phase,
            source_kind,
            ChangeReason::Programmatic,
        );
    }

    pub fn emit_path_edit_with_reason(
        &mut self,
        source: NodeId,
        path: PathId,
        mode: EditMode,
        phase: EditPhase,
        source_kind: ChangeSource,
        reason: ChangeReason,
    ) {
        let seat = self.event_seat();
        let active = match phase {
            EditPhase::Begin | EditPhase::Live => {
                self.input.edits.0.get(source).and_then(|edits| {
                    edits
                        .iter()
                        .find(|edit| edit.origin.path == path && edit.origin.seat == seat)
                        .map(|edit| edit.origin)
                })
            }
            EditPhase::Commit | EditPhase::Cancel => self
                .finish_path_edit(source, path, seat, source_kind)
                .map(|edit| edit.origin),
        };
        if phase == EditPhase::Begin && active.is_some() {
            return;
        }
        if phase == EditPhase::Cancel && active.is_none() {
            return;
        }
        let origin = active.unwrap_or_else(|| {
            let (surface, tx) = self.trigger_origin(source);
            EditOrigin {
                path,
                seat,
                surface,
                tx,
                source_kind,
            }
        });
        let baseline = (phase == EditPhase::Begin).then(|| match &mode {
            EditMode::Absolute(_) => mode.clone(),
            EditMode::RelativeDelta(_) => EditMode::RelativeDelta(0.0),
        });
        let previous = self.input.actions.len();
        self.emit_edit_from(source, origin, mode, phase, source_kind, reason);
        if let Some(baseline) = baseline.filter(|_| self.input.actions.len() != previous)
            && let Some(entry) = self.input.edits.0.entry(source)
        {
            entry.or_default().push(ActiveEdit { origin, baseline });
        }
    }

    fn emit_edit_from(
        &mut self,
        source: NodeId,
        origin: EditOrigin,
        mode: EditMode,
        phase: EditPhase,
        source_kind: ChangeSource,
        reason: ChangeReason,
    ) {
        let EditOrigin {
            path,
            seat,
            surface,
            tx,
            ..
        } = origin;
        self.emit_action(UiAction::SetPath {
            source,
            path,
            mode,
            phase,
            source_kind,
            reason,
            seat,
            surface,
            tx,
            channel: None,
        });
    }

    /// Ends active edits before their node or write binding is retired.
    pub fn cancel_path_edits(&mut self, source: NodeId) {
        if let Some(edits) = self.input.edits.0.remove(source) {
            for ActiveEdit { origin, baseline } in edits {
                self.emit_edit_from(
                    source,
                    origin,
                    baseline,
                    EditPhase::Cancel,
                    origin.source_kind,
                    ChangeReason::Programmatic,
                );
            }
        }
    }

    pub(super) fn cancel_capture_path_edit(
        &mut self,
        source: NodeId,
        path: PathId,
        source_kind: ChangeSource,
        reason: ChangeReason,
    ) {
        let seat = self.event_seat();
        let edit =
            if let Some(edit) = self.finish_path_edit(source, path, seat, source_kind) {
                edit
            } else {
                // A capture can be retired by input from another seat. Its active edit
                // will be cancelled with that edit's saved origin when the node retires.
                let other_seat_is_editing = self
                    .input
                    .edits
                    .0
                    .get(source)
                    .is_some_and(|edits| edits.iter().any(|edit| edit.origin.path == path));
                if other_seat_is_editing || self.input.actions.iter().any(|action| matches!(action,
                UiAction::SetPath { source: node, path: target, phase: EditPhase::Cancel, .. }
                    if (*node, *target) == (source, path)
            )) {
                return;
            }
                let (surface, tx) = self.trigger_origin(source);
                ActiveEdit {
                    origin: EditOrigin {
                        path,
                        seat,
                        surface,
                        tx,
                        source_kind,
                    },
                    baseline: EditMode::Absolute(crate::UiValue::Null),
                }
            };
        self.emit_edit_from(
            source,
            edit.origin,
            edit.baseline,
            EditPhase::Cancel,
            source_kind,
            reason,
        );
    }

    fn finish_path_edit(
        &mut self,
        source: NodeId,
        path: PathId,
        seat: SeatId,
        kind: ChangeSource,
    ) -> Option<ActiveEdit> {
        let edits = self.input.edits.0.get_mut(source)?;
        let index = edits
            .iter()
            .position(|edit| edit.origin.path == path && edit.origin.seat == seat)
            .or_else(|| {
                (kind == ChangeSource::Programmatic)
                    .then(|| edits.iter().position(|edit| edit.origin.path == path))
                    .flatten()
            })?;
        let origin = edits.swap_remove(index);
        if edits.is_empty() {
            self.input.edits.0.remove(source);
        }
        Some(origin)
    }

    /// Replaces deferred event routes on this node. The data owner supplies the opaque IDs.
    pub fn set_authored_event_handlers(
        &mut self,
        node: NodeId,
        handlers: &[(EventKind, u64)],
        owner: Weak<()>,
    ) {
        self.set_scoped_authored_event_handlers(node, handlers, owner, SmallVec::new());
    }

    pub fn set_scoped_authored_event_handlers(
        &mut self,
        node: NodeId,
        handlers: &[(EventKind, u64)],
        owner: Weak<()>,
        input: SmallVec<[(u64, AuthoredInputRoute); 1]>,
    ) {
        let before = [EventKind::Click, EventKind::ContextMenu]
            .map(|event| self.has_node_event(node, &event));
        if handlers.is_empty() {
            self.input.handlers.nodes.remove(node);
        } else if self.kind(node).is_some() {
            self.input.handlers.nodes.insert(
                node,
                NodeHandlers {
                    ids: handlers.iter().cloned().collect(),
                    owner,
                    input,
                },
            );
        }
        let after = [EventKind::Click, EventKind::ContextMenu]
            .map(|event| self.has_node_event(node, &event));
        if before != after {
            self.mark_semantics(node);
        }
    }

    pub fn has_node_event(&self, node: NodeId, event: &EventKind) -> bool {
        self.event_action(node, event).is_some()
            || self.authored_handler(node, event).is_some()
            || *event == EventKind::Click && self.text_clear_target(node).is_some()
    }

    pub fn authored_handler(&self, node: NodeId, event: &EventKind) -> Option<u64> {
        let handlers = self.input.handlers.nodes.get(node)?;
        if handlers.owner.strong_count() == 0 {
            return None;
        }
        handlers
            .ids
            .iter()
            .rfind(|(kind, _)| kind == event)
            .map(|(_, id)| *id)
    }

    pub(super) fn queue_authored_event(
        &mut self,
        source: NodeId,
        event: &EventKind,
        source_kind: ChangeSource,
        seat: SeatId,
        point: Option<[f32; 2]>,
        command_context: Option<Arc<CommandContext>>,
    ) -> bool {
        let Some(handler) = self.authored_handler(source, event) else {
            return false;
        };
        let (surface, tx) = self.trigger_origin(source);
        self.queue_scoped_authored_event(
            source,
            source,
            event,
            handler,
            AuthoredEventInput {
                source_kind,
                seat,
                surface,
                tx,
                point,
                command_context,
                payload: None,
            },
        )
    }

    /// Queues a mount-owned route only while the armed handler generation is current.
    pub fn queue_scoped_authored_event(
        &mut self,
        source: NodeId,
        origin: NodeId,
        event: &EventKind,
        handler: u64,
        input: AuthoredEventInput,
    ) -> bool {
        if self.authored_handler(source, event) != Some(handler)
            || input.surface.tree != self.id()
            || !self.accepts_trigger_payload(origin, input.payload.as_ref())
        {
            return false;
        }
        let AuthoredEventInput {
            source_kind,
            seat,
            surface,
            tx,
            point,
            command_context,
            payload,
        } = input;
        let command_context =
            command_context.or_else(|| self.layer_selection_context(source, seat));
        let entity = self.semantics_id(source);
        let input_stamp = self
            .input
            .handlers
            .nodes
            .get(source)
            .and_then(|handlers| handlers.input.iter().find(|(id, _)| *id == handler))
            .map(|(_, route)| route.stamp(self, seat));
        self.input.handlers.pending.push((
            self.input.actions.len(),
            AuthoredEvent {
                source,
                origin,
                origin_entity: self.semantics_id(origin),
                handler,
                payload,
                source_kind,
                seat,
                surface,
                tx,
                point,
                entity,
                command_context,
                transition_epoch: None,
                input_stamp,
            },
        ));
        true
    }

    /// Drains deferred events with their positions in the ordinary action queue.
    pub fn take_authored_events(&mut self) -> Vec<(usize, AuthoredEvent)> {
        std::mem::take(&mut self.input.handlers.pending)
    }

    /// Cancels deferred requests made by a retired control edit.
    pub fn cancel_authored_transaction(&mut self, source: NodeId, tx: TransactionId) {
        self.input
            .handlers
            .pending
            .retain(|(_, event)| event.source != source || event.tx != tx);
    }

    /// Replaces queued actions after their data owner has resolved the deferred event positions.
    pub fn resolve_action_queue(
        &mut self,
        resolve: impl FnOnce(
            &Self,
            Vec<UiAction>,
            CompletionStamps,
        ) -> (Vec<UiAction>, CompletionStamps),
    ) {
        let actions = std::mem::take(&mut self.input.actions);
        let stamps = std::mem::take(&mut self.input.handlers.completions);
        (self.input.actions, self.input.handlers.completions) = resolve(self, actions, stamps);
    }

    pub(super) fn retire_authored_input(&mut self, node: NodeId) {
        self.input.handlers.nodes.remove(node);
        self.cancel_path_edits(node);
    }
}
