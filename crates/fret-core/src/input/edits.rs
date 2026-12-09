use std::sync::{
    Arc, Mutex, Weak,
    atomic::{AtomicU64, Ordering},
};

use super::{
    ChangeReason, ChangeSource, CommandContext, EditMode, EditPhase, EventKind, PenInput, SeatId,
    SurfaceOrigin, TransactionId, UiAction,
};
use crate::{CoreEditProposal, NodeId, OccupantId, PathId, UiTree, UiValue, value::VectorChannel};
use slotmap::SparseSecondaryMap;
use smallvec::SmallVec;

/// A retained node event awaiting evaluation by the owner of its data bindings.
#[derive(Debug, Clone)]
pub struct AuthoredEvent {
    /// Node on which the handler route was found.
    pub source: NodeId,
    /// Original node that caused the event before routing to the handler.
    pub origin: NodeId,
    source_occupant: OccupantId,
    origin_occupant: OccupantId,
    surface_occupant: Option<OccupantId>,
    /// Opaque handler ID assigned by the data owner.
    pub handler: u64,
    /// Authored event argument, when configured.
    pub payload: Option<crate::UiValue>,
    /// Input or application provenance of the event.
    pub source_kind: ChangeSource,
    /// Seat on whose behalf the handler was invoked.
    pub seat: SeatId,
    /// Presenting surface captured at dispatch.
    pub surface: SurfaceOrigin,
    /// Transaction shared with related actions and edits.
    pub tx: TransactionId,
    /// Surface-local logical point for a positioned event.
    pub point: Option<[f32; 2]>,
    /// Captured command context, such as a context menu's opening route.
    pub command_context: Option<Arc<CommandContext>>,
    /// Entity ID supplied by the caller, or zero for ordinary node events.
    pub entity: u64,
    /// Captured presence transition epoch when this event completes a transition.
    pub transition_epoch: Option<u64>,
    pen: Option<Arc<PenInput>>,
    input_stamp: Option<InputStamp>,
    edit: Option<CoreEditProposal>,
    dependency: Option<EditDependencyStamp>,
}

/// The editor and transaction whose applied receipt allows an authored event to run.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EditReceiptDependency {
    /// Editor occupancy that must still own the applied edit receipt.
    pub occupant: OccupantId,
    /// Transaction that must settle before delivery.
    pub tx: TransactionId,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct EditDependencyStamp {
    receipt: EditReceiptDependency,
    seat: SeatId,
    seat_generation: u64,
}

impl EditDependencyStamp {
    fn is_current(self, tree: &UiTree, surface: Option<OccupantId>) -> bool {
        self.receipt.occupant.is_live_in(tree)
            && surface.is_some_and(|surface| surface.is_live_in(tree))
            && self.seat_generation == tree.input_seat_generation(self.seat)
    }
}

enum AuthoredEventMetadata<'a> {
    None,
    Pen(&'a Arc<PenInput>),
    Edit(CoreEditProposal),
    AfterEdit(EditReceiptDependency),
}

/// Immutable input captured when a controller delivers a mounted event route.
#[derive(Debug)]
pub struct AuthoredEventInput {
    /// Input or application provenance to forward to the handler.
    pub source_kind: ChangeSource,
    /// Seat on whose behalf the controller delivers the event.
    pub seat: SeatId,
    /// Surface at which the input was routed.
    pub surface: SurfaceOrigin,
    /// Transaction carried by the originating dispatch.
    pub tx: TransactionId,
    /// Optional point in surface-local logical pixels.
    pub point: Option<[f32; 2]>,
    /// Optional captured command route associated with this input.
    pub command_context: Option<Arc<CommandContext>>,
    /// Argument of the authored event, independent of any edit metadata.
    pub payload: Option<crate::UiValue>,
}

impl AuthoredEventInput {
    /// Builds the edit metadata for the same dispatch. The authored payload keeps
    /// its declared shape, including when the underlying edit is relative.
    pub fn edit_proposal(
        &self,
        phase: EditPhase,
        mode: EditMode,
        reason: ChangeReason,
    ) -> CoreEditProposal {
        CoreEditProposal::new(self.tx, phase, mode, reason, self.seat, self.surface)
    }
}

#[derive(Debug)]
/// Shared association of an authored input role with a seat and binding generation.
pub struct InputRoleBinding(Mutex<(SeatId, u64)>);

impl InputRoleBinding {
    /// Creates a role assigned to `seat`, with no prior binding generation.
    pub fn new(seat: SeatId) -> Self {
        Self(Mutex::new((seat, 0)))
    }

    /// Changes the seat and invalidates previously stamped input when the binding changes.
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

    /// Reads the seat currently bound to the role.
    pub fn seat(&self) -> SeatId {
        self.snapshot().0
    }
}

#[derive(Debug, Clone)]
/// Generational admission checks for deferred authored input.
pub struct AuthoredInputRoute {
    /// Generation token shared with the owner of the presenting surface.
    pub surface_generation: Arc<AtomicU64>,
    /// Requires the originating seat generation to remain current through delivery.
    pub origin_seat: bool,
    /// Additional role bindings whose seat and generation must remain current.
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
    fn stamp(&self, tree: &UiTree, input: &AuthoredEventInput) -> InputStamp {
        InputStamp {
            surface_generation: (
                self.surface_generation.clone(),
                self.surface_generation.load(Ordering::Relaxed),
            ),
            seat_generation: self
                .origin_seat
                .then(|| tree.input_seat_generation(input.seat)),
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
    /// Stylus data attached to the pointer event that reached this handler.
    pub fn pen_input(&self) -> Option<&PenInput> {
        self.pen.as_deref()
    }

    /// Returns the captured occupant of the node that owns the handler.
    pub fn source_occupant(&self) -> OccupantId {
        self.source_occupant
    }

    /// Returns the captured occupant of the event's originating node.
    pub fn origin_occupant(&self) -> OccupantId {
        self.origin_occupant
    }

    /// Borrows the edit intent attached to this event, if any.
    pub fn edit_proposal(&self) -> Option<&CoreEditProposal> {
        self.edit.as_ref()
    }

    /// Returns the editor receipt required before this event may execute.
    pub fn edit_dependency(&self) -> Option<EditReceiptDependency> {
        self.dependency.map(|stamp| stamp.receipt)
    }

    /// Revalidates the captured occupants, edit, surface, seat, and role generations before delivery.
    pub fn input_is_current(&self, tree: &UiTree) -> bool {
        source_is_current(
            tree,
            self.source_occupant,
            self.transition_epoch,
            self.edit.as_ref(),
        ) && (self.origin == self.source || self.origin_occupant.is_live_in(tree))
            && self.edit.as_ref().is_none_or(|edit| {
                edit.occupant.is_some_and(|owner| owner.is_live_in(tree))
                    && self
                        .surface_occupant
                        .is_some_and(|surface| surface.is_live_in(tree))
            })
            && self
                .dependency
                .is_none_or(|stamp| stamp.is_current(tree, self.surface_occupant))
            && self.input_stamp.as_ref().is_none_or(|stamp| {
                stamp.surface_generation.0.load(Ordering::Relaxed) == stamp.surface_generation.1
                    && self
                        .surface_occupant
                        .is_some_and(|surface| surface.is_live_in(tree))
                    && stamp.seat_generation.is_none_or(|generation| {
                        generation == tree.input_seat_generation(self.seat)
                    })
                    && stamp.roles.iter().all(|stamp| {
                        stamp.role.snapshot() == (stamp.seat, stamp.role_generation)
                            && tree.input_seat_generation(stamp.seat) == stamp.seat_generation
                    })
            })
    }

    /// Routes the resolved edit of the winning writer. The expression supplies the
    /// absolute value and the original proposal supplies any cumulative delta or ratio.
    pub fn path_edit(
        &self,
        path: PathId,
        value: UiValue,
        channel: Option<VectorChannel>,
    ) -> UiAction {
        let mode = match self.edit.as_ref().map(|edit| (&edit.mode, edit.phase)) {
            Some((EditMode::RelativeDelta(delta), _)) => EditMode::RelativeDelta(*delta),
            Some((EditMode::ScaleRatio(_), EditPhase::Begin | EditPhase::Cancel)) => {
                EditMode::ScaleRatio(1.0)
            }
            Some((EditMode::ScaleRatio(ratio), _)) => EditMode::ScaleRatio(*ratio),
            _ => EditMode::Absolute(value),
        };
        UiAction::SetPath {
            source: self.origin,
            path,
            mode,
            phase: self
                .edit
                .as_ref()
                .map_or(EditPhase::Commit, |edit| edit.phase),
            source_kind: self.source_kind,
            reason: self
                .edit
                .as_ref()
                .map_or(ChangeReason::Programmatic, |edit| edit.reason),
            seat: self.seat,
            surface: self.surface,
            tx: self.tx,
            channel,
        }
    }

    /// Stamps an output of a deferred edit or transition at its resolved queue position.
    pub fn action_stamp(&self, offset: usize) -> Option<AuthoredActionStamp> {
        (self.edit.is_some() || self.transition_epoch.is_some() || self.dependency.is_some())
            .then(|| self.publication_stamp(offset))
    }

    /// Captures both occupants even for an ordinary authored trigger.
    pub fn publication_stamp(&self, offset: usize) -> AuthoredActionStamp {
        AuthoredActionStamp {
            offset,
            node: self.source,
            transition_epoch: self.transition_epoch,
            occupant: Some(self.source_occupant),
            origin_occupant: Some(self.origin_occupant),
            surface_occupant: self.surface_occupant,
            tx: Some(self.tx),
            edit: self.edit.clone(),
            dependency: self.dependency,
            session_commit: false,
        }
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

/// Queue position, node and transition epoch used by existing action resolvers.
pub type CompletionStamps = SmallVec<[(usize, NodeId, u64); 2]>;

/// An authored edit or transition completion's provenance at an action queue position.
#[derive(Debug, Clone, PartialEq)]
pub struct AuthoredActionStamp {
    /// Position of the action in the drained queue.
    pub offset: usize,
    /// Node associated with the stamped action.
    pub node: NodeId,
    /// Presence transition generation captured for a completion.
    pub transition_epoch: Option<u64>,
    /// Captured handler or writer occupancy, when stamped.
    pub occupant: Option<OccupantId>,
    /// Captured occupancy of the originating node, when stamped.
    pub origin_occupant: Option<OccupantId>,
    /// Captured occupancy of the presenting surface root, when stamped.
    pub surface_occupant: Option<OccupantId>,
    /// Edit transaction this action belongs to, when stamped.
    pub tx: Option<TransactionId>,
    /// Original edit proposal for delayed validation and settlement.
    pub edit: Option<CoreEditProposal>,
    pub(super) dependency: Option<EditDependencyStamp>,
    pub(super) session_commit: bool,
}

fn source_is_current(
    tree: &UiTree,
    occupant: OccupantId,
    transition_epoch: Option<u64>,
    edit: Option<&CoreEditProposal>,
) -> bool {
    occupant.is_live_in(tree)
        || transition_epoch.is_some()
            && edit.is_none()
            && occupant.tree == tree.id()
            && tree.kind(occupant.node).is_none()
}

impl AuthoredActionStamp {
    /// Verifies recorded occupant credentials, allowing a natural completion after
    /// removal. The data owner also checks the transition and mount generations.
    pub fn occupants_are_current(&self, tree: &UiTree) -> bool {
        self.occupant.is_none_or(|occupant| {
            source_is_current(tree, occupant, self.transition_epoch, self.edit.as_ref())
        }) && self
            .origin_occupant
            .is_none_or(|origin| self.occupant == Some(origin) || origin.is_live_in(tree))
            && self.edit.as_ref().is_none_or(|edit| {
                edit.occupant.is_some_and(|owner| owner.is_live_in(tree))
                    && self
                        .surface_occupant
                        .is_some_and(|surface| surface.is_live_in(tree))
            })
            && self
                .dependency
                .is_none_or(|stamp| stamp.is_current(tree, self.surface_occupant))
    }

    fn is_retired_by(&self, nodes: &rustc_hash::FxHashSet<NodeId>) -> bool {
        nodes.contains(&self.node)
            || self
                .origin_occupant
                .is_some_and(|owner| nodes.contains(&owner.node))
            || self
                .surface_occupant
                .is_some_and(|owner| nodes.contains(&owner.node))
            || self
                .edit
                .as_ref()
                .and_then(|edit| edit.occupant)
                .is_some_and(|owner| nodes.contains(&owner.node))
            || self
                .dependency
                .is_some_and(|stamp| nodes.contains(&stamp.receipt.occupant.node))
    }
}

fn action_transaction(action: &UiAction) -> Option<TransactionId> {
    match action {
        UiAction::Trigger { tx, .. } | UiAction::SetPath { tx, .. } => Some(*tx),
        _ => None,
    }
}

#[derive(Debug, Default)]
pub(super) struct Handlers {
    nodes: SparseSecondaryMap<NodeId, NodeHandlers>,
    pub(super) pending: Vec<(usize, AuthoredEvent)>,
    stamps: SmallVec<[AuthoredActionStamp; 2]>,
}

impl Handlers {
    pub(super) fn retain_actions(
        &mut self,
        actions: &mut Vec<UiAction>,
        mut keep: impl FnMut(&mut UiAction, &mut Option<AuthoredActionStamp>) -> bool,
    ) {
        let mut events = self.pending.iter_mut().peekable();
        let mut stamps = std::mem::take(&mut self.stamps).into_iter().peekable();
        let mut original = 0;
        let mut retained = 0;
        actions.retain_mut(|action| {
            while let Some((offset, _)) = events.next_if(|(offset, _)| *offset <= original) {
                *offset = retained;
            }
            let mut stamp = stamps.next_if(|stamp| stamp.offset == original);
            let keep = keep(action, &mut stamp);
            if keep && let Some(mut stamp) = stamp {
                stamp.offset = retained;
                self.stamps.push(stamp);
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
            .stamps
            .iter()
            .any(|stamp| stamp.node == node && stamp.transition_epoch == Some(epoch))
        {
            handlers.retain_actions(&mut self.input.actions, |_, stamp| {
                stamp
                    .as_ref()
                    .is_none_or(|stamp| stamp.node != node || stamp.transition_epoch != Some(epoch))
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
        if let Some(action) = self.input.actions.get(offset) {
            let surface_occupant = match action {
                UiAction::Trigger { surface, .. } | UiAction::SetPath { surface, .. } => {
                    self.occupant_id(surface.root)
                }
                _ => None,
            };
            let occupant = self.occupant_id(node);
            let stamp = AuthoredActionStamp {
                offset,
                node,
                transition_epoch: Some(epoch),
                occupant,
                origin_occupant: occupant,
                surface_occupant,
                tx: action_transaction(action),
                edit: None,
                dependency: None,
                session_commit: false,
            };
            self.input.handlers.stamps.push(stamp);
        }
        if self.input.handlers.pending.len() > deferred {
            self.input.handlers.pending[deferred].1.transition_epoch = Some(epoch);
        }
    }

    pub(super) fn clear_completion_stamps(&mut self) {
        self.input.handlers.stamps.clear();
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

    /// Reports whether a queued action or event completes the specified transition generation.
    pub fn has_transition_completion(&self, node: NodeId, epoch: u64) -> bool {
        self.input
            .handlers
            .pending
            .iter()
            .any(|(_, event)| event.source == node && event.transition_epoch == Some(epoch))
    }

    pub(crate) fn retire_recycled_output(&mut self, nodes: &rustc_hash::FxHashSet<NodeId>) {
        self.input.handlers.pending.retain(|(_, event)| {
            !nodes.contains(&event.source)
                && !nodes.contains(&event.origin)
                && !nodes.contains(&event.surface.root)
                && event
                    .edit
                    .as_ref()
                    .and_then(|edit| edit.occupant)
                    .is_none_or(|owner| !nodes.contains(&owner.node))
                && event
                    .edit_dependency()
                    .is_none_or(|edit| !nodes.contains(&edit.occupant.node))
        });
        let tree = self.id();
        self.retain_retired_output(|action, stamp| {
            if let UiAction::SetPath {
                phase: EditPhase::Cancel,
                ..
            } = action
            {
                return true;
            }
            if stamp.is_some_and(|stamp| stamp.is_retired_by(nodes)) {
                return false;
            }
            match action {
                UiAction::Trigger {
                    source,
                    command_context,
                    ..
                } => {
                    !nodes.contains(source)
                        && command_context.as_ref().is_none_or(|context| {
                            std::iter::successors(Some(context.as_ref()), |context| {
                                context.opener()
                            })
                            .all(|context| {
                                !nodes.contains(&context.target())
                                    && context.focus().is_none_or(|focus| !nodes.contains(&focus))
                            })
                        })
                }
                UiAction::SetPath { source, .. } => !nodes.contains(source),
                UiAction::DragDrop { source, target, .. } => {
                    !nodes.contains(target) && source.is_none_or(|source| !nodes.contains(&source))
                }
                UiAction::DragEnd {
                    source,
                    destination,
                    ..
                } => {
                    !nodes.contains(source)
                        && (destination.surface.tree != tree
                            || !nodes.contains(&destination.target))
                }
                UiAction::ExternalFileDrop { target, .. } => !nodes.contains(target),
                UiAction::DragCancel { .. } => true,
            }
        });
    }

    /// Retracts queued writes for a retiring mount or row while settling any open
    /// host transaction whose Commit was still queued.
    #[doc(hidden)]
    pub fn retire_queued_path_edits(&mut self, retires: impl Fn(NodeId, PathId) -> bool) {
        self.retain_retired_output(|action, _| {
            !matches!(action,
                UiAction::SetPath { source, path, phase, .. }
                if *phase != EditPhase::Cancel && retires(*source, *path)
            )
        });
    }

    fn retain_retired_output(
        &mut self,
        mut keep: impl FnMut(&UiAction, Option<&AuthoredActionStamp>) -> bool,
    ) {
        self.input
            .handlers
            .retain_actions(&mut self.input.actions, |action, stamp| {
                if keep(action, stamp.as_ref()) {
                    return true;
                }
                if let UiAction::SetPath {
                    phase,
                    mode,
                    reason,
                    ..
                } = action
                    && *phase == EditPhase::Commit
                    && stamp.as_ref().is_some_and(|stamp| stamp.session_commit)
                {
                    *phase = EditPhase::Cancel;
                    *mode = match mode {
                        EditMode::RelativeDelta(_) => EditMode::RelativeDelta(0.0),
                        EditMode::ScaleRatio(_) => EditMode::ScaleRatio(1.0),
                        EditMode::Absolute(_) => EditMode::Absolute(UiValue::Null),
                    };
                    *reason = ChangeReason::Programmatic;
                    *stamp = None;
                    return true;
                }
                false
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

    /// Emits a host path edit with explicit provenance in the current input transaction.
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
            EditMode::ScaleRatio(_) => EditMode::ScaleRatio(1.0),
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

    /// Replaces deferred routes and associates selected handlers with input admission stamps.
    /// The handler IDs belong to `owner`. Expiring that owner invalidates the routes.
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

    /// Checks for an action, live authored handler, or built-in text-clear route for this event.
    pub fn has_node_event(&self, node: NodeId, event: &EventKind) -> bool {
        self.event_action(node, event).is_some()
            || self.authored_handler(node, event).is_some()
            || *event == EventKind::Click && self.text_clear_target(node).is_some()
    }

    /// Returns the last matching handler ID while its data owner remains alive.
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

    pub(super) fn queue_routed_authored_event(
        &mut self,
        source: NodeId,
        event: &EventKind,
        source_kind: ChangeSource,
        seat: SeatId,
        pen: Option<&Arc<PenInput>>,
    ) -> bool {
        let Some(handler) = self.authored_handler(source, event) else {
            return false;
        };
        let (surface, tx) = self.trigger_origin(source);
        self.enqueue_authored_event(
            source,
            source,
            event,
            handler,
            AuthoredEventInput {
                source_kind,
                seat,
                surface,
                tx,
                point: None,
                command_context: None,
                payload: None,
            },
            pen.map_or(AuthoredEventMetadata::None, AuthoredEventMetadata::Pen),
        )
    }

    pub(super) fn queue_authored_event(
        &mut self,
        source: NodeId,
        event: &EventKind,
        input: AuthoredEventInput,
        pen: Option<&Arc<PenInput>>,
    ) -> bool {
        let Some(handler) = self.authored_handler(source, event) else {
            return false;
        };
        self.enqueue_authored_event(
            source,
            source,
            event,
            handler,
            input,
            pen.map_or(AuthoredEventMetadata::None, AuthoredEventMetadata::Pen),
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
        self.enqueue_authored_event(
            source,
            origin,
            event,
            handler,
            input,
            AuthoredEventMetadata::None,
        )
    }

    /// Queues a mounted edit with its original phase, mode, and provenance.
    /// An omitted occupant is captured from the originating node.
    pub fn queue_scoped_authored_edit(
        &mut self,
        source: NodeId,
        origin: NodeId,
        event: &EventKind,
        handler: u64,
        input: AuthoredEventInput,
        proposal: CoreEditProposal,
    ) -> bool {
        self.enqueue_authored_event(
            source,
            origin,
            event,
            handler,
            input,
            AuthoredEventMetadata::Edit(proposal),
        )
    }

    /// Queues an authored route contingent on the data owner's applied edit receipt.
    pub fn queue_scoped_authored_event_after_edit(
        &mut self,
        source: NodeId,
        origin: NodeId,
        event: &EventKind,
        handler: u64,
        input: AuthoredEventInput,
        receipt: EditReceiptDependency,
    ) -> bool {
        self.enqueue_authored_event(
            source,
            origin,
            event,
            handler,
            input,
            AuthoredEventMetadata::AfterEdit(receipt),
        )
    }

    fn enqueue_authored_event(
        &mut self,
        source: NodeId,
        origin: NodeId,
        event: &EventKind,
        handler: u64,
        input: AuthoredEventInput,
        metadata: AuthoredEventMetadata<'_>,
    ) -> bool {
        if (!event.allowed_during_exit()
            && (self.is_exiting_snapshot(source) || self.is_exiting_snapshot(origin)))
            || self.authored_handler(source, event) != Some(handler)
            || input.surface.tree != self.id()
            || !self.accepts_trigger_payload(origin, input.payload.as_ref())
        {
            return false;
        }
        let Some(source_occupant) = self.occupant_id(source) else {
            return false;
        };
        let origin_occupant = if origin == source {
            source_occupant
        } else if let Some(occupant) = self.occupant_id(origin) {
            occupant
        } else {
            return false;
        };
        let surface_occupant = self.occupant_id(input.surface.root);
        let mut edit = None;
        let mut dependency = None;
        let mut pen = None;
        if let AuthoredEventMetadata::Edit(mut proposal) = metadata {
            let owner = *proposal.occupant.get_or_insert(origin_occupant);
            let masked_editor =
                |node| self.is_text_input(node) && self.text_presentation(node).is_masked();
            if (proposal.tx, proposal.seat, proposal.surface)
                != (input.tx, input.seat, input.surface)
                || surface_occupant.is_none()
                || !owner.is_live_in(self)
                || masked_editor(origin)
                || masked_editor(owner.node)
                || match &proposal.mode {
                    EditMode::Absolute(value) => !self.accepts_trigger_payload(origin, Some(value)),
                    EditMode::RelativeDelta(delta) | EditMode::ScaleRatio(delta) => {
                        !delta.is_finite()
                    }
                }
            {
                return false;
            }
            edit = Some(proposal);
        } else if let AuthoredEventMetadata::AfterEdit(receipt) = metadata {
            if surface_occupant.is_none() || !receipt.occupant.is_live_in(self) {
                return false;
            }
            dependency = Some(EditDependencyStamp {
                receipt,
                seat: input.seat,
                seat_generation: self.input_seat_generation(input.seat),
            });
        } else if let AuthoredEventMetadata::Pen(input) = metadata {
            pen = Some(Arc::clone(input));
        }
        let input_stamp = self
            .input
            .handlers
            .nodes
            .get(source)
            .and_then(|handlers| handlers.input.iter().find(|(id, _)| *id == handler))
            .map(|(_, route)| route.stamp(self, &input));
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
        self.input.handlers.pending.push((
            self.input.actions.len(),
            AuthoredEvent {
                source,
                origin,
                source_occupant,
                origin_occupant,
                surface_occupant,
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
                pen,
                input_stamp,
                edit,
                dependency,
            },
        ));
        true
    }

    /// Drains deferred events with their positions in the ordinary action queue.
    pub fn take_authored_events(&mut self) -> Vec<(usize, AuthoredEvent)> {
        std::mem::take(&mut self.input.handlers.pending)
    }

    /// Reads the input queue for admission without consuming it. A failed admission can retry
    /// the same events with their original order and credentials.
    pub fn queued_authored_input(&self) -> (&[(usize, AuthoredEvent)], &[AuthoredActionStamp]) {
        (&self.input.handlers.pending, &self.input.handlers.stamps)
    }

    /// Consumes the prefix admitted by a successful data publication.
    #[doc(hidden)]
    pub fn consume_published_input(&mut self, actions: usize, events: usize) {
        if events != 0 {
            self.input.handlers.pending.drain(..events);
        }
        if actions != 0 {
            let mut remaining = actions;
            self.retain_actions(|_| {
                let keep = remaining == 0;
                remaining = remaining.saturating_sub(1);
                keep
            });
        }
    }

    /// Cancels deferred requests made by a retired control edit.
    pub fn cancel_authored_transaction(&mut self, source: NodeId, tx: TransactionId) {
        self.input.handlers.pending.retain(|(_, event)| {
            event.tx != tx
                || event.source != source
                    && event.origin != source
                    && event
                        .edit
                        .as_ref()
                        .and_then(|edit| edit.occupant)
                        .is_none_or(|owner| owner.node != source)
        });
    }

    /// Replaces queued actions and their legacy transition completion stamps.
    /// Use [`Self::resolve_action_queue_with_provenance`] to resolve authored edits.
    pub fn resolve_action_queue(
        &mut self,
        resolve: impl FnOnce(
            &Self,
            Vec<UiAction>,
            CompletionStamps,
        ) -> (Vec<UiAction>, CompletionStamps),
    ) {
        self.resolve_action_queue_with_provenance(|tree, actions, stamps| {
            let legacy = stamps
                .iter()
                .filter_map(|stamp| Some((stamp.offset, stamp.node, stamp.transition_epoch?)))
                .collect();
            let (actions, resolved) = resolve(tree, actions, legacy);
            let resolved = resolved
                .into_iter()
                .map(|(offset, node, epoch)| {
                    let tx = actions.get(offset).and_then(action_transaction);
                    let original = stamps.iter().find(|stamp| {
                        (stamp.node, stamp.transition_epoch, stamp.tx) == (node, Some(epoch), tx)
                    });
                    AuthoredActionStamp {
                        offset,
                        node,
                        transition_epoch: Some(epoch),
                        occupant: original.and_then(|stamp| stamp.occupant),
                        origin_occupant: original.and_then(|stamp| stamp.origin_occupant),
                        surface_occupant: original.and_then(|stamp| stamp.surface_occupant),
                        tx,
                        edit: original.and_then(|stamp| stamp.edit.clone()),
                        dependency: original.and_then(|stamp| stamp.dependency),
                        session_commit: original.is_some_and(|stamp| stamp.session_commit),
                    }
                })
                .collect();
            (actions, resolved)
        });
    }

    /// Resolves deferred events while preserving authored edit and completion provenance.
    /// Return stamps in action order with offsets updated to the output queue.
    pub fn resolve_action_queue_with_provenance(
        &mut self,
        resolve: impl FnOnce(
            &Self,
            Vec<UiAction>,
            SmallVec<[AuthoredActionStamp; 2]>,
        ) -> (Vec<UiAction>, SmallVec<[AuthoredActionStamp; 2]>),
    ) {
        let actions = std::mem::take(&mut self.input.actions);
        let stamps = std::mem::take(&mut self.input.handlers.stamps);
        let (actions, stamps) = resolve(self, actions, stamps);
        // A resolver can return a completion captured before its slot was rebound.
        let stale: SmallVec<[usize; 2]> = stamps
            .iter()
            .filter(|stamp| stamp.transition_epoch.is_some() && !stamp.occupants_are_current(self))
            .map(|stamp| stamp.offset)
            .collect();
        (self.input.actions, self.input.handlers.stamps) = (actions, stamps);
        if !stale.is_empty() {
            let mut stale = stale.into_iter().peekable();
            self.input
                .handlers
                .retain_actions(&mut self.input.actions, |_, stamp| {
                    stamp
                        .as_ref()
                        .is_none_or(|stamp| stale.next_if_eq(&stamp.offset).is_none())
                });
        }
    }

    pub(super) fn retire_authored_input(&mut self, node: NodeId) {
        self.input.handlers.nodes.remove(node);
        self.cancel_path_edits(node);
    }
}

impl EventKind {
    pub(super) fn allowed_during_exit(&self) -> bool {
        matches!(
            self,
            Self::AnimationStart | Self::AnimationCancel | Self::AnimationEnd | Self::TransitionEnd
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{ActionId, NodeKind, NodeStyle};
    use smallvec::smallvec;

    const HANDLER: u64 = 123;
    const SEAT: SeatId = SeatId(6);
    const TX: TransactionId = TransactionId(81);

    fn input(tree: &UiTree, surface: NodeId) -> AuthoredEventInput {
        AuthoredEventInput {
            source_kind: ChangeSource::Pen,
            seat: SEAT,
            surface: tree.surface_origin(surface),
            tx: TX,
            point: Some([3.0, 5.0]),
            command_context: None,
            payload: Some(UiValue::I64(42)),
        }
    }

    #[test]
    fn authored_dispatch_round_trips_every_edit_phase_and_mode() {
        let mut tree = UiTree::new();
        let source = tree.spawn(NodeKind::Box, NodeStyle::default());
        let origin = tree
            .spawn_child(source, NodeKind::Box, NodeStyle::default())
            .unwrap();
        let owner = Arc::new(());
        let kind = EventKind::named("change");
        tree.set_authored_event_handlers(
            source,
            &[(kind.clone(), HANDLER)],
            Arc::downgrade(&owner),
        );
        let source_occupant = tree.occupant_id(source).unwrap();
        let origin_occupant = tree.occupant_id(origin).unwrap();
        let surface = tree.surface_origin(source);
        let path = PathId(9);
        let channel = Some(VectorChannel::Y);
        let phases = [
            EditPhase::Begin,
            EditPhase::Live,
            EditPhase::Commit,
            EditPhase::Cancel,
        ];
        tree.emit_trigger(source, ActionId(4), None, ChangeSource::Programmatic, SEAT);
        for (phase, delta) in phases.into_iter().zip([0.0, 2.0, 5.0, 0.0]) {
            for mode in [
                EditMode::Absolute(UiValue::I64(12)),
                EditMode::RelativeDelta(delta),
            ] {
                let input = input(&tree, source);
                let proposal = input.edit_proposal(phase, mode, ChangeReason::Drag);
                assert!(
                    tree.queue_scoped_authored_edit(
                        source, origin, &kind, HANDLER, input, proposal
                    )
                );
            }
        }

        let events = tree.take_authored_events();
        assert_eq!(events.len(), 8);
        tree.resolve_action_queue_with_provenance(|tree, mut actions, mut stamps| {
            for ((offset, event), (phase, delta)) in events.into_iter().zip(
                phases
                    .into_iter()
                    .zip([0.0, 2.0, 5.0, 0.0])
                    .flat_map(|(phase, delta)| [(phase, None), (phase, Some(delta))]),
            ) {
                assert_eq!(offset, 1);
                assert!(event.input_is_current(tree));
                assert_eq!(event.source_occupant(), source_occupant);
                assert_eq!(event.origin_occupant(), origin_occupant);
                assert_eq!(event.seat, SEAT);
                assert_eq!(event.surface, surface);
                assert_eq!(event.tx, TX);
                assert_eq!(event.point, Some([3.0, 5.0]));
                assert_eq!(event.payload, Some(UiValue::I64(42)));
                let proposal = event.edit_proposal().unwrap();
                assert_eq!(proposal.relative_delta(), delta);
                assert_eq!(
                    proposal.absolute_value(),
                    delta.is_none().then_some(&UiValue::I64(12))
                );
                assert_eq!(proposal.occupant, Some(origin_occupant));
                assert_eq!(proposal.phase, phase);

                let action = event.path_edit(path, UiValue::I64(21), channel);
                assert_eq!(
                    action,
                    UiAction::SetPath {
                        source: origin,
                        path,
                        phase,
                        mode: delta.map_or(
                            EditMode::Absolute(UiValue::I64(21)),
                            EditMode::RelativeDelta
                        ),
                        source_kind: ChangeSource::Pen,
                        reason: ChangeReason::Drag,
                        seat: SEAT,
                        surface,
                        tx: TX,
                        channel,
                    }
                );
                let stamp = event.action_stamp(actions.len()).unwrap();
                assert_eq!(stamp.occupant, Some(source_occupant));
                assert_eq!(stamp.origin_occupant, Some(origin_occupant));
                assert_eq!(stamp.surface_occupant, Some(source_occupant));
                assert_eq!(stamp.tx, Some(TX));
                assert_eq!(stamp.edit.as_ref(), Some(proposal));
                assert_eq!(stamp.transition_epoch, None);
                assert!(stamp.occupants_are_current(tree));
                stamps.push(stamp);
                actions.push(action);
            }
            (actions, stamps)
        });

        tree.retain_actions(|action| matches!(action, UiAction::SetPath { .. }));
        tree.resolve_action_queue_with_provenance(|_, actions, stamps| {
            assert_eq!(actions.len(), 8);
            assert_eq!(stamps.len(), actions.len());
            for (index, (action, stamp)) in actions.iter().zip(&stamps).enumerate() {
                assert_eq!(stamp.offset, index);
                assert_eq!(action_transaction(action), stamp.tx);
                assert_eq!(stamp.edit.as_ref().unwrap().phase, phases[index / 2]);
            }
            (actions, stamps)
        });
    }

    #[test]
    fn scoped_edit_credentials_expire_independently() {
        let mut tree = UiTree::new();
        let surface = tree.spawn(NodeKind::Box, NodeStyle::default());
        let source = tree.spawn(NodeKind::Box, NodeStyle::default());
        let origin = tree
            .spawn_child(source, NodeKind::Box, NodeStyle::default())
            .unwrap();
        let edit_owner = tree.spawn(NodeKind::Box, NodeStyle::default());
        let owner = Arc::new(());
        let kind = EventKind::named("change");
        let generation = Arc::new(AtomicU64::new(3));
        let role_seat = SeatId(7);
        let role = Arc::new(InputRoleBinding::new(role_seat));
        tree.set_scoped_authored_event_handlers(
            source,
            &[(kind.clone(), HANDLER)],
            Arc::downgrade(&owner),
            smallvec![(
                HANDLER,
                AuthoredInputRoute {
                    surface_generation: generation.clone(),
                    origin_seat: true,
                    roles: smallvec![role.clone()],
                }
            )],
        );
        let capture = |tree: &mut UiTree| {
            let input = input(tree, surface);
            let proposal = input
                .edit_proposal(
                    EditPhase::Live,
                    EditMode::RelativeDelta(2.0),
                    ChangeReason::Drag,
                )
                .with_occupant(tree.occupant_id(edit_owner).unwrap());
            assert!(
                tree.queue_scoped_authored_edit(source, origin, &kind, HANDLER, input, proposal)
            );
            let (_, event) = tree.take_authored_events().pop().unwrap();
            assert!(event.input_is_current(tree));
            event
        };

        let event = capture(&mut tree);
        assert!(role.rebind(SeatId(8)));
        assert!(role.rebind(role_seat));
        assert!(!event.input_is_current(&tree));

        let event = capture(&mut tree);
        tree.retire_input_seat(role_seat);
        assert!(!event.input_is_current(&tree));
        let event = capture(&mut tree);
        tree.retire_input_seat(SEAT);
        assert!(!event.input_is_current(&tree));
        let event = capture(&mut tree);
        generation.fetch_add(1, Ordering::Relaxed);
        assert!(!event.input_is_current(&tree));

        for node in [surface, origin, edit_owner, source] {
            let event = capture(&mut tree);
            tree.retire_occupant(node).unwrap();
            assert!(!event.input_is_current(&tree));
        }
        let stale_owner = capture(&mut tree)
            .edit_proposal()
            .unwrap()
            .occupant
            .unwrap();
        tree.retire_occupant(edit_owner).unwrap();
        let input = input(&tree, surface);
        let proposal = input.edit_proposal(
            EditPhase::Commit,
            EditMode::RelativeDelta(2.0),
            ChangeReason::Drag,
        );
        assert!(!tree.queue_scoped_authored_edit(
            source,
            origin,
            &kind,
            HANDLER,
            input,
            proposal.with_occupant(stale_owner)
        ));
    }

    #[test]
    fn legacy_event_literals_and_natural_completion_remain_resolvable() {
        let mut tree = UiTree::new();
        let root = tree.spawn(NodeKind::Box, NodeStyle::default());
        let source = tree
            .spawn_child(root, NodeKind::Box, NodeStyle::default())
            .unwrap();
        let owner = Arc::new(());
        let kind = EventKind::TransitionEnd;
        tree.set_authored_event_handlers(
            source,
            &[(kind.clone(), HANDLER)],
            Arc::downgrade(&owner),
        );
        assert!(tree.queue_scoped_authored_event(
            source,
            source,
            &kind,
            HANDLER,
            input(&tree, root)
        ));
        let (_, event) = tree.take_authored_events().pop().unwrap();
        assert!(event.edit_proposal().is_none());
        assert!(event.action_stamp(0).is_none());
        assert!(matches!(
            event.path_edit(PathId(3), UiValue::Bool(true), None),
            UiAction::SetPath {
                phase: EditPhase::Commit,
                mode: EditMode::Absolute(UiValue::Bool(true)),
                reason: ChangeReason::Programmatic,
                ..
            }
        ));

        let epoch = 7;
        let occupant = tree.occupant_id(source).unwrap();
        tree.trigger_transition_completion(source, &kind, ChangeSource::Programmatic, SEAT, epoch);
        assert!(tree.remove_subtree(source));
        let (_, event) = tree.take_authored_events().pop().unwrap();
        assert!(event.input_is_current(&tree));
        let stamp = event.action_stamp(0).unwrap();
        assert_eq!(stamp.transition_epoch, Some(epoch));
        assert_eq!(stamp.occupant, Some(occupant));
        assert_eq!(stamp.tx, Some(event.tx));
        assert!(!occupant.is_live_in(&tree));
        assert!(stamp.occupants_are_current(&tree));
    }

    #[test]
    fn retired_writer_invalidates_deferred_and_resolved_edits() {
        let mut tree = UiTree::new();
        let source = tree.spawn(NodeKind::Box, NodeStyle::default());
        let writer = tree
            .spawn_child(source, NodeKind::Box, NodeStyle::default())
            .unwrap();
        let owner = Arc::new(());
        let kind = EventKind::named("change");
        tree.set_authored_event_handlers(
            source,
            &[(kind.clone(), HANDLER)],
            Arc::downgrade(&owner),
        );
        let queue_edit = |tree: &mut UiTree, phase| {
            let input = input(tree, source);
            let proposal = input
                .edit_proposal(phase, EditMode::RelativeDelta(5.0), ChangeReason::Drag)
                .with_occupant(tree.occupant_id(writer).unwrap());
            assert!(
                tree.queue_scoped_authored_edit(source, source, &kind, HANDLER, input, proposal)
            );
        };

        queue_edit(&mut tree, EditPhase::Live);
        tree.cancel_authored_transaction(writer, TX);
        assert!(tree.take_authored_events().is_empty());
        queue_edit(&mut tree, EditPhase::Commit);
        queue_edit(&mut tree, EditPhase::Cancel);
        let events = tree.take_authored_events();
        tree.resolve_action_queue_with_provenance(|_, mut actions, mut stamps| {
            for (_, event) in events {
                stamps.extend(event.action_stamp(actions.len()));
                actions.push(event.path_edit(PathId(1), UiValue::Null, None));
            }
            (actions, stamps)
        });
        queue_edit(&mut tree, EditPhase::Live);
        tree.retire_occupant(writer).unwrap();
        tree.resolve_action_queue_with_provenance(|tree, actions, stamps| {
            assert!(
                stamps
                    .iter()
                    .all(|stamp| !stamp.occupants_are_current(tree))
            );
            (actions, stamps)
        });
        tree.retire_recycled_output(&[writer].into_iter().collect());
        assert!(tree.take_authored_events().is_empty());
        tree.resolve_action_queue_with_provenance(|_, actions, stamps| {
            assert_eq!(actions.len(), 1);
            assert!(matches!(
                actions[0],
                UiAction::SetPath {
                    phase: EditPhase::Cancel,
                    ..
                }
            ));
            assert_eq!(stamps.len(), 1);
            assert_eq!(stamps[0].offset, 0);
            (actions, stamps)
        });
    }

    #[test]
    fn legacy_completion_stamps_preserve_captured_occupant_after_queue_reindex() {
        let mut tree = UiTree::new();
        let source = tree.spawn(NodeKind::Box, NodeStyle::default());
        let kind = EventKind::TransitionEnd;
        let epoch = 7;
        let occupant = tree.occupant_id(source).unwrap();
        tree.set_event_actions(source, &[(kind.clone(), ActionId(2))]);
        tree.emit_trigger(source, ActionId(1), None, ChangeSource::Mouse, SEAT);
        tree.trigger_transition_completion(source, &kind, ChangeSource::Programmatic, SEAT, epoch);
        let tx = action_transaction(&tree.pending_actions()[1]);
        tree.resolve_action_queue(|_, mut actions, stamps| {
            assert_eq!(stamps.as_slice(), &[(1, source, epoch)]);
            actions.remove(0);
            (actions, smallvec![(0, source, epoch)])
        });
        tree.resolve_action_queue_with_provenance(|_, actions, stamps| {
            assert_eq!(actions.len(), 1);
            assert_eq!(stamps.len(), 1);
            let stamp = &stamps[0];
            assert_eq!(
                (stamp.offset, stamp.node, stamp.transition_epoch),
                (0, source, Some(epoch))
            );
            assert_eq!(stamp.occupant, Some(occupant));
            assert_eq!(stamp.tx, tx);
            (actions, stamps)
        });
        tree.invalidate_transition_completions(source, epoch);
        assert!(tree.pending_actions().is_empty());
    }
}
