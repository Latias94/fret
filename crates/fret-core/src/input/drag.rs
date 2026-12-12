use std::{
    collections::VecDeque,
    sync::{Arc, Mutex, Weak},
    time::Duration,
};

use smallvec::SmallVec;

use fret_render::{Color, Rect};

use super::{
    ButtonPress, ButtonState, CueTrigger, DispatchOptions, DragEffect, DragKindId, DragPayload,
    DropDestination, DropHit, DropTarget, DropZone, DropZones, EventKind, HitFilter, InputDeviceId,
    InputFilters, InputResponse, Modifiers, PointerId, PointerInput, PointerPhase, SeatId,
    SurfaceOrigin, UiAction,
    arena::{
        ArenaCandidateId, GestureAdmissionError, GestureArena, GestureId, GestureRegistration,
        GestureSpec, OwnerStamp, PointerSequence, PointerSequenceKey, TransferDragHandoff,
        TransferDragIdentity,
    },
    take_by,
};
use crate::{
    DirtyFlags, InputRoutePolicy, NodeId, NodeKind, NodeStyle, OccupantId, PointerFilter,
    RoutingVerdict, Transform2d, UiTree,
    behaviors::{Interaction, Layer, LayerKind, wake::OneShotDeadline},
    layout::{LayoutDirection, Length},
    semantics::{SemanticsFlags, SemanticsNode},
    tree::{accessors, next_identity, records},
};

records! {
    #[derive(Clone)]
    /// Appearance and pointer-relative offset of a drag preview.
    pub struct DragPreview {
        /// Source of the preview's paint content.
        pub content: DragPreviewContent,
        /// Offset from the pointer to the preview origin in logical pixels.
        pub offset: [f32; 2],
    }
    #[derive(Clone)]
    /// Paint content used while a transfer is being presented.
    pub enum DragPreviewContent {
        /// Arranges a standalone preview node independently of the source tree.
        Node {
            /// Node kind to paint, or `None` to use the standard payload text content.
            kind: Option<NodeKind>,
            /// Authored style for the preview node.
            style: Box<NodeStyle>,
        },
        /// Paints a laid-out subtree of the source tree without moving or cloning its nodes.
        /// A different tree uses the standard payload text preview until the drag returns.
        Subtree(NodeId),
    }
    #[derive()]
    pub(super) struct DragSource {
        payload: DragPayload, preview: Option<Arc<DragPreview>>, owner: Option<Weak<()>>,
        registration: u64,
    }
    #[derive()]
    pub(super) struct DropRegistration { target: DropTarget, owner: Option<Weak<()>> }
    #[derive()]
    /// An in-flight drag that can be moved to another tree by the host.
    pub struct DragSession {
        origin: SurfaceOrigin, source: OccupantId, key: PointerSequenceKey, seat: SeatId,
        payload: DragPayload, default_effect: DragEffect, effect_override: Option<DragEffect>,
        modifiers: Modifiers, preview: Option<Arc<DragPreview>>, subtree: Option<OccupantId>,
        lifetime: DragLifetime, finished: bool, validator: Option<DropValidation>,
    }
}

/// Ordered drag handles. Up to four stay inline and larger lists share storage on clone.
#[derive(Debug, Clone)]
pub struct DragHandles {
    storage: HandleStorage,
    transfer: Option<TransferDragIdentity>,
}

impl PartialEq for DragHandles {
    fn eq(&self, other: &Self) -> bool {
        self.storage == other.storage
    }
}

impl Eq for DragHandles {}

#[derive(Debug, Clone, PartialEq, Eq)]
enum HandleStorage {
    Inline(SmallVec<[u64; 4]>),
    Shared(Arc<Vec<u64>>),
}

impl DragHandles {
    /// Borrows the handles in transfer order.
    pub fn as_slice(&self) -> &[u64] {
        match &self.storage {
            HandleStorage::Inline(handles) => handles,
            HandleStorage::Shared(handles) => handles,
        }
    }

    /// Reports whether the handles use shared heap storage.
    pub fn spilled(&self) -> bool {
        matches!(self.storage, HandleStorage::Shared(_))
    }

    /// Appends a handle, copying shared storage only when another clone still holds it.
    pub fn push(&mut self, handle: u64) {
        match &mut self.storage {
            HandleStorage::Inline(handles) if handles.len() < 4 => handles.push(handle),
            HandleStorage::Inline(handles) => {
                handles.push(handle);
                self.storage = HandleStorage::Shared(Arc::new(std::mem::take(handles).into_vec()));
            }
            HandleStorage::Shared(handles) => Arc::make_mut(handles).push(handle),
        }
    }

    pub(super) const fn transfer_identity(&self) -> Option<TransferDragIdentity> {
        self.transfer
    }
}

impl Default for DragHandles {
    fn default() -> Self {
        Self::from(SmallVec::<[u64; 4]>::new())
    }
}

impl From<SmallVec<[u64; 4]>> for DragHandles {
    fn from(handles: SmallVec<[u64; 4]>) -> Self {
        let storage = if handles.len() > 4 {
            HandleStorage::Shared(Arc::new(handles.into_vec()))
        } else {
            HandleStorage::Inline(SmallVec::from_slice(&handles))
        };
        Self {
            storage,
            transfer: None,
        }
    }
}

impl FromIterator<u64> for DragHandles {
    fn from_iter<T: IntoIterator<Item = u64>>(iter: T) -> Self {
        Self::from(iter.into_iter().collect::<SmallVec<[u64; 4]>>())
    }
}

impl std::ops::Deref for DragHandles {
    type Target = [u64];

    fn deref(&self) -> &Self::Target {
        self.as_slice()
    }
}

impl serde::Serialize for DragHandles {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        self.as_slice().serialize(serializer)
    }
}

impl<'de> serde::Deserialize<'de> for DragHandles {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        SmallVec::<[u64; 4]>::deserialize(deserializer).map(Self::from)
    }
}

/// A transfer's optional domain-level acceptance rule, evaluated for hover and delivery.
pub type TransferDropValidator =
    dyn Fn(&UiTree, Option<NodeId>, NodeId, &DragPayload, DropZone) -> bool + Send + Sync;

struct DropValidation(Arc<TransferDropValidator>);

impl std::fmt::Debug for DropValidation {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("DropValidation")
    }
}

/// An attached transfer, including its current presentation and accepted hover target.
#[derive(Debug, Clone, Copy)]
pub struct ActiveTransferDrag<'a> {
    /// Physical pointer sequence that owns this transfer.
    pub key: PointerSequenceKey,
    /// Arena gesture ID in the tree where the transfer is attached.
    pub gesture_id: GestureId,
    /// Surface currently presenting the drag.
    pub surface: NodeId,
    /// Accepted hover destination and its drop zone, if any.
    pub over: Option<(NodeId, DropZone)>,
    /// Transfer state and payload retained for this drag.
    pub session: &'a DragSession,
}

/// A detached transfer awaiting the host's drop decision for a scene target.
/// Dropping the handoff cancels the transfer and releases its origin lease.
#[derive(Debug)]
#[must_use]
pub struct ExternalDropHandoff(DragSession);

/// Host decision or final result of a transfer released over a scene target.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[must_use]
pub enum ExternalDropOutcome {
    /// Accepts delivery to the external target when the origin lease is still valid.
    Commit,
    /// Ends the drag without delivering the payload to the external target.
    Cancel,
}

impl ExternalDropHandoff {
    /// Returns the transfer identity and metadata for correlating the release with host state.
    pub fn transfer(&self) -> TransferDragHandoff {
        self.0.handoff()
    }

    /// Borrows the payload and its current negotiated effect for target validation.
    pub fn payload(&self) -> &DragPayload {
        self.0.payload()
    }

    /// Checks that the origin still holds the lease required to settle the transfer.
    pub fn is_live(&self) -> bool {
        self.0.is_live()
    }

    /// Settles the transfer after the host tests the release ray and validates its target.
    /// Apply the scene drop only when this returns `Commit`. The source's `drag_end` handler
    /// is notified on drain if the opening source still exists. The host receives the successful
    /// result here since scene destinations have no Fret node or `DropDestination`.
    pub fn finish(mut self, outcome: ExternalDropOutcome) -> ExternalDropOutcome {
        let accepted = self.0.queue_origin_terminal(|_| match outcome {
            ExternalDropOutcome::Commit => DragTerminal::External,
            ExternalDropOutcome::Cancel => DragTerminal::Cancel,
        });
        if accepted {
            ExternalDropOutcome::Commit
        } else {
            ExternalDropOutcome::Cancel
        }
    }
}

/// Opens a drop target or hover target after a transfer dwells over it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SpringLoad {
    /// Time the live transfer must dwell over the same target before an event is emitted.
    pub dwell: Duration,
}

/// A dwell that expired while the issuing transfer and target were still live.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SpringLoadEvent {
    /// Transfer identity that started the dwell.
    pub drag_id: TransferDragIdentity,
    /// Surface where the dwell expired.
    pub surface: NodeId,
    /// Generation-stamped target that was under the drag.
    pub target: OccupantId,
    /// Layer opening generation of the target, when it belongs to an open layer.
    pub opening_generation: Option<u64>,
}

#[derive(Debug, Clone, Copy)]
struct SpringDwell {
    event: SpringLoadEvent,
    phase: SpringPhase,
}

#[derive(Debug, Clone, Copy)]
enum SpringPhase {
    Waiting(OneShotDeadline),
    Ready,
    Delivered,
}

#[derive(Debug)]
pub(super) struct DragCompletions(Mutex<DragInbox>);

#[derive(Debug)]
struct DragInbox {
    completed: VecDeque<CompletedDrag>,
    live: [Option<OriginLease>; GestureArena::MAX_SEQUENCES],
    generation: u64,
}

impl Default for DragCompletions {
    fn default() -> Self {
        Self(Mutex::new(DragInbox {
            completed: VecDeque::with_capacity(GestureArena::MAX_SEQUENCES),
            live: [None; GestureArena::MAX_SEQUENCES],
            generation: 0,
        }))
    }
}

#[derive(Debug, Clone, Copy)]
struct OriginLease {
    source: OccupantId,
    surface: NodeId,
    seat: SeatId,
    generation: u64,
}

impl DragCompletions {
    fn with_state<T>(&self, apply: impl FnOnce(&mut DragInbox) -> T) -> T {
        apply(&mut self.0.lock().unwrap_or_else(|error| error.into_inner()))
    }

    fn admit(&self, source: OccupantId, surface: NodeId, seat: SeatId) -> Option<(usize, u64)> {
        self.with_state(|state| {
            let slot = state.live.iter().position(Option::is_none)?;
            state.generation = state.generation.wrapping_add(1);
            state.live[slot] = Some(OriginLease {
                source,
                surface,
                seat,
                generation: state.generation,
            });
            Some((slot, state.generation))
        })
    }

    fn retire(&self, mut matches: impl FnMut(OriginLease) -> bool) {
        self.with_state(|state| {
            for lease in &mut state.live {
                if lease.is_some_and(&mut matches) {
                    *lease = None;
                }
            }
        });
    }

    fn has_capacity(&self) -> bool {
        self.with_state(|state| state.live.iter().any(Option::is_none))
    }
}

#[derive(Debug)]
struct DragLifetime {
    registration: u64,
    slot: usize,
    generation: u64,
    inbox: Weak<DragCompletions>,
    owner: Option<Weak<()>>,
}

impl Drop for DragLifetime {
    fn drop(&mut self) {
        if let Some(inbox) = self.inbox.upgrade() {
            inbox.with_state(|state| {
                let lease = &mut state.live[self.slot];
                if lease.is_some_and(|lease| lease.generation == self.generation) {
                    *lease = None;
                }
            });
        }
    }
}

impl DragLifetime {
    fn is_current(&self, state: &DragInbox) -> bool {
        route_is_live(&self.owner)
            && state.live[self.slot].is_some_and(|lease| lease.generation == self.generation)
    }
}

#[derive(Debug)]
pub(super) struct ActiveTransfer {
    pub(super) session: DragSession,
    pub(super) root: NodeId,
    pub(super) position: Option<DragPointer>,
    pub(super) over: Option<DropHit>,
    pub(super) preview: NodeId,
    spring: Option<SpringDwell>,
    legacy: bool,
}

#[derive(Debug)]
struct CompletedDrag {
    terminal: DragTerminal,
    payload: DragPayload,
    seat: SeatId,
    source: OccupantId,
    source_kind: crate::ChangeSource,
    surface: SurfaceOrigin,
    registration: u64,
}

#[derive(Debug)]
enum DragTerminal {
    Dropped {
        destination: DropDestination,
        lifetime: Option<Weak<()>>,
    },
    External,
    Cancel,
}

/// A captured destination for a drop handled by the host.
#[derive(Debug)]
pub struct DropReceipt {
    destination: DropDestination,
    lifetime: Weak<()>,
    transfer: Option<TransferDragIdentity>,
}

#[derive(Debug)]
pub(super) struct DropStamp {
    generation: u64,
    lifetime: Option<Arc<()>>,
}

impl DropReceipt {
    /// Identity of the transfer this receipt was captured for, if supplied by the host.
    pub fn transfer_identity(&self) -> Option<TransferDragIdentity> {
        self.transfer
    }

    /// The stamped destination for a deferred drop.
    pub fn destination(&self) -> DropDestination {
        self.destination
    }

    /// Whether the receiving tree still owns the captured target identity.
    pub fn is_live(&self) -> bool {
        self.lifetime.strong_count() != 0
    }
}

impl DropDestination {
    /// Checks the drop credential in the receiving tree before applying a deferred drop.
    pub fn is_valid_in(&self, tree: &UiTree) -> bool {
        self.surface.tree == tree.id()
            && tree.kind(self.target).is_some()
            && tree
                .input
                .pending_drop_targets
                .get(&self.target)
                .is_some_and(|stamp| stamp.generation == self.target_identity)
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

    /// Creates a standalone preview with an eight-logical-pixel offset on each axis.
    pub fn node(kind: Option<NodeKind>, style: NodeStyle) -> Self {
        Self {
            content: DragPreviewContent::Node {
                kind,
                style: Box::new(style),
            },
            offset: [8.0; 2],
        }
    }

    /// Paints the existing subtree on its own tree and falls back to payload text on another tree.
    pub fn subtree(root: NodeId) -> Self {
        Self {
            content: DragPreviewContent::Subtree(root),
            offset: [8.0; 2],
        }
    }

    /// Replaces the pointer-relative offset in logical pixels.
    #[must_use]
    pub fn with_offset(mut self, offset: [f32; 2]) -> Self {
        self.offset = offset;
        self
    }
}

impl DragSession {
    accessors! {
        /// Returns the pointer identifier on the initiating input device.
        pub fn pointer(&self) -> PointerId = self.key.pointer;
        /// Returns the device, pointer, and button that own the transfer.
        pub fn pointer_sequence(&self) -> PointerSequenceKey = self.key;
        /// Returns the seat that initiated the transfer.
        pub fn seat(&self) -> SeatId = self.seat;
        /// Borrows the transferred data and current drop effect.
        pub fn payload(&self) -> &DragPayload = &self.payload;
        /// Returns the original tree and surface, including after a handoff.
        pub fn origin(&self) -> SurfaceOrigin = self.origin;
        /// The source node in the origin tree's namespace.
        pub fn source(&self) -> NodeId = self.source.node;
    }

    /// The physical sequence and source occupant carried across surfaces.
    pub const fn identity(&self) -> TransferDragIdentity {
        TransferDragIdentity {
            key: self.key,
            seat: self.seat,
            source: self.source,
        }
    }

    /// Applies an explicit modifier update while the host owns a detached drag.
    pub fn set_modifiers(&mut self, modifiers: Modifiers) {
        self.modifiers = modifiers;
        self.update_effect();
    }

    /// Sets or clears the domain-level acceptance rule on this detached transfer.
    pub fn set_drop_validator(&mut self, validator: Option<Arc<TransferDropValidator>>) {
        self.validator = validator.map(DropValidation);
    }

    fn update_effect(&mut self) {
        let modified = match (self.modifiers.ctrl, self.modifiers.alt) {
            (true, true) => DragEffect::Link,
            (true, false) | (false, true) => DragEffect::Copy,
            _ => self.default_effect,
        };
        self.payload.effect = self.effect_override.unwrap_or(modified);
    }

    /// Physical and occupant identity carried across presenting surfaces.
    pub fn handoff(&self) -> TransferDragHandoff {
        TransferDragHandoff {
            device: self.key.device,
            pointer: self.key.pointer,
            button: self.key.button,
            sequence: self.key.sequence,
            seat: self.seat,
            source: self.source,
            kind: self.payload.kind,
            effect: self.payload.effect,
        }
    }

    fn completion(&mut self, terminal: DragTerminal) -> CompletedDrag {
        let kind = self.payload.kind;
        CompletedDrag {
            terminal,
            payload: std::mem::replace(&mut self.payload, DragPayload::with_handles(kind, [])),
            seat: self.seat,
            source: self.source,
            source_kind: self.pointer().source(),
            surface: self.origin,
            registration: self.lifetime.registration,
        }
    }

    /// Completes a detached drag whose drop was handled by the host.
    pub fn complete(mut self, destination: DropReceipt) {
        self.notify_origin(Some(destination));
    }

    /// Hands a detached session to the host for a drop on a raycast scene target.
    pub fn into_external_drop(self) -> ExternalDropHandoff {
        ExternalDropHandoff(self)
    }

    fn notify_origin(&mut self, destination: Option<DropReceipt>) {
        self.queue_origin_terminal(|drag| {
            destination
                .filter(|receipt| {
                    receipt
                        .transfer
                        .is_none_or(|transfer| transfer == drag.identity())
                })
                .map_or(DragTerminal::Cancel, |receipt| DragTerminal::Dropped {
                    destination: receipt.destination,
                    lifetime: Some(receipt.lifetime),
                })
        });
    }

    fn queue_origin_terminal(&mut self, settle: impl FnOnce(&Self) -> DragTerminal) -> bool {
        if std::mem::replace(&mut self.finished, true) {
            return false;
        }
        let Some(inbox) = self.lifetime.inbox.upgrade() else {
            return false;
        };
        inbox.with_state(|state| {
            let terminal = if self.lifetime.is_current(state) {
                settle(self)
            } else {
                DragTerminal::Cancel
            };
            let accepted = !matches!(terminal, DragTerminal::Cancel);
            state.completed.push_back(self.completion(terminal));
            accepted
        })
    }

    /// Whether the origin still owns this drag and can accept a successful completion.
    pub fn is_live(&self) -> bool {
        self.lifetime
            .inbox
            .upgrade()
            .is_some_and(|inbox| inbox.with_state(|state| self.lifetime.is_current(state)))
    }

    fn local_preview_subtree(&self, tree: &UiTree) -> Option<NodeId> {
        let occupant = self.subtree?;
        occupant.is_live_in(tree).then_some(occupant.node)
    }
}

impl Drop for DragSession {
    fn drop(&mut self) {
        self.notify_origin(None);
    }
}

impl UiTree {
    /// Configures a target for the next transfer hover sample. Ordinary pointer
    /// hovers never acquire a dwell.
    pub fn set_spring_load(&mut self, target: NodeId, config: Option<SpringLoad>) {
        if self.input.spring_load_targets.get(&target).copied() == config {
            return;
        }
        if let Some(config) = config.filter(|_| self.kind(target).is_some()) {
            self.input.spring_load_targets.insert(target, config);
        } else {
            self.input.spring_load_targets.remove(&target);
        }
        self.clear_spring_loads(|_, node| node == target);
    }

    fn spring_target(
        &self,
        root: NodeId,
        hit: Option<NodeId>,
        over: Option<DropHit>,
    ) -> Option<NodeId> {
        if let Some((target, _)) = over
            && self.input.spring_load_targets.contains_key(&target)
        {
            return Some(target);
        }
        self.routed_ancestors(root, hit?).find(|&node| {
            self.input.spring_load_targets.contains_key(&node) && self.drop_target(node).is_none()
        })
    }

    fn spring_event(&self, transfer: &ActiveTransfer, target: NodeId) -> Option<SpringLoadEvent> {
        Some(SpringLoadEvent {
            drag_id: transfer.session.identity(),
            surface: transfer.root,
            target: self.occupant_id(target)?,
            opening_generation: self.layer_open_generation(self.routed_root(target)),
        })
    }

    fn spring_still_hovered(&self, transfer: &ActiveTransfer, spring: SpringLoadEvent) -> bool {
        let target = spring.target.node;
        if !self.window_has_focus(transfer.root)
            || !self.can_interact_for_seat(
                transfer.root,
                transfer.session.seat,
                target,
                Interaction::Pointer,
            )
            || !self
                .input_route_policy_for_seat(transfer.root, transfer.session.seat, target)
                .allows_ui()
            || self.spring_event(transfer, target) != Some(spring)
            || !self.input.spring_load_targets.contains_key(&target)
            || !transfer.session.is_live()
        {
            return false;
        }
        let Some(position) = transfer.position.filter(|position| !position.needs_rehit) else {
            return false;
        };
        let (hit, over) = if position.has_custom_policy() {
            // Custom filters are host-owned. Use the last accepted sample while its
            // hit remains visible and require a fresh sample after a pending rehit.
            let hit = position
                .hit
                .filter(|&hit| self.filtered_hit_still_visible(hit, position.point));
            let over = transfer.over.filter(|&(node, zone)| {
                hit.is_some_and(|hit| self.is_within(hit, node))
                    && self.transfer_drop_allowed(&transfer.session, node, zone)
            });
            (hit, over)
        } else {
            let options = DispatchOptions::default();
            let current = self.drag_pointer_at(
                transfer.root,
                transfer.session.seat,
                position.point,
                options,
            );
            (
                current.hit,
                self.pick_drag_target(transfer.root, current, &transfer.session, options),
            )
        };
        self.spring_target(transfer.root, hit, over) == Some(target)
    }

    fn sync_spring_load(&mut self, id: GestureId) {
        let Some(transfer) = self.input.arena.transfer(id) else {
            return;
        };
        let spring = if self.input.spring_load_targets.is_empty() {
            None
        } else {
            transfer
                .position
                .and_then(|position| self.spring_target(transfer.root, position.hit, transfer.over))
                .and_then(|target| self.spring_event(transfer, target))
                .map(|event| {
                    transfer
                        .spring
                        .filter(|spring| spring.event == event)
                        .unwrap_or_else(|| SpringDwell {
                            event,
                            phase: SpringPhase::Waiting(OneShotDeadline::after(
                                self.input_clock(),
                                self.input.spring_load_targets[&event.target.node].dwell,
                            )),
                        })
                })
        };
        if let Some(transfer) = self.input.arena.transfer_mut(id) {
            transfer.spring = spring;
        }
    }

    pub(crate) fn spring_load_wake(&self, root: NodeId, now: u64) -> Option<u64> {
        if self.input.spring_load_targets.is_empty() {
            return None;
        }
        let clock = self.input_clock();
        self.input
            .arena
            .transfers()
            .filter_map(|(_, transfer)| {
                let spring = transfer.spring?;
                if transfer.root != root {
                    return None;
                }
                let SpringPhase::Waiting(deadline) = spring.phase else {
                    return None;
                };
                self.spring_still_hovered(transfer, spring.event)
                    .then(|| deadline.deadline_ns(clock, now))
            })
            .min()
    }

    pub(crate) fn tick_spring_loads(&mut self) -> bool {
        if self.input.spring_load_targets.is_empty() {
            return false;
        }
        let clock = self.input_clock();
        let mut expired = false;
        for id in self.transfer_ids() {
            let Some(transfer) = self.input.arena.transfer(id) else {
                continue;
            };
            let Some(mut spring) = transfer.spring else {
                continue;
            };
            let live = self.spring_still_hovered(transfer, spring.event);
            if live
                && matches!(spring.phase, SpringPhase::Waiting(deadline) if deadline.is_due(clock))
            {
                spring.phase = SpringPhase::Ready;
                expired = true;
            }
            if let Some(transfer) = self.input.arena.transfer_mut(id) {
                transfer.spring = live.then_some(spring);
            }
        }
        expired
    }

    /// Takes an expired dwell for this surface once, while its transfer still
    /// hovers the original occupant in the same presentation.
    pub fn take_spring_load(&mut self, root: NodeId) -> Option<SpringLoadEvent> {
        self.take_spring_load_matching(|event| event.surface == root)
    }

    /// Takes a ready dwell owned by the caller, leaving other consumers' events queued.
    pub fn take_spring_load_matching(
        &mut self,
        matches: impl Fn(SpringLoadEvent) -> bool,
    ) -> Option<SpringLoadEvent> {
        for id in self.transfer_ids() {
            let Some(transfer) = self.input.arena.transfer(id) else {
                continue;
            };
            let Some(mut spring) = transfer.spring.filter(|spring| {
                matches!(spring.phase, SpringPhase::Ready) && matches(spring.event)
            }) else {
                continue;
            };
            let live = self.spring_still_hovered(transfer, spring.event);
            spring.phase = SpringPhase::Delivered;
            if let Some(transfer) = self.input.arena.transfer_mut(id) {
                transfer.spring = live.then_some(spring);
            }
            if live {
                return Some(spring.event);
            }
        }
        None
    }

    fn clear_spring_loads(&mut self, matches: impl Fn(&Self, NodeId) -> bool) {
        if self.input.spring_load_targets.is_empty()
            && self.input.arena.transfers().next().is_none()
        {
            return;
        }
        for id in self.transfer_ids() {
            if let Some(spring) = self
                .input
                .arena
                .transfer(id)
                .and_then(|transfer| transfer.spring)
                && matches(self, spring.event.target.node)
                && let Some(transfer) = self.input.arena.transfer_mut(id)
            {
                transfer.spring = None;
            }
        }
    }

    /// Whether a bounded scan of the attached transfers found a revoked origin credential.
    /// On-demand presenters can use this to wake the receiving surface even without input.
    pub fn has_revoked_transfer_drags(&self) -> bool {
        self.input
            .arena
            .transfers()
            .any(|(_, transfer)| !transfer.session.is_live())
    }

    pub(crate) fn has_revoked_transfer_drags_on(&self, root: NodeId) -> bool {
        self.input
            .arena
            .transfers()
            .any(|(_, transfer)| transfer.root == root && !transfer.session.is_live())
    }

    /// Retires revoked transfers, removes their previews and drop highlights, and sends one
    /// cancellation to each surviving origin. Work is bounded by the gesture arena's capacity.
    pub fn reconcile_revoked_transfer_drags(&mut self) -> bool {
        self.cancel_transfers_where(|_, transfer| !transfer.session.is_live())
    }

    /// Enumerates all live transfers without picking a single active pointer.
    pub fn active_transfer_drags(&self) -> impl Iterator<Item = ActiveTransferDrag<'_>> + '_ {
        self.input
            .arena
            .transfers()
            .filter_map(|(gesture_id, transfer)| {
                let session = &transfer.session;
                session.is_live().then_some(ActiveTransferDrag {
                    key: session.key,
                    gesture_id,
                    surface: transfer.root,
                    over: transfer.over,
                    session,
                })
            })
    }

    /// The first attached transfer, for a single-pointer presenter. Use
    /// [`Self::active_transfer_drags`] when more than one transfer can be active.
    pub fn drag_session(&self) -> Option<&DragSession> {
        self.input
            .arena
            .transfers()
            .next()
            .map(|(_, transfer)| &transfer.session)
    }

    /// Finds the attached transfer owned by the given physical sequence.
    pub fn transfer_drag(&self, key: PointerSequenceKey) -> Option<&DragSession> {
        Some(
            &self
                .input
                .arena
                .transfer(self.input.arena.active_id(key)?)?
                .session,
        )
    }

    /// Whether the source has a live drag, including one transferred to another tree.
    pub fn drag_source_active(&self, source: NodeId) -> bool {
        let Some(occupant) = self.occupant_id(source) else {
            return false;
        };
        self.drag_source(source).is_some()
            && self.input.drag_completions.as_ref().is_some_and(|inbox| {
                inbox.with_state(|state| {
                    state
                        .live
                        .iter()
                        .flatten()
                        .any(|lease| lease.source == occupant)
                })
            })
    }

    /// Returns the first accepted hover destination. Use [`Self::active_transfer_drags`]
    /// to distinguish destinations for multiple simultaneous drags.
    pub fn drag_over(&self) -> Option<(NodeId, DropZone)> {
        self.active_transfer_drags()
            .find_map(|transfer| transfer.over)
    }

    pub(super) fn has_transfer_over(&self, target: NodeId) -> bool {
        self.input
            .arena
            .transfers()
            .any(|(_, transfer)| transfer.over.is_some_and(|hit| hit.0 == target))
    }

    pub(super) fn legacy_transfer(
        &self,
        pointer: PointerId,
    ) -> Option<(GestureId, &ActiveTransfer)> {
        self.legacy_transfer_for(InputDeviceId::DEFAULT, pointer)
    }

    pub(super) fn legacy_transfer_for(
        &self,
        device: InputDeviceId,
        pointer: PointerId,
    ) -> Option<(GestureId, &ActiveTransfer)> {
        self.input.arena.transfers().find(|(_, transfer)| {
            transfer.legacy
                && transfer.session.key.device == device
                && transfer.session.pointer() == pointer
        })
    }

    fn local_drag_source(&self, drag: &DragSession) -> Option<NodeId> {
        drag.source.is_live_in(self).then_some(drag.source())
    }

    fn move_drag_preview(&mut self, id: GestureId, [x, y]: [f32; 2]) {
        if let Some(transfer) = self.input.arena.transfer(id) {
            let [dx, dy] = transfer
                .session
                .preview
                .as_ref()
                .map_or([8.0; 2], |preview| preview.offset);
            self.write_transform(
                transfer.preview,
                Transform2d {
                    translate: [x + dx, y + dy],
                    ..Default::default()
                },
            );
        }
    }

    /// Overrides the effect when exactly one transfer is attached.
    #[deprecated(note = "Use set_transfer_drag_effect_override with a PointerSequenceKey")]
    pub fn set_drag_effect_override(&mut self, effect: Option<DragEffect>) -> bool {
        let Some(key) = self.single_transfer_key() else {
            return false;
        };
        self.set_transfer_drag_effect_override(key, effect)
    }

    /// Overrides an exact transfer. `None` restores modifier-based resolution.
    pub fn set_transfer_drag_effect_override(
        &mut self,
        key: PointerSequenceKey,
        effect: Option<DragEffect>,
    ) -> bool {
        let Some(id) = self.input.arena.active_id(key) else {
            return false;
        };
        let Some(transfer) = self.input.arena.transfer_mut(id) else {
            return false;
        };
        transfer.session.effect_override = effect;
        transfer.session.update_effect();
        self.refresh_transfer_validation(id);
        true
    }

    /// Sets or clears the validator for an attached physical transfer.
    pub fn set_transfer_drop_validator(
        &mut self,
        key: PointerSequenceKey,
        validator: Option<Arc<TransferDropValidator>>,
    ) -> bool {
        let Some(id) = self.input.arena.active_id(key) else {
            return false;
        };
        let Some(transfer) = self.input.arena.transfer_mut(id) else {
            return false;
        };
        transfer.session.set_drop_validator(validator);
        self.refresh_transfer_validation(id);
        true
    }

    fn refresh_transfer_validation(&mut self, id: GestureId) {
        if let Some(transfer) = self.input.arena.transfer(id)
            && let Some((target, zone)) = transfer.over
            && !self.transfer_drop_allowed(&transfer.session, target, zone)
        {
            self.set_transfer_over(id, None);
        }
    }

    pub(super) fn refresh_drag_effect(&mut self) {
        let modifiers = self.input_modifiers();
        let ids = self.transfer_ids();
        for id in ids {
            if let Some(transfer) = self.input.arena.transfer_mut(id) {
                transfer.session.set_modifiers(modifiers);
            }
            self.refresh_transfer_validation(id);
        }
    }

    fn single_transfer_key(&self) -> Option<PointerSequenceKey> {
        let mut transfers = self.input.arena.transfers();
        let key = transfers.next()?.1.session.pointer_sequence();
        transfers.next().is_none().then_some(key)
    }

    pub(super) fn transfer_ids(&self) -> SmallVec<[GestureId; GestureArena::MAX_SEQUENCES]> {
        self.input.arena.transfers().map(|(id, _)| id).collect()
    }

    pub(crate) fn drag_subtree_previews(
        &self,
        root: NodeId,
    ) -> impl Iterator<Item = (NodeId, NodeId, crate::spatial::ProjectionSpace, bool)> + '_ {
        self.input
            .arena
            .transfers()
            .filter_map(move |(_, transfer)| {
                if transfer.root != root || !transfer.session.is_live() {
                    return None;
                }
                let subtree = transfer.session.local_preview_subtree(self)?;
                let preview = transfer.preview;
                let anchor = self.visual_bounds(preview)?;
                let (sample, parent) = self.projected_surface_box(
                    subtree,
                    crate::spatial::ProjectionDomain::Paint,
                    self.screen_snap(root),
                )?;
                let from = sample.space.world.bounds(sample.draw_bounds())?;
                let includes_root = !self.motion.flips.contains(subtree) && sample.glide.is_none();
                let space = if includes_root { sample.space } else { parent };
                Some((
                    subtree,
                    preview,
                    space.translated([anchor.x - from.x, anchor.y - from.y]),
                    includes_root,
                ))
            })
    }

    pub(crate) fn invalidate_recycled_drag_preview(&mut self, id: NodeId) {
        if let Some(inbox) = &self.input.drag_completions {
            let epoch = self.occupant_epoch(id);
            inbox.retire(|lease| lease.source.node == id && Some(lease.source.epoch) != epoch);
        }
        let previews: SmallVec<[_; GestureArena::MAX_SEQUENCES]> = self
            .input
            .arena
            .transfers()
            .filter(|(_, transfer)| {
                transfer.session.origin.tree == self.id()
                    && transfer
                        .session
                        .subtree
                        .is_some_and(|subtree| subtree.node == id)
            })
            .map(|(_, transfer)| transfer.preview)
            .collect();
        for preview in previews {
            self.mark_dirty(preview, DirtyFlags::PAINT);
        }
    }

    /// Detaches the single attached transfer. Use [`Self::take_transfer_drag`] for concurrent transfers.
    pub fn take_drag_session(&mut self) -> Option<DragSession> {
        self.take_transfer_drag(self.single_transfer_key()?)
            .map(|(_, session)| session)
    }

    /// Detaches the transfer belonging to a specific physical press.
    pub fn take_transfer_drag(
        &mut self,
        key: PointerSequenceKey,
    ) -> Option<(TransferDragHandoff, DragSession)> {
        let id = self.input.arena.active_id(key)?;
        let drag = self.take_transfer(id)?;
        Some((drag.handoff(), drag))
    }

    fn take_transfer(&mut self, id: GestureId) -> Option<DragSession> {
        let transfer = self.detach_transfer(id, false, true)?;
        if transfer.legacy {
            let key = (transfer.session.pointer(), transfer.session.key.button);
            let device = transfer.session.key.device;
            take_by(&mut self.input.buttons, |entry| {
                entry.device == device && entry.key == key
            });
            if !matches!(key.0, PointerId::Touch(_)) {
                self.input.buttons.push(ButtonPress {
                    key,
                    device,
                    sequence: Some(transfer.session.key.sequence),
                    state: ButtonState::AwaitRelease,
                    surface: Some(transfer.root),
                });
            }
        }
        Some(transfer.session)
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
        let same_source_owner = self
            .input
            .drag_sources
            .get(&id)
            .is_some_and(|existing| same_owner(&existing.owner, &owner));
        self.cancel_transfers_where(|tree, transfer| {
            tree.local_drag_source(&transfer.session) == Some(id)
        });
        self.retire_drag_sources(id, false);
        if let Some(payload) = payload {
            let kind = payload.kind;
            self.input
                .drag_completions
                .get_or_insert_with(Default::default);
            let registration = if let Some(source) = self.input.drag_sources.get_mut(&id) {
                source.payload = payload;
                source.owner = owner;
                source.registration = next_identity();
                source.registration
            } else {
                let registration = next_identity();
                self.input.drag_sources.insert(
                    id,
                    DragSource {
                        payload,
                        preview: None,
                        owner,
                        registration,
                    },
                );
                registration
            };
            if same_source_owner && let Some(occupant) = self.occupant_epoch(id) {
                self.input.arena.refresh_legacy_transfer_candidate(
                    id,
                    occupant,
                    registration as u32,
                    kind,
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
    /// Registers a host-owned drop target. Pass `None` to remove this registration.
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
        self.invalidate_drop_destination(id);
        self.clear_transfer_overs(|_, target| target == id);
        if self.input.file_hover.is_some() {
            self.invalidate_pointer_geometry();
            self.reconcile_active_pointer_hover();
        }
    }
    /// Attaches a detached drag at the receiver's surface-local position.
    /// Returns the session when the receiver cannot admit it.
    #[expect(
        clippy::result_large_err,
        reason = "The existing transport API returns the untouched inline payload on rejection"
    )]
    pub fn resume_drag_session(
        &mut self,
        root: NodeId,
        drag: DragSession,
        point: [f32; 2],
    ) -> Result<(), DragSession> {
        if self
            .legacy_transfer_for(drag.key.device, drag.pointer())
            .is_some()
            || self.capture_for(drag.key.device, drag.pointer()).is_some()
        {
            return Err(drag);
        }
        self.resume_transfer(root, drag, point, true)
            .map_or(Ok(()), Err)
    }

    /// Attaches a transfer using the source credential carried by the host.
    #[expect(
        clippy::result_large_err,
        reason = "Returning an unconsumed session does not allocate for a rejected handoff"
    )]
    pub fn resume_transfer_drag(
        &mut self,
        root: NodeId,
        handoff: TransferDragHandoff,
        drag: DragSession,
        point: [f32; 2],
    ) -> Result<(), DragSession> {
        if handoff != drag.handoff() {
            return Err(drag);
        }
        self.resume_transfer(root, drag, point, false)
            .map_or(Ok(()), Err)
    }

    fn resume_transfer(
        &mut self,
        root: NodeId,
        drag: DragSession,
        point: [f32; 2],
        legacy: bool,
    ) -> Option<DragSession> {
        if !drag.is_live() || !self.is_available(root) {
            return Some(drag);
        }
        let Ok(id) =
            self.begin_pointer_sequence(root, drag.seat, drag.key, point, self.input_time_ns())
        else {
            return Some(drag);
        };
        let registered = self.input.arena.register(
            id,
            GestureRegistration {
                owner: OwnerStamp {
                    node: drag.source(),
                    occupant: drag.source.epoch,
                    registration_gen: drag.lifetime.registration as u32,
                },
                spec: GestureSpec::TransferDrag {
                    kind: drag.payload.kind,
                    slop: 0.0,
                },
                depth: 0,
                immediate: true,
                strict_tap: false,
            },
        );
        debug_assert!(registered.is_ok());
        self.input.arena.adopt_transfer(id);
        if legacy {
            self.input.arena.set_legacy(id);
        }
        let result = self.attach_transfer(id, root, drag, point, legacy);
        if result.is_some() {
            let _ = self.input.arena.cancel(id);
        }
        result
    }

    fn attach_transfer(
        &mut self,
        id: GestureId,
        root: NodeId,
        drag: DragSession,
        point: [f32; 2],
        legacy: bool,
    ) -> Option<DragSession> {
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
        let pointer = drag.pointer();
        let button = drag.key.button;
        let device = drag.key.device;
        let seat = drag.seat;
        // Attach the transfer before opening the preview layer so hover reconciliation
        // recognizes cross-tree transfers as foreign instead of revoking them.
        self.input.arena.attach_transfer(
            id,
            ActiveTransfer {
                root,
                session: drag,
                position: None,
                over: None,
                preview,
                spring: None,
                legacy,
            },
        );
        if self
            .open_layer(root, Layer::new(preview, LayerKind::Persistent))
            .is_err()
        {
            let transfer = self.input.arena.detach_transfer(id, true)?;
            let _ = self.remove_subtree(preview);
            return Some(transfer.session);
        }
        if legacy {
            if self
                .capture_for(device, pointer)
                .is_some_and(|capture| capture.surface == root && capture.spec.button == button)
            {
                self.set_capture_for(device, pointer, None);
            }
            self.track_button_for(root, device, pointer, PointerPhase::Down(button), None);
        }
        self.cancel_key_chord_for_mount(root, seat, None);
        let position = self.drag_pointer_at(root, seat, point, DispatchOptions::default());
        if let Some(transfer) = self.input.arena.transfer_mut(id) {
            transfer.position = Some(position);
        }
        self.move_drag_preview(id, point);
        if !self.input.spring_load_targets.is_empty() {
            self.reconcile_transfer_over(id, point, DispatchOptions::default());
        }
        None
    }

    fn detach_transfer(
        &mut self,
        id: GestureId,
        cancelled: bool,
        remove_preview: bool,
    ) -> Option<ActiveTransfer> {
        let transfer = self.input.arena.detach_transfer(id, cancelled)?;
        self.retire_edge_scroll_gesture(id);
        self.refresh_transfer_highlight(transfer.over, None);
        if cancelled && transfer.legacy {
            let key = transfer.session.key;
            self.retire_button_for(key.device, key.pointer, key.button);
        }
        if remove_preview {
            let _ = self.remove_subtree(transfer.preview);
        }
        Some(transfer)
    }

    pub(crate) fn cancel_transfers_over(&mut self, reset: &rustc_hash::FxHashSet<NodeId>) {
        self.cancel_transfers_where(|_, transfer| {
            transfer
                .over
                .is_some_and(|(target, _)| reset.contains(&target))
        });
    }

    pub(super) fn cancel_transfer(&mut self, id: GestureId) -> bool {
        if self.input.arena.transfer(id).is_none() {
            return false;
        }
        let events = self.input.arena.cancel(id);
        self.publish_gesture_events(&events, [0.0; 2]);
        let Some(transfer) = self.detach_transfer(id, true, true) else {
            return false;
        };
        self.finish_drag(transfer.session, None);
        true
    }

    pub(super) fn remove_transfer_preview(&mut self, node: NodeId) {
        let id = self
            .input
            .arena
            .transfers()
            .find_map(|(id, transfer)| (transfer.preview == node).then_some(id));
        if let Some(id) = id
            && let Some(transfer) = self.detach_transfer(id, true, false)
        {
            self.finish_drag(transfer.session, None);
        }
    }

    pub(super) fn cancel_transfers_where(
        &mut self,
        matches: impl Fn(&Self, &ActiveTransfer) -> bool,
    ) -> bool {
        let ids: SmallVec<[_; GestureArena::MAX_SEQUENCES]> = self
            .input
            .arena
            .transfers()
            .filter_map(|(id, transfer)| matches(self, transfer).then_some(id))
            .collect();
        let mut cancelled = false;
        for id in ids {
            cancelled |= self.cancel_transfer(id);
        }
        cancelled
    }

    fn finish_drag(&mut self, mut drag: DragSession, destination: Option<DropDestination>) {
        if drag.origin.tree == self.id() {
            drag.finished = true;
            let terminal = destination.filter(|_| drag.is_live()).map_or(
                DragTerminal::Cancel,
                |destination| DragTerminal::Dropped {
                    destination,
                    lifetime: None,
                },
            );
            let completed = drag.completion(terminal);
            drop(drag);
            self.publish_drag_completion(completed);
        } else {
            drag.notify_origin(
                destination
                    .and_then(|destination| self.track_drop(destination, Some(drag.identity()))),
            );
        }
    }

    /// Captures a live destination for [`DragSession::complete`].
    pub fn capture_drop_destination(
        &mut self,
        root: NodeId,
        target: NodeId,
        zone: DropZone,
    ) -> Option<DropReceipt> {
        let destination = self.drop_destination(root, target, zone)?;
        self.track_drop(destination, None)
    }

    /// Captures a destination for exactly one physical transfer handled by the host.
    pub fn capture_transfer_drop_destination(
        &mut self,
        root: NodeId,
        target: NodeId,
        zone: DropZone,
        transfer: TransferDragIdentity,
    ) -> Option<DropReceipt> {
        let destination = self.drop_destination(root, target, zone)?;
        self.track_drop(destination, Some(transfer))
    }

    fn drop_destination(
        &mut self,
        root: NodeId,
        target: NodeId,
        zone: DropZone,
    ) -> Option<DropDestination> {
        self.kind(root)?;
        self.kind(target)?;
        let stamp = self
            .input
            .pending_drop_targets
            .entry(target)
            .or_insert_with(|| DropStamp {
                generation: next_identity(),
                lifetime: None,
            });
        let target_identity = stamp.generation;
        Some(DropDestination {
            surface: self.surface_origin(root),
            target,
            target_identity,
            zone,
        })
    }

    fn track_drop(
        &mut self,
        destination: DropDestination,
        transfer: Option<TransferDragIdentity>,
    ) -> Option<DropReceipt> {
        let lifetime = self
            .input
            .pending_drop_targets
            .get_mut(&destination.target)
            .filter(|stamp| stamp.generation == destination.target_identity)?
            .lifetime
            .get_or_insert_with(Default::default);
        Some(DropReceipt {
            destination,
            lifetime: Arc::downgrade(lifetime),
            transfer,
        })
    }

    /// Revokes deferred drops on this target, without retiring its occupant or accessibility IDs.
    pub fn invalidate_drop_destination(&mut self, node: NodeId) {
        self.input.pending_drop_targets.remove(&node);
    }

    /// Whether a detached or transferred drag completed since the last drain.
    pub fn has_pending_drag_events(&self) -> bool {
        self.input
            .drag_completions
            .as_ref()
            .is_some_and(|inbox| inbox.with_state(|state| !state.completed.is_empty()))
    }

    /// Delivers terminal events from detached or transferred drags before resolving authored actions.
    pub fn flush_drag_events(&mut self) {
        let Some(inbox) = self.input.drag_completions.as_ref().map(Arc::clone) else {
            return;
        };
        let queued = inbox.with_state(|state| state.completed.len());
        for _ in 0..queued {
            let event = inbox.with_state(|state| state.completed.pop_front());
            if let Some(event) = event {
                self.publish_drag_completion(event);
            }
        }
    }

    fn publish_drag_completion(&mut self, completed: CompletedDrag) {
        let CompletedDrag {
            terminal,
            payload,
            seat,
            source: occupant,
            source_kind,
            surface,
            registration,
        } = completed;
        let source = occupant.node;
        let source_live = occupant.is_live_in(self);
        let route = match terminal {
            DragTerminal::External => EventKind::DragEnd,
            DragTerminal::Dropped {
                destination,
                lifetime,
            } if source_live
                && lifetime
                    .as_ref()
                    .is_none_or(|lifetime| lifetime.strong_count() != 0)
                && (destination.surface.tree != self.id() || destination.is_valid_in(self)) =>
            {
                self.emit_action(UiAction::DragEnd {
                    source,
                    payload,
                    destination,
                    source_kind,
                    surface,
                });
                EventKind::DragEnd
            }
            DragTerminal::Dropped { .. } | DragTerminal::Cancel => {
                self.emit_action(UiAction::DragCancel {
                    source,
                    payload,
                    source_kind,
                    surface,
                });
                EventKind::DragCancel
            }
        };
        let registered = self.input.drag_sources.get(&source).is_some_and(|source| {
            source.registration == registration && route_is_live(&source.owner)
        });
        if registered && source_live {
            self.with_input_origin(surface.root, seat, |tree| {
                let _ = tree.trigger(source, &route, source_kind);
            });
        }
    }
    pub(crate) fn invalidate_drag_registration(&mut self, id: NodeId) {
        if let Some(source) = self.input.drag_sources.get_mut(&id) {
            source.registration = next_identity();
        }
        self.retire_drag_sources(id, false);
    }

    pub(super) fn retire_drag_sources(&mut self, root: NodeId, subtree: bool) {
        if let Some(inbox) = &self.input.drag_completions {
            inbox.retire(|lease| {
                lease.source.node == root || subtree && self.is_within(lease.source.node, root)
            });
        }
    }

    pub(super) fn retire_engine_only_drag_sources(&self) {
        if let Some(inbox) = &self.input.drag_completions {
            inbox.retire(|lease| {
                !self
                    .input_route_policy_for_seat(lease.surface, lease.seat, lease.source.node)
                    .allows_ui()
            });
        }
    }

    pub(super) fn retire_seat_drag_sources(&self, seat: SeatId) {
        if let Some(inbox) = &self.input.drag_completions {
            inbox.retire(|lease| lease.seat == seat);
        }
    }

    pub(super) fn retire_drag_occupant(&mut self, occupant: OccupantId) {
        self.cancel_transfers_where(|_, transfer| transfer.session.source == occupant);
        if let Some(inbox) = &self.input.drag_completions {
            inbox.retire(|lease| lease.source == occupant);
        }
    }

    fn set_transfer_over(&mut self, id: GestureId, over: Option<DropHit>) {
        if let Some(transfer) = self.input.arena.transfer_mut(id) {
            let old = std::mem::replace(&mut transfer.over, over);
            self.refresh_transfer_highlight(old, over);
        }
    }

    fn refresh_transfer_highlight(&mut self, old: Option<DropHit>, new: Option<DropHit>) {
        let old = old.map(|hit| hit.0);
        let new = new.map(|hit| hit.0);
        self.update_drop_highlight(old, new);
    }

    /// Clears a transfer's hover on this surface without ending the physical press.
    pub fn leave_transfer_drag(&mut self, root: NodeId, key: PointerSequenceKey) -> bool {
        self.input
            .arena
            .active_id(key)
            .is_some_and(|id| self.leave_transfer(root, id))
    }

    fn leave_transfer(&mut self, root: NodeId, id: GestureId) -> bool {
        let Some(transfer) = self
            .input
            .arena
            .transfer_mut(id)
            .filter(|transfer| transfer.root == root)
        else {
            return false;
        };
        transfer.position = None;
        transfer.spring = None;
        self.set_transfer_over(id, None);
        self.retire_edge_scroll_gesture(id);
        true
    }

    pub(super) fn leave_transfer_pointer(
        &mut self,
        root: NodeId,
        device: InputDeviceId,
        pointer: PointerId,
    ) -> bool {
        let ids: SmallVec<[_; GestureArena::MAX_SEQUENCES]> = self
            .input
            .arena
            .transfers()
            .filter(|(_, transfer)| {
                transfer.root == root
                    && transfer.session.pointer() == pointer
                    && transfer.session.key.device == device
            })
            .map(|(id, _)| id)
            .collect();
        for &id in &ids {
            self.leave_transfer(root, id);
        }
        !ids.is_empty()
    }

    pub(super) fn clear_transfer_overs(&mut self, matches: impl Fn(&Self, NodeId) -> bool) {
        self.clear_spring_loads(&matches);
        let ids: SmallVec<[_; GestureArena::MAX_SEQUENCES]> = self
            .input
            .arena
            .transfers()
            .filter_map(|(id, transfer)| matches(self, transfer.over?.0).then_some(id))
            .collect();
        for id in ids {
            self.set_transfer_over(id, None);
        }
    }

    pub(super) fn transfer_gesture_candidate(
        &self,
        root: NodeId,
        target: NodeId,
        pointer: PointerId,
        depth: usize,
    ) -> Option<GestureRegistration> {
        let (distance, node) =
            self.routed_ancestors(root, target)
                .enumerate()
                .find(|&(_, node)| {
                    self.drag_source(node).is_some()
                        || self.owns_activation(node)
                        || self.interactive_viewport(node)
                })?;
        let source = self.drag_source(node)?;
        Some(GestureRegistration {
            owner: OwnerStamp {
                node,
                occupant: self.occupant_epoch(node)?,
                registration_gen: source.registration as u32,
            },
            spec: GestureSpec::TransferDrag {
                kind: source.payload.kind,
                slop: self.gesture_slop(pointer),
            },
            depth: depth.saturating_sub(distance),
            immediate: false,
            strict_tap: false,
        })
    }

    pub(super) fn transfer_candidate_live(&self, owner: OwnerStamp, kind: DragKindId) -> bool {
        self.drag_source(owner.node).is_some_and(|source| {
            source.registration as u32 == owner.registration_gen && source.payload.kind == kind
        }) && self
            .input
            .drag_completions
            .as_ref()
            .is_some_and(|inbox| inbox.has_capacity())
    }

    /// Registers the current drag source for a physical press. An explicit handle can claim on seal.
    pub fn register_transfer_drag_candidate(
        &mut self,
        id: GestureId,
        node: NodeId,
        depth: usize,
        slop: f32,
        immediate: bool,
    ) -> Result<ArenaCandidateId, GestureAdmissionError> {
        if !self
            .input
            .drag_completions
            .as_ref()
            .is_some_and(|inbox| inbox.has_capacity())
        {
            return Err(GestureAdmissionError::Full);
        }
        let source = self
            .drag_source(node)
            .ok_or(GestureAdmissionError::Unavailable)?;
        let occupant = self
            .occupant_epoch(node)
            .ok_or(GestureAdmissionError::Unavailable)?;
        self.register_gesture_candidate(
            id,
            GestureRegistration {
                owner: OwnerStamp {
                    node,
                    occupant,
                    registration_gen: source.registration as u32,
                },
                spec: GestureSpec::TransferDrag {
                    kind: source.payload.kind,
                    slop,
                },
                depth,
                immediate,
                strict_tap: false,
            },
        )
    }

    pub(super) fn start_transfer(
        &mut self,
        id: GestureId,
        sequence: PointerSequence,
        stamp: OwnerStamp,
    ) {
        let root = sequence.surface;
        let pointer = sequence.key.pointer;
        let Some(source) = self
            .occupant_id(stamp.node)
            .filter(|source| source.epoch == stamp.occupant)
        else {
            return;
        };
        let Some(config) = self
            .drag_source(source.node)
            .filter(|config| config.registration as u32 == stamp.registration_gen)
        else {
            return;
        };
        let Some(inbox) = &self.input.drag_completions else {
            return;
        };
        let Some((slot, generation)) = inbox.admit(source, root, sequence.seat) else {
            return;
        };
        let preview = config.preview.clone();
        let subtree = match preview.as_deref().map(|preview| &preview.content) {
            Some(DragPreviewContent::Subtree(node)) => self.occupant_id(*node),
            _ => None,
        };
        let mut drag = DragSession {
            source,
            key: sequence.key,
            seat: sequence.seat,
            default_effect: config.payload.effect,
            payload: config.payload.clone(),
            effect_override: None,
            modifiers: self.input_modifiers(),
            preview,
            subtree,
            origin: self.surface_origin(root),
            lifetime: DragLifetime {
                registration: config.registration,
                slot,
                generation,
                inbox: Arc::downgrade(inbox),
                owner: config.owner.clone(),
            },
            finished: false,
            validator: None,
        };
        drag.payload.handles.transfer = Some(drag.identity());
        drag.update_effect();
        let legacy = self.input.arena.is_legacy(id);
        let point = sequence.last;
        if self
            .attach_transfer(id, root, drag, point, legacy)
            .is_none()
        {
            self.with_input_origin(root, sequence.seat, |tree| {
                let _ = tree.trigger(source.node, &EventKind::DragStart, pointer.source());
            });
            let _ = self.emit_cue(
                source.node,
                CueTrigger::DragStart,
                pointer.source(),
                sequence.seat,
                point,
            );
        }
    }
    pub(super) fn drop_target_at(
        &self,
        root: NodeId,
        point: [f32; 2],
        kind: DragKindId,
        filter: Option<&HitFilter<'_>>,
        allowed: impl Fn(NodeId, DropZone, &DropTarget) -> bool,
    ) -> Option<DropHit> {
        let seat = self.event_seat();
        let hit = self.layer_hit::<false>(root, seat, point, filter).0?;
        self.drop_target_from_hit(root, seat, hit, point, kind, allowed)
    }

    fn drop_target_from_hit(
        &self,
        root: NodeId,
        seat: SeatId,
        hit: NodeId,
        point: [f32; 2],
        kind: DragKindId,
        allowed: impl Fn(NodeId, DropZone, &DropTarget) -> bool,
    ) -> Option<DropHit> {
        if self.input_route_policy_for_seat(root, seat, hit) == InputRoutePolicy::EngineOnly {
            return None;
        }
        let drop_hit = |id| {
            let target = self.drop_target(id)?;
            if !target.accepts.contains(&kind)
                || self.eligibility(id).is_disabled()
                || self.input_route_policy_for_seat(root, seat, id) == InputRoutePolicy::EngineOnly
            {
                return None;
            }
            let [left, top] = self.layout_point(id, point)?;
            let rect = self.bounds(id)?;
            if rect.width <= 0.0
                || rect.height <= 0.0
                || !rect.contains(left, top)
                || !self.can_interact_for_seat(root, seat, id, Interaction::Pointer)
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
        if let Some((id, transfer)) = self.legacy_transfer(pointer)
            && transfer.root == root
        {
            self.reconcile_transfer_over(id, point, options);
        }
    }

    /// Re-evaluates the accepted hover target for one physical transfer.
    pub fn reconcile_transfer_drag_over(
        &mut self,
        root: NodeId,
        key: PointerSequenceKey,
        point: [f32; 2],
        options: DispatchOptions<'_>,
    ) {
        if let Some(id) = self.input.arena.active_id(key)
            && self
                .input
                .arena
                .transfer(id)
                .is_some_and(|transfer| transfer.root == root)
        {
            self.reconcile_transfer_over(id, point, options);
        }
    }

    pub(super) fn reconcile_transfer_over(
        &mut self,
        id: GestureId,
        point: [f32; 2],
        options: DispatchOptions<'_>,
    ) {
        let Some(transfer) = self.input.arena.transfer(id) else {
            return;
        };
        let root = transfer.root;
        if !transfer.session.is_live() {
            self.cancel_transfer(id);
            return;
        }
        let position = self.drag_pointer_at(root, transfer.session.seat, point, options);
        let over = self.pick_drag_target(root, position, &transfer.session, options);
        if let Some(transfer) = self.input.arena.transfer_mut(id) {
            transfer.position = Some(position);
        }
        self.set_transfer_over(id, over);
        self.sync_spring_load(id);
    }

    /// Refreshes a stationary drag after edge scrolling. Supply the current hit and drop policies.
    /// If a previously used policy is missing, clears the highlight and leaves the pick pending.
    pub fn reconcile_scrolled_drag_over(&mut self, options: DispatchOptions<'_>) {
        for id in self.transfer_ids() {
            let Some(position) = self
                .input
                .arena
                .transfer(id)
                .and_then(|transfer| transfer.position)
                .filter(|position| position.needs_rehit)
            else {
                continue;
            };
            if position.hit_filtered && options.hit_filter.is_none()
                || position.drop_filtered && options.drop_allowed.is_none()
            {
                self.set_transfer_over(id, None);
                if let Some(transfer) = self.input.arena.transfer_mut(id) {
                    transfer.spring = None;
                }
            } else {
                self.reconcile_transfer_over(id, position.point, options);
            }
        }
    }

    fn drag_pointer_at(
        &self,
        root: NodeId,
        seat: SeatId,
        point: [f32; 2],
        options: DispatchOptions<'_>,
    ) -> DragPointer {
        let hit = self
            .layer_hit::<false>(root, seat, point, options.hit_filter)
            .0;
        DragPointer {
            point,
            hit: hit.filter(|&target| {
                self.input_route_policy_for_seat(root, seat, target) != InputRoutePolicy::EngineOnly
            }),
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
            drag.seat,
            position.hit?,
            position.point,
            drag.payload.kind,
            |target, zone, config| {
                !source.is_some_and(|source| {
                    source == target
                        || (!config.allow_ui_descendant && self.is_within(target, source))
                }) && self.transfer_drop_allowed(drag, target, zone)
                    && options
                        .drop_allowed
                        .is_none_or(|allowed| allowed(self, source, target, &drag.payload, zone))
            },
        )
    }

    fn transfer_drop_allowed(&self, drag: &DragSession, target: NodeId, zone: DropZone) -> bool {
        drag.validator.as_ref().is_none_or(|validator| {
            (validator.0)(
                self,
                self.local_drag_source(drag),
                target,
                &drag.payload,
                zone,
            )
        })
    }

    pub(super) fn route_drag(
        &mut self,
        root: NodeId,
        event: PointerInput<'_>,
        filters: &InputFilters<'_, '_>,
    ) -> Option<InputResponse> {
        let (id, transfer) =
            self.legacy_transfer_for(filters.pointer.device.unwrap_or_default(), event.id)?;
        (transfer.root == root
            && matches!(event.phase, PointerPhase::Move(_) | PointerPhase::Up(_))
            && !matches!(event.phase, PointerPhase::Up(button) if button != transfer.session.key.button))
        .then(|| {
            self.route_transfer(
                id,
                event.phase,
                event.point,
                DispatchOptions {
                    hit_filter: filters.hit,
                    drop_allowed: filters.drop,
                },
            )
        })
    }

    /// Routes a move or matching release for an explicitly identified transfer.
    #[must_use]
    pub fn dispatch_transfer_drag(
        &mut self,
        root: NodeId,
        key: PointerSequenceKey,
        phase: PointerPhase,
        point: [f32; 2],
        options: DispatchOptions<'_>,
    ) -> InputResponse {
        if let Some(id) = self.input.arena.active_id(key)
            && let Some(transfer) = self
                .input
                .arena
                .transfer(id)
                .filter(|transfer| transfer.root == root)
        {
            let seat = transfer.session.seat;
            let response = if matches!(phase, PointerPhase::Move(_))
                || matches!(phase, PointerPhase::Up(button) if button == key.button)
            {
                self.refresh_affines();
                self.with_input_origin(root, seat, |tree| {
                    if matches!(phase, PointerPhase::Up(_)) {
                        take_by(&mut tree.input.buttons, |press| {
                            press.device == key.device
                                && press.key == (key.pointer, key.button)
                                && press.sequence == Some(key.sequence)
                                && press.surface == Some(root)
                        });
                    }
                    tree.route_transfer(id, phase, point, options)
                })
            } else {
                InputResponse::default()
            };
            self.finish_input_dispatch(root, seat, response)
        } else {
            self.finish_input_dispatch(root, SeatId::PRIMARY, InputResponse::default())
        }
    }

    fn route_transfer(
        &mut self,
        id: GestureId,
        phase: PointerPhase,
        point: [f32; 2],
        options: DispatchOptions<'_>,
    ) -> InputResponse {
        let Some(transfer) = self.input.arena.transfer(id) else {
            return InputResponse::default();
        };
        if !transfer.session.is_live() {
            self.cancel_transfer(id);
            return InputResponse::routed(None, true).with_verdict(RoutingVerdict::CleanupOnly);
        }
        let root = transfer.root;
        let key = transfer.session.key;
        let seat = transfer.session.seat;
        let over = match phase {
            PointerPhase::Move(_) => {
                let _ = self.advance_gesture(id, point, self.input_time_ns());
                self.move_drag_preview(id, point);
                self.reconcile_transfer_over(id, point, options);
                self.input
                    .arena
                    .transfer(id)
                    .and_then(|transfer| transfer.over)
            }
            PointerPhase::Up(button) if button == key.button => {
                let position = self.drag_pointer_at(root, seat, point, options);
                let over = self.pick_drag_target(root, position, &transfer.session, options);
                let source = self.local_drag_source(&transfer.session);
                let _ = self.release_gesture(id, point, self.input_time_ns(), false);
                let Some(transfer) = self.detach_transfer(id, false, true) else {
                    return InputResponse::routed(None, true)
                        .with_verdict(RoutingVerdict::CleanupOnly);
                };
                let destination =
                    over.and_then(|(target, zone)| self.drop_destination(root, target, zone));
                if let Some(DropDestination {
                    target,
                    zone,
                    surface,
                    ..
                }) = destination
                {
                    // The destination and origin queues each own an action. Completion moves the
                    // original payload into the origin queue after this delivery copy.
                    self.emit_action(UiAction::DragDrop {
                        source,
                        target,
                        payload: transfer.session.payload.clone(),
                        zone,
                        source_kind: key.pointer.source(),
                        surface,
                    });
                    let _ =
                        self.trigger_for_seat(target, &EventKind::Drop, key.pointer.source(), seat);
                    let _ =
                        self.emit_cue(target, CueTrigger::Drop, key.pointer.source(), seat, point);
                }
                self.finish_drag(transfer.session, destination);
                over
            }
            _ => transfer.over,
        };
        InputResponse::routed(over.map(|over| over.0), true).with_verdict(RoutingVerdict::Capture)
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
    use crate::{InputDeviceId, PhysicalSequenceId, PointerButton, PseudoState};

    const TRANSFER_KIND: DragKindId = DragKindId(21);
    const HANDLES: [u64; 3] = [11, 22, 33];

    fn transfer_tree() -> (UiTree, NodeId) {
        let mut tree = UiTree::new();
        let root = tree.spawn(NodeKind::Box, NodeStyle::default());
        tree.set_bounds(root, Rect::new(0.0, 0.0, 100.0, 100.0));
        (tree, root)
    }

    fn physical_key(device: u64, serial: u64) -> PointerSequenceKey {
        PointerSequenceKey {
            device: InputDeviceId(device),
            pointer: PointerId::Touch(5),
            button: PointerButton::Primary,
            sequence: PhysicalSequenceId(serial),
        }
    }

    fn start_transfer(tree: &mut UiTree, root: NodeId, key: PointerSequenceKey) {
        let id = tree
            .begin_pointer_sequence(root, SeatId::PRIMARY, key, [10.0; 2], 1)
            .unwrap();
        tree.register_transfer_drag_candidate(id, root, 0, 6.0, false)
            .unwrap();
        assert!(tree.seal_pointer_sequence(id).is_empty());
        let events = tree.advance_pointer_sequence(key, [20.0, 10.0], 2);
        assert!(events.iter().any(|event| matches!(
            event.delivery,
            super::super::arena::GestureDelivery::Begin { .. }
        )));
        assert!(tree.transfer_drag(key).is_some());
    }

    #[test]
    fn external_drop_settles_the_origin_once_and_frees_its_slot() {
        use crate::ActionId;

        let (mut tree, source) = transfer_tree();
        let payload = DragPayload::with_handles(TRANSFER_KIND, HANDLES);
        tree.set_drag_source(source, Some(payload.clone()));
        tree.set_event_actions(source, &[(EventKind::DragEnd, ActionId(1))]);

        for serial in 0..=(GestureArena::MAX_SEQUENCES as u64) {
            let key = physical_key(1, serial);
            start_transfer(&mut tree, source, key);
            let (transfer, drag) = tree.take_transfer_drag(key).unwrap();
            let scene = drag.into_external_drop();
            assert_eq!(scene.transfer(), transfer);
            assert_eq!(scene.payload().handles.as_slice(), HANDLES);
            assert!(scene.is_live());
            assert!(tree.transfer_drag(key).is_none());
            assert_eq!(
                scene.finish(ExternalDropOutcome::Commit),
                ExternalDropOutcome::Commit
            );
            let mut actions = tree.drain_actions();
            assert!(
                matches!(actions.next(), Some(UiAction::Trigger { source: node, action: ActionId(1), .. }) if node == source)
            );
            assert!(actions.next().is_none());
        }

        for case in 0..3 {
            let key = physical_key(2, case);
            start_transfer(&mut tree, source, key);
            let (_, drag) = tree.take_transfer_drag(key).unwrap();
            let scene = drag.into_external_drop();
            match case {
                0 => drop(scene),
                1 => assert_eq!(
                    scene.finish(ExternalDropOutcome::Cancel),
                    ExternalDropOutcome::Cancel
                ),
                _ => {
                    tree.set_drag_source(source, Some(payload.clone()));
                    assert!(!scene.is_live());
                    assert_eq!(
                        scene.finish(ExternalDropOutcome::Commit),
                        ExternalDropOutcome::Cancel
                    );
                }
            }
            let mut actions = tree.drain_actions();
            let action = actions.next().unwrap();
            assert!(
                matches!(&action, UiAction::DragCancel { payload, .. } if payload.handles.as_slice() == HANDLES)
            );
            assert_eq!(action.transfer_identity().unwrap().key, key);
            assert!(actions.next().is_none());
        }
    }

    #[test]
    fn cancelling_one_physical_transfer_leaves_the_other_deliverable() {
        let (mut origin, source) = transfer_tree();
        origin.set_drag_source(
            source,
            Some(DragPayload::with_handles(TRANSFER_KIND, HANDLES)),
        );
        let first = physical_key(1, 7);
        let second = physical_key(2, 7);
        start_transfer(&mut origin, source, first);
        start_transfer(&mut origin, source, second);
        let (mut receiver, target) = transfer_tree();
        receiver.set_drop_target(target, Some(DropTarget::new(TRANSFER_KIND)));
        for key in [first, second] {
            let (handoff, drag) = origin.take_transfer_drag(key).unwrap();
            assert_eq!(handoff.source, origin.occupant_id(source).unwrap());
            assert_eq!(
                (handoff.device, handoff.pointer, handoff.sequence),
                (key.device, key.pointer, key.sequence)
            );
            receiver
                .resume_transfer_drag(target, handoff, drag, [15.0; 2])
                .unwrap();
            assert_eq!(
                receiver
                    .dispatch_transfer_drag(
                        target,
                        key,
                        PointerPhase::Move([1.0; 2]),
                        [16.0; 2],
                        Default::default()
                    )
                    .target,
                Some(target)
            );
        }
        assert!(
            receiver
                .pseudo_state(target)
                .contains(PseudoState::DRAG_OVER)
        );
        assert!(!receiver.cancel_pointer_sequence(first).is_empty());
        assert!(receiver.transfer_drag(first).is_none());
        assert!(receiver.transfer_drag(second).is_some());
        assert!(
            receiver
                .pseudo_state(target)
                .contains(PseudoState::DRAG_OVER)
        );
        assert!(origin.drag_source_active(source));
        assert!(
            !receiver
                .dispatch_transfer_drag(
                    target,
                    first,
                    PointerPhase::Up(first.button),
                    [16.0; 2],
                    Default::default()
                )
                .consumed
        );
        assert_eq!(
            receiver
                .dispatch_transfer_drag(
                    target,
                    second,
                    PointerPhase::Up(second.button),
                    [16.0; 2],
                    Default::default()
                )
                .target,
            Some(target)
        );
        assert!(
            !receiver
                .pseudo_state(target)
                .contains(PseudoState::DRAG_OVER)
        );
        assert!(!origin.drag_source_active(source));
        let mut actions = origin.drain_actions();
        assert!(
            matches!(actions.next(), Some(UiAction::DragCancel { payload, .. }) if payload.handles.as_slice() == HANDLES)
        );
        assert!(
            matches!(actions.next(), Some(UiAction::DragEnd { payload, destination, .. })
            if payload.handles.as_slice() == HANDLES && destination.target == target)
        );
        assert!(actions.next().is_none());
    }

    #[test]
    fn retiring_a_surface_settles_its_handoff_and_collecting_press() {
        let (mut origin, source) = transfer_tree();
        origin.set_drag_source(
            source,
            Some(DragPayload::with_handles(TRANSFER_KIND, HANDLES)),
        );
        let transfer = physical_key(1, 7);
        start_transfer(&mut origin, source, transfer);
        let (handoff, drag) = origin.take_transfer_drag(transfer).unwrap();

        let (mut receiver, surface) = transfer_tree();
        let other_surface = receiver.spawn(NodeKind::Box, NodeStyle::default());
        receiver
            .resume_transfer_drag(surface, handoff, drag, [15.0; 2])
            .unwrap();
        let collecting = physical_key(2, 7);
        let sibling = physical_key(3, 7);
        receiver
            .begin_pointer_sequence(surface, SeatId::PRIMARY, collecting, [15.0; 2], 3)
            .unwrap();
        let sibling_id = receiver
            .begin_pointer_sequence(other_surface, SeatId::PRIMARY, sibling, [15.0; 2], 3)
            .unwrap();

        assert_eq!(receiver.cancel_gestures_for_node(surface, false), 2);
        assert!(receiver.transfer_drag(transfer).is_none());
        assert!(receiver.gesture_arena().active_id(collecting).is_none());
        assert_eq!(
            receiver.gesture_arena().active_id(sibling),
            Some(sibling_id)
        );
        let mut actions = origin.drain_actions();
        assert!(matches!(
            actions.next(),
            Some(UiAction::DragCancel { payload, .. }) if payload.handles.as_slice() == HANDLES
        ));
        assert!(actions.next().is_none());
    }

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

        start(&mut origin, 5.0);
        let session = origin.take_drag_session().unwrap();
        let mut receiver = UiTree::new();
        let receiver_root = receiver.spawn(NodeKind::Box, NodeStyle::default());
        receiver
            .resume_drag_session(receiver_root, session, [15.0, 5.0])
            .unwrap();
        assert!(origin.drag_source_active(source));
        release(&mut receiver, receiver_root);
        assert!(!origin.drag_source_active(source));

        origin.flush_drag_events();
        start(&mut origin, 55.0);
        assert!(origin.drag_source_active(other));
        assert!(!origin.drag_source_active(source));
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
        for handle in 0..GestureArena::MAX_SEQUENCES {
            let id = tree.spawn(NodeKind::Box, NodeStyle::default());
            tree.set_drag_source(id, Some(DragPayload::new(DragKindId(1), handle as u64)));
            tree.input
                .drag_completions
                .as_ref()
                .unwrap()
                .admit(tree.occupant_id(id).unwrap(), id, SeatId::PRIMARY)
                .unwrap();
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
        assert!(sources.iter().all(|&id| tree.drag_source_active(id)));
    }

    #[test]
    fn child_source_transfer_survives_preview_layer_open_on_foreign_tree() {
        let (mut origin, root) = transfer_tree();
        let child = origin
            .spawn_child(root, NodeKind::Box, NodeStyle::default())
            .unwrap();
        origin.set_bounds(child, Rect::new(0.0, 0.0, 40.0, 40.0));
        origin.set_drag_source(child, Some(DragPayload::new(TRANSFER_KIND, 7)));

        let pointer = PointerId::Mouse;
        let primary = PointerButton::Primary;
        let _ = origin.dispatch(
            root,
            PointerPhase::Down(primary).at(pointer, [5.0, 5.0]),
            Default::default(),
        );
        let _ = origin.dispatch(
            root,
            PointerPhase::Move([12.0, 0.0]).at(pointer, [17.0, 5.0]),
            Default::default(),
        );
        let session = origin.take_drag_session().unwrap();

        let (mut receiver, target) = transfer_tree();
        receiver.set_drop_target(target, Some(DropTarget::new(TRANSFER_KIND)));
        assert!(receiver.kind(child).is_none());
        receiver
            .resume_drag_session(target, session, [10.0, 10.0])
            .unwrap();
        let _ = receiver.dispatch(
            target,
            PointerPhase::Move([2.0, 0.0]).at(pointer, [12.0, 10.0]),
            Default::default(),
        );
        assert_eq!(receiver.drag_over(), Some((target, DropZone::Inside)));
        let _ = receiver.dispatch(
            target,
            PointerPhase::Up(primary).at(pointer, [12.0, 10.0]),
            Default::default(),
        );
        assert!(matches!(
            receiver.pending_actions(),
            [UiAction::DragDrop {
                source: None,
                target: drop_target,
                ..
            }] if *drop_target == target
        ));
    }
}
