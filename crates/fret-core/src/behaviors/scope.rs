//! Logical boundaries for input arbitration, focus, and commands.

use std::iter::successors;

use rustc_hash::FxHashMap;
use smallvec::SmallVec;

use super::{DismissReason, Layer, LayerKind, NavTrap, PlacementTarget};
use crate::{
    NodeId, OccupantEpoch, OccupantId, PseudoState, SeatId, TreeError, TreeId, UiTree,
    tree::next_identity,
};

/// A boundary registration issued by the scope tree of one [`TreeId`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct ScopeId(pub u64);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
/// Kind of logical boundary a node registers with the scope tree.
pub enum ScopeKind {
    /// Presenting root that establishes a surface route.
    Surface,
    /// Mounted content boundary with its own lifecycle and scope ownership.
    Mount,
    /// Native popup presentation with a captured logical opener.
    Portal,
    /// Contained layer presentation on an existing surface.
    Overlay,
    /// Boundary for focus traversal and containment.
    FocusScope,
    /// Boundary that contributes a key or command context.
    KeyContext,
    /// Active branch of a presentation stack with a seat-aware routing policy.
    ActiveStack,
}

/// Determines when the host may route input to its engine.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum InputRoutePolicy {
    #[default]
    /// Keeps picked input within the UI route.
    UiOnly,
    /// Allows UI handling first and forwards an unconsumed event to the engine.
    UiThenEngine,
    /// Bypasses new UI handling while allowing required cleanup of existing interactions.
    EngineOnly,
}

impl InputRoutePolicy {
    pub(crate) fn allows_ui(self) -> bool {
        self != Self::EngineOnly
    }
}

/// Spatial extent of a presentation's input boundary.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ScopeExtent {
    /// Applies the boundary within a local panel.
    LocalPanel,
    #[default]
    /// Applies the boundary across the presenting surface.
    SurfaceGlobal,
}

/// A non-modal presentation admitted into an otherwise containing focus scope.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FocusScopeBranch {
    /// Containing focus scope that admitted the branch.
    pub scope: ScopeId,
    /// Occupant of the admitted presentation root.
    pub branch: OccupantId,
    /// Opening generation for which the admission remains valid.
    pub opening_generation: u64,
}

/// Independent routing rules of a registered scope boundary.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ScopePolicy {
    /// Keeps sequential Tab traversal inside the scope.
    pub traps_tab: bool,
    /// Axes on which directional focus traversal stops at the boundary.
    pub dir_nav: NavTrap,
    /// Contains pointer routing within the boundary.
    pub pointer: bool,
    /// Keeps UI-routed wheel input picked by this boundary from passing to the engine.
    pub wheel: bool,
    /// Allows this boundary to initiate at least one routed dismissal reason.
    pub dismiss: bool,
    /// Contains shortcut routing within the boundary.
    pub shortcut: bool,
    /// Policy for passing input through to the host engine.
    pub input_route_policy: InputRoutePolicy,
}

/// The single owner or outcome chosen for a routed input event.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum RoutingVerdict {
    /// The active input method owns this delivery.
    Ime,
    /// An existing pointer or input capture owns the route.
    Capture,
    /// A keymap prefix is awaiting another chord stroke.
    ChordPrefix,
    /// Key routing selected a command.
    Command,
    /// UI default handling is eligible. A `UiThenEngine` route can leave the event unconsumed.
    ControlDefault,
    #[default]
    /// The host may continue routing to underlying engine input.
    PassToEngine,
    /// The event retired existing UI state without starting a new interaction.
    CleanupOnly,
    /// UI handled or blocked the event.
    ConsumedByUi,
}

/// Host-issued credential for one native popup presentation. Validate each hop along
/// the popup chain against its current presentation, opening, and live logical opener.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PopupHopCredential {
    /// The host currently presents this popup on its surface.
    pub presented: bool,
    /// Tree that owns the popup and its retained opener.
    pub tree: TreeId,
    /// Root through which the popup is presented.
    pub surface_root: NodeId,
    /// Occupancy of the node that opened this presentation.
    pub logical_opener: OccupantId,
    /// Each presentation has its own generation, including when the same occupant reopens.
    pub opening_generation: u64,
}

/// Per-tree index for registered scope boundaries. Ordinary nodes use retained ancestry.
#[derive(Debug, Default)]
pub struct ScopeTree {
    columns: Option<Box<ScopeColumns>>,
}

/// A read-only view of one registration. Use [`UiTree::nearest_scope`] for live lookup.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ScopeRecord {
    /// Identity of this boundary registration.
    pub id: ScopeId,
    /// Node that owns the registration.
    pub node: NodeId,
    /// Occupancy epoch of `node` at registration time.
    pub occupant: OccupantEpoch,
    /// Role of the registered boundary in input and focus routing.
    pub kind: ScopeKind,
    /// Enclosing scope reached through logical ancestry, when present.
    pub logical_parent: Option<ScopeId>,
    /// Live opener captured for an overlay or portal route, when present.
    pub logical_opener: Option<OccupantId>,
    /// Associated presenting root, when one has been resolved.
    pub surface_root: Option<NodeId>,
    /// Mounted content root that owns this scope, if applicable.
    pub mount_scope: Option<NodeId>,
    /// Serial for the current presentation opening, or zero for an ordinary registration.
    pub opening_generation: u64,
    /// Seat that opened this presentation, when recorded.
    pub opening_seat: Option<SeatId>,
    /// Spatial reach of this boundary on its presenting surface.
    pub scope_extent: ScopeExtent,
    /// Whether the boundary is currently active.
    pub active: bool,
    /// Policy projected for this registration.
    pub policy: ScopePolicy,
    modal_panel: Option<NodeId>,
    surface_registration: Option<ScopeId>,
    parent_presentation: Option<ScopeId>,
}

#[derive(Debug, Default)]
struct ScopeColumns {
    by_node: FxHashMap<NodeId, SmallVec<[(ScopeKind, ScopeId); 2]>>,
    rows: FxHashMap<ScopeId, usize>,
    ids: Vec<ScopeId>,
    nodes: Vec<NodeId>,
    occupants: Vec<OccupantEpoch>,
    kinds: Vec<ScopeKind>,
    parents: Vec<Option<ScopeId>>,
    parent_presentations: Vec<Option<ScopeId>>,
    openers: Vec<Option<OccupantId>>,
    surfaces: Vec<Option<NodeId>>,
    surface_registrations: Vec<Option<ScopeId>>,
    mounts: Vec<Option<NodeId>>,
    openings: Vec<u64>,
    active: Vec<bool>,
    policies: Vec<ScopePolicy>,
    modal_panels: Vec<Option<NodeId>>,
    opening_seats: Vec<Option<SeatId>>,
    extents: Vec<ScopeExtent>,
    seat_defaults: FxHashMap<SeatId, OccupantId>,
    seat_active_policies: FxHashMap<(ScopeId, SeatId), InputRoutePolicy>,
    branches: FxHashMap<ScopeId, SmallVec<[FocusScopeBranch; 1]>>,
}

impl ScopeKind {
    fn is_presentation(self) -> bool {
        matches!(self, Self::Overlay | Self::Portal)
    }

    fn precedence(self) -> u8 {
        match self {
            Self::ActiveStack => 0,
            Self::FocusScope => 1,
            Self::KeyContext => 2,
            Self::Portal | Self::Overlay => 3,
            Self::Mount => 4,
            Self::Surface => 5,
        }
    }
}

impl ScopeTree {
    /// Counts the stored boundary registrations.
    pub fn len(&self) -> usize {
        self.columns.as_ref().map_or(0, |columns| columns.ids.len())
    }

    /// Reports whether any scope boundaries are registered.
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Finds a stored registration by owning node and boundary kind.
    pub fn scope_for(&self, node: NodeId, kind: ScopeKind) -> Option<ScopeId> {
        self.registrations(node)
            .iter()
            .find_map(|&(registered, id)| (registered == kind).then_some(id))
    }

    /// Reads the stored registration by generation. Live retained ancestry is available
    /// through [`UiTree::scope_record`].
    pub fn get(&self, id: ScopeId) -> Option<ScopeRecord> {
        let columns = self.columns.as_ref()?;
        let row = *columns.rows.get(&id)?;
        Some(ScopeRecord {
            id,
            node: columns.nodes[row],
            occupant: columns.occupants[row],
            kind: columns.kinds[row],
            logical_parent: columns.parents[row],
            parent_presentation: columns.parent_presentations[row],
            logical_opener: columns.openers[row],
            surface_root: columns.surfaces[row],
            mount_scope: columns.mounts[row],
            opening_generation: columns.openings[row],
            opening_seat: columns.opening_seats[row],
            scope_extent: columns.extents[row],
            active: columns.active[row],
            policy: columns.policies[row],
            modal_panel: columns.modal_panels[row],
            surface_registration: columns.surface_registrations[row],
        })
    }

    fn registrations(&self, node: NodeId) -> &[(ScopeKind, ScopeId)] {
        self.columns
            .as_ref()
            .and_then(|columns| columns.by_node.get(&node))
            .map_or(&[], |entries| entries.as_slice())
    }

    fn at(&self, node: NodeId, kind: ScopeKind) -> Option<ScopeRecord> {
        self.get(self.scope_for(node, kind)?)
    }

    fn presentation(&self, node: NodeId) -> Option<ScopeRecord> {
        let &(_, id) = self
            .registrations(node)
            .iter()
            .find(|(kind, _)| kind.is_presentation())?;
        self.get(id)
    }

    fn register(&mut self, mut scope: ScopeRecord) -> ScopeId {
        if let Some(current) = self.at(scope.node, scope.kind) {
            if current.occupant == scope.occupant
                && current.opening_generation == scope.opening_generation
            {
                scope.id = current.id;
                self.update(scope);
                return scope.id;
            }
            self.unregister(scope.node, scope.kind);
        }
        // A presentation registration lasts for one opening and shares its generation.
        let id = if scope.opening_generation == 0 {
            ScopeId(next_identity())
        } else {
            ScopeId(scope.opening_generation)
        };
        let columns = self.columns.get_or_insert_with(Box::default);
        let registrations = columns.by_node.entry(scope.node).or_default();
        let at =
            registrations.partition_point(|(kind, _)| kind.precedence() <= scope.kind.precedence());
        registrations.insert(at, (scope.kind, id));
        columns.rows.insert(id, columns.ids.len());
        columns.ids.push(id);
        columns.nodes.push(scope.node);
        columns.occupants.push(scope.occupant);
        columns.kinds.push(scope.kind);
        columns.parents.push(scope.logical_parent);
        columns.parent_presentations.push(scope.parent_presentation);
        columns.openers.push(scope.logical_opener);
        columns.surfaces.push(scope.surface_root);
        columns
            .surface_registrations
            .push(scope.surface_registration);
        columns.mounts.push(scope.mount_scope);
        columns.openings.push(scope.opening_generation);
        columns.active.push(scope.active);
        columns.policies.push(scope.policy);
        columns.modal_panels.push(scope.modal_panel);
        columns.opening_seats.push(scope.opening_seat);
        columns.extents.push(scope.scope_extent);
        id
    }

    fn update(&mut self, scope: ScopeRecord) {
        let Some(columns) = &mut self.columns else {
            return;
        };
        let Some(&row) = columns.rows.get(&scope.id) else {
            return;
        };
        columns.parents[row] = scope.logical_parent;
        columns.parent_presentations[row] = scope.parent_presentation;
        columns.openers[row] = scope.logical_opener;
        columns.surfaces[row] = scope.surface_root;
        columns.surface_registrations[row] = scope.surface_registration;
        columns.mounts[row] = scope.mount_scope;
        columns.active[row] = scope.active;
        columns.policies[row] = scope.policy;
        columns.modal_panels[row] = scope.modal_panel;
        columns.opening_seats[row] = scope.opening_seat;
        columns.extents[row] = scope.scope_extent;
    }

    pub(crate) fn unregister(&mut self, node: NodeId, kind: ScopeKind) {
        let Some(columns) = &mut self.columns else {
            return;
        };
        let std::collections::hash_map::Entry::Occupied(mut entry) = columns.by_node.entry(node)
        else {
            return;
        };
        let Some(index) = entry
            .get()
            .iter()
            .position(|&(registered, _)| registered == kind)
        else {
            return;
        };
        let (_, id) = entry.get_mut().remove(index);
        if entry.get().is_empty() {
            entry.remove();
        }
        Self::remove_row(columns, id);
    }

    fn remove_row(columns: &mut ScopeColumns, id: ScopeId) {
        let Some(row) = columns.rows.remove(&id) else {
            return;
        };
        columns.ids.swap_remove(row);
        columns.nodes.swap_remove(row);
        columns.occupants.swap_remove(row);
        columns.kinds.swap_remove(row);
        columns.parents.swap_remove(row);
        columns.parent_presentations.swap_remove(row);
        columns.openers.swap_remove(row);
        columns.surfaces.swap_remove(row);
        columns.surface_registrations.swap_remove(row);
        columns.mounts.swap_remove(row);
        columns.openings.swap_remove(row);
        columns.active.swap_remove(row);
        columns.policies.swap_remove(row);
        columns.modal_panels.swap_remove(row);
        columns.opening_seats.swap_remove(row);
        columns.extents.swap_remove(row);
        columns.branches.remove(&id);
        columns
            .seat_active_policies
            .retain(|&(scope, _), _| scope != id);
        if let Some(&moved) = columns.ids.get(row) {
            columns.rows.insert(moved, row);
        }
    }

    /// Retires registrations for a removed node or the previous occupant of its slot.
    /// Layer close bookkeeping reads the registration, so run it before retiring the row.
    pub(crate) fn retire_node(&mut self, node: NodeId) {
        if let Some(columns) = &mut self.columns {
            columns
                .seat_defaults
                .retain(|_, occupant| occupant.node != node);
            if let Some(registrations) = columns.by_node.remove(&node) {
                for (_, id) in registrations {
                    Self::remove_row(columns, id);
                }
            }
            columns.branches.retain(|_, branches| {
                branches.retain(|branch| branch.branch.node != node);
                !branches.is_empty()
            });
        }
    }

    pub(super) fn close_presentation(&mut self, root: NodeId) {
        if let Some(scope) = self.presentation(root) {
            self.unregister(root, scope.kind);
        }
    }

    pub(super) fn clear_presentation_opener(&mut self, root: NodeId) {
        if let Some(mut scope) = self.presentation(root)
            && scope.logical_opener.is_some()
        {
            scope.logical_opener = None;
            self.update(scope);
        }
    }

    pub(super) fn clear_presentation_seat(&mut self, root: NodeId) {
        self.set_presentation_seat(root, None);
    }

    pub(super) fn set_presentation_seat(&mut self, root: NodeId, seat: Option<SeatId>) {
        if let Some(mut scope) = self.presentation(root) {
            scope.opening_seat = seat;
            self.update(scope);
        }
    }

    pub(super) fn park_presentation(&mut self, root: NodeId) {
        if let Some(mut scope) = self.presentation(root) {
            scope.logical_parent = None;
            scope.parent_presentation = None;
            scope.logical_opener = None;
            scope.mount_scope = None;
            scope.surface_root = None;
            scope.surface_registration = None;
            scope.modal_panel = None;
            scope.opening_seat = None;
            self.update(scope);
        }
    }

    pub(super) fn mark_presentation_exiting(&mut self, root: NodeId) -> bool {
        let Some(mut scope) = self.presentation(root).filter(|scope| scope.active) else {
            return false;
        };
        scope.active = false;
        self.update(scope);
        if let Some(columns) = &mut self.columns {
            columns.branches.remove(&scope.id);
            columns.branches.retain(|_, branches| {
                branches.retain(|branch| branch.branch.node != root);
                !branches.is_empty()
            });
        }
        true
    }

    pub(super) fn deactivate(&mut self, node: NodeId, kind: ScopeKind) {
        if let Some(mut scope) = self.at(node, kind) {
            scope.active = false;
            self.update(scope);
        }
    }

    pub(super) fn presentation_is_exiting(&self, root: NodeId) -> bool {
        self.presentation(root)
            .is_some_and(|scope| !scope.active && scope.surface_root.is_some())
    }

    pub(super) fn assign_layer_mount(&mut self, root: NodeId, mount: Option<NodeId>) {
        if let Some(mut scope) = self.presentation(root) {
            scope.mount_scope = mount;
            scope.scope_extent = if mount.is_some() || scope.modal_panel.is_some() {
                ScopeExtent::LocalPanel
            } else {
                ScopeExtent::SurfaceGlobal
            };
            self.update(scope);
        }
    }
}

impl ScopeTree {
    /// The retained default pane credential, if one has been assigned.
    pub fn seat_default_scope(&self, seat: SeatId) -> Option<OccupantId> {
        self.columns.as_ref()?.seat_defaults.get(&seat).copied()
    }

    /// Borrows the presentation branches admitted into a containing focus scope.
    pub fn focus_scope_branches(&self, scope: ScopeId) -> &[FocusScopeBranch] {
        self.columns
            .as_ref()
            .and_then(|columns| columns.branches.get(&scope))
            .map_or(&[], |branches| branches.as_slice())
    }

    /// Looks up the stored overlay or portal registration for a presentation root.
    pub fn presentation_scope(&self, root: NodeId) -> Option<ScopeRecord> {
        self.presentation(root)
    }

    pub(crate) fn seat_active_policy(
        &self,
        scope: ScopeId,
        seat: SeatId,
    ) -> Option<InputRoutePolicy> {
        self.columns
            .as_ref()?
            .seat_active_policies
            .get(&(scope, seat))
            .copied()
    }

    pub(crate) fn forget_seat(&mut self, seat: SeatId) {
        if let Some(columns) = &mut self.columns {
            columns.seat_defaults.remove(&seat);
            columns
                .seat_active_policies
                .retain(|&(_, entry_seat), _| entry_seat != seat);
        }
    }
}

impl UiTree {
    /// Binds a seat without focus to its pane's input route. A retired occupant or seat
    /// loses the binding. Setting a new binding also registers the seat on its surface.
    pub fn set_seat_default_scope(&mut self, seat: SeatId, pane: Option<NodeId>) -> bool {
        if let Some(pane) = pane {
            let Some(occupant) = self.occupant_id(pane) else {
                return false;
            };
            let surface = self.interaction_root(pane);
            self.note_seat_surface(surface, seat);
            self.scope_tree
                .columns
                .get_or_insert_with(Box::default)
                .seat_defaults
                .insert(seat, occupant);
        } else if let Some(columns) = &mut self.scope_tree.columns {
            columns.seat_defaults.remove(&seat);
        }
        self.reconcile_input_route_policy();
        true
    }

    /// Returns the default UI scope assigned to this seat while its occupant remains live.
    pub fn seat_default_scope(&self, seat: SeatId) -> Option<NodeId> {
        let occupant = self.scope_tree.seat_default_scope(seat)?;
        (occupant.is_live_in(self)
            && self.is_available(occupant.node)
            && self.interaction_mount_live(occupant.node))
        .then_some(occupant.node)
    }

    pub(crate) fn seat_scope_target(&self, surface: NodeId, seat: SeatId) -> Option<NodeId> {
        let presents_for_input = |&node: &NodeId| {
            self.anchor_presents_on(surface, node)
                && !self.layers().is_placement_hidden(self.routed_root(node))
        };
        self.focused_for_seat(seat)
            .filter(presents_for_input)
            .or_else(|| self.seat_default_scope(seat).filter(presents_for_input))
            .or_else(|| {
                self.interactive_layers(surface)
                    .rfind(|layer| {
                        self.scope_tree
                            .presentation(layer.root)
                            .is_some_and(|scope| {
                                scope.opening_seat == Some(seat)
                                    && scope.scope_extent == ScopeExtent::LocalPanel
                            })
                    })
                    .map(|layer| layer.root)
            })
    }

    /// Admits a live non-modal layer into a focus boundary, for example a separate
    /// portal carrying a combobox list. Both credentials must remain live in this opening.
    pub fn set_focus_scope_branch(&mut self, scope: NodeId, branch: NodeId, allowed: bool) -> bool {
        let Some(boundary) = self
            .scope_tree
            .presentation(scope)
            .or_else(|| self.live_scope_at(scope, ScopeKind::FocusScope))
        else {
            return false;
        };
        if !allowed {
            if let Some(columns) = &mut self.scope_tree.columns
                && let Some(branches) = columns.branches.get_mut(&boundary.id)
            {
                branches.retain(|entry| entry.branch.node != branch);
                if branches.is_empty() {
                    columns.branches.remove(&boundary.id);
                }
            }
        } else {
            let Some(presentation) = self.scope_tree.presentation(branch) else {
                return false;
            };
            let Some(occupant) = self.occupant_id(branch) else {
                return false;
            };
            if scope == branch
                || !boundary.active
                || !self.layer_presentation_is_live(branch)
                || self
                    .layers
                    .layer(branch)
                    .is_none_or(|layer| layer.kind == LayerKind::Modal)
                || !boundary
                    .surface_root
                    .is_some_and(|surface| presentation.surface_root == Some(surface))
                || !self.same_interaction_mount(scope, branch)
                || self.logical_scope_contains(branch, scope)
            {
                return false;
            }
            let branches = self
                .scope_tree
                .columns
                .get_or_insert_with(Box::default)
                .branches
                .entry(boundary.id)
                .or_default();
            branches.retain(|entry| entry.branch.node != branch);
            branches.push(FocusScopeBranch {
                scope: boundary.id,
                branch: occupant,
                opening_generation: presentation.opening_generation,
            });
        }
        self.invalidate_pointer_geometry();
        true
    }

    /// Registers an input surface at the point where its owner begins routing it.
    pub fn register_surface_scope(&mut self, root: NodeId) -> Option<ScopeId> {
        if let Some(scope) = self.live_scope_at(root, ScopeKind::Surface) {
            return Some(scope.id);
        }
        self.register_retained_scope(root, ScopeKind::Surface, Some(root), ScopePolicy::default())
    }

    /// Sets the active stack boundary that owns the selected branch's input policy.
    pub fn set_active_stack_scope(
        &mut self,
        node: NodeId,
        policy: Option<InputRoutePolicy>,
    ) -> Option<ScopeId> {
        let old = self
            .live_scope_at(node, ScopeKind::ActiveStack)
            .map(|scope| scope.policy.input_route_policy);
        let scope = if let Some(input_route_policy) = policy {
            self.register_retained_scope(
                node,
                ScopeKind::ActiveStack,
                Some(self.interaction_root(node)),
                ScopePolicy {
                    input_route_policy,
                    ..ScopePolicy::default()
                },
            )
        } else {
            self.scope_tree.unregister(node, ScopeKind::ActiveStack);
            None
        };
        if old != policy && (scope.is_some() || old.is_some()) {
            self.reconcile_input_route_policy();
        }
        scope
    }

    /// Sets or clears a per-seat input route policy override on a registered `ActiveStack` scope.
    ///
    /// Seats without an override inherit the scope's base policy from [`Self::set_active_stack_scope`].
    pub fn set_active_stack_policy_for_seat(
        &mut self,
        node: NodeId,
        seat: SeatId,
        policy: Option<InputRoutePolicy>,
    ) -> bool {
        let Some(scope) = self.live_scope_at(node, ScopeKind::ActiveStack) else {
            return false;
        };
        let columns = self.scope_tree.columns.get_or_insert_with(Box::default);
        let changed = match policy {
            Some(policy) => {
                columns
                    .seat_active_policies
                    .insert((scope.id, seat), policy)
                    != Some(policy)
            }
            None => columns
                .seat_active_policies
                .remove(&(scope.id, seat))
                .is_some(),
        };
        if changed {
            self.reconcile_input_route_policy();
        }
        true
    }

    pub(crate) fn register_retained_scope(
        &mut self,
        node: NodeId,
        kind: ScopeKind,
        surface_root: Option<NodeId>,
        policy: ScopePolicy,
    ) -> Option<ScopeId> {
        let occupant = self.occupant_epoch(node)?;
        let logical_parent = self.retained_scope_parent(node, kind);
        let mount_scope = if kind == ScopeKind::Mount {
            Some(node)
        } else {
            self.mount_scope(node)
        };
        Some(self.scope_tree.register(ScopeRecord {
            id: ScopeId(0),
            node,
            occupant,
            kind,
            logical_parent,
            logical_opener: None,
            surface_root,
            mount_scope,
            opening_generation: 0,
            opening_seat: None,
            scope_extent: ScopeExtent::SurfaceGlobal,
            active: true,
            policy,
            modal_panel: None,
            surface_registration: None,
            parent_presentation: None,
        }))
    }

    fn retained_scope_parent(&self, node: NodeId, kind: ScopeKind) -> Option<ScopeId> {
        self.scope_tree
            .registrations(node)
            .iter()
            .find_map(|&(other, id)| {
                (other.precedence() > kind.precedence()
                    && self.live_scope_at(node, other).is_some())
                .then_some(id)
            })
            .or_else(|| {
                (kind != ScopeKind::Surface)
                    .then(|| {
                        self.state_parent(node)
                            .and_then(|parent| self.nearest_scope(parent))
                    })
                    .flatten()
            })
    }

    fn live_scope_record(&self, id: ScopeId) -> Option<ScopeRecord> {
        let mut scope = self.scope_tree.get(id)?;
        if self.occupant_epoch(scope.node) != Some(scope.occupant) {
            return None;
        }
        if !scope.kind.is_presentation() {
            scope.logical_parent = self.retained_scope_parent(scope.node, scope.kind);
            scope.surface_root = Some(if scope.kind == ScopeKind::Surface {
                scope.node
            } else {
                self.interaction_root(scope.node)
            });
            scope.mount_scope = self.mount_scope(scope.node);
            scope.active &= self.is_available(scope.node)
                && self.interaction_mount_live(scope.node)
                && (scope.kind != ScopeKind::KeyContext || self.key_context_scope_live(scope.node));
        } else {
            scope.active &= self.layer_presentation_is_live(scope.node);
        }
        Some(scope)
    }

    /// Projects a registration's live state for [`SeatId::PRIMARY`]. Ordinary boundaries follow
    /// retained ancestry. Presentations keep the logical parent and surface recorded at opening.
    pub fn scope_record(&self, id: ScopeId) -> Option<ScopeRecord> {
        self.scope_record_for_seat(id, SeatId::PRIMARY)
    }

    /// Projects a registration's live state for `seat`, applying any per-seat `ActiveStack`
    /// input route policy override set via [`Self::set_active_stack_policy_for_seat`].
    pub fn scope_record_for_seat(&self, id: ScopeId, seat: SeatId) -> Option<ScopeRecord> {
        let mut scope = self.live_scope_record(id)?;
        if scope.kind == ScopeKind::ActiveStack
            && let Some(policy) = self.scope_tree.seat_active_policy(scope.id, seat)
        {
            scope.policy.input_route_policy = policy;
        }
        Some(scope)
    }

    /// Resolves a live boundary without registering ordinary nodes along the route.
    pub fn nearest_scope(&self, node: NodeId) -> Option<ScopeId> {
        if self.scope_tree.is_empty() {
            return None;
        }
        self.surface_ancestors(node).find_map(|node| {
            self.scope_tree
                .registrations(node)
                .iter()
                .find_map(|&(kind, id)| self.live_scope_at(node, kind).map(|_| id))
        })
    }

    pub(crate) fn live_scope_at(&self, node: NodeId, kind: ScopeKind) -> Option<ScopeRecord> {
        let scope = self.scope_tree.at(node, kind)?;
        (scope.active
            && self.occupant_epoch(node) == Some(scope.occupant)
            && (kind != ScopeKind::KeyContext || self.key_context_scope_live(node))
            && (!kind.is_presentation() || self.layer_presentation_is_live(node)))
        .then_some(scope)
    }

    /// Tests a node against all currently applicable modal boundaries.
    pub fn modal_allows(&self, surface: NodeId, node: NodeId) -> bool {
        self.active_modal_for(surface, node)
            .is_none_or(|modal| self.scope_contains(modal.root, node))
    }

    /// Resolves the UI versus engine policy for a target on the given surface.
    pub fn input_route_policy(&self, surface: NodeId, target: NodeId) -> InputRoutePolicy {
        self.input_route_policy_for_seat(surface, SeatId::PRIMARY, target)
    }

    /// Resolves the active input route policy for `seat` at `target`, honoring per-seat
    /// `ActiveStack` overrides set via [`Self::set_active_stack_policy_for_seat`].
    pub fn input_route_policy_for_seat(
        &self,
        surface: NodeId,
        seat: SeatId,
        target: NodeId,
    ) -> InputRoutePolicy {
        if self
            .active_modal_for(surface, target)
            .is_some_and(|modal| self.scope_contains(modal.root, target))
        {
            return InputRoutePolicy::UiOnly;
        }
        let mut next = self.nearest_scope(target);
        // A retained reparent cannot authorize a cycle through an old presentation edge.
        for _ in 0..self.scope_tree.len() {
            let Some(scope) = next.and_then(|id| self.live_scope_record(id)) else {
                break;
            };
            if scope.surface_root != Some(surface) {
                break;
            }
            if scope.active && scope.kind == ScopeKind::ActiveStack {
                return self
                    .scope_tree
                    .seat_active_policy(scope.id, seat)
                    .unwrap_or(scope.policy.input_route_policy);
            }
            next = if scope.kind.is_presentation() {
                // Policy follows the opener's current stack even if that stack was registered
                // after the presentation opened. The opening's logical parent stays pinned.
                self.layer_logical_opener(scope.node)
                    .and_then(|opener| self.nearest_scope(opener.node))
                    .or(scope.logical_parent)
            } else {
                scope.logical_parent
            };
        }
        self.live_scope_at(surface, ScopeKind::ActiveStack).map_or(
            InputRoutePolicy::UiThenEngine,
            |scope| {
                self.scope_tree
                    .seat_active_policy(scope.id, seat)
                    .unwrap_or(scope.policy.input_route_policy)
            },
        )
    }

    pub(crate) fn focused_input_route_policy(
        &self,
        surface: NodeId,
        seat: SeatId,
    ) -> InputRoutePolicy {
        let target = self.focused_for_seat(seat).filter(|&node| {
            self.can_interact_for_seat(surface, seat, node, super::Interaction::Focus)
        });
        let trap = self.focus_trap(surface, seat);
        self.input_route_policy_for_seat(
            surface,
            seat,
            target
                .or(trap)
                .or_else(|| self.seat_scope_target(surface, seat))
                .unwrap_or(surface),
        )
    }

    pub(super) fn overlay_anchor(layer: Layer) -> Option<NodeId> {
        layer.anchor.or(match layer.placement_target {
            Some(PlacementTarget::Anchor(anchor)) => Some(anchor),
            _ => None,
        })
    }

    /// Resolves the one logical opener used for affiliation and the opening credential.
    pub(super) fn resolve_layer_opening(
        &self,
        surface: NodeId,
        mut layer: Layer,
        opener: Option<OccupantId>,
        portal: bool,
    ) -> Result<(Layer, Option<OccupantId>), TreeError> {
        let mount = self.layer_mount_owner(layer);
        let opener_node = opener.map(|opener| opener.node);
        if opener_node.is_some_and(|node| !self.layer_opener_admitted(surface, layer, node, mount))
        {
            return Err(TreeError::InvalidLayer);
        }
        layer.parent_layer =
            self.logical_layer_parent(surface, layer, opener_node, mount, portal)?;
        let opener = match (opener, layer.parent_layer) {
            (None, Some(parent)) => Some(self.occupant_id(parent).ok_or(TreeError::InvalidLayer)?),
            (opener, _) => opener,
        };
        Ok((layer, opener))
    }

    pub(super) fn layer_opener_admitted(
        &self,
        surface: NodeId,
        layer: Layer,
        opener: NodeId,
        mount: Option<NodeId>,
    ) -> bool {
        !self.is_lexically_within(opener, layer.root)
            && (!layer.hide_when_detached && mount.is_none()
                || self.anchor_presents_on(surface, opener))
            && mount.is_none_or(|mount| {
                self.mount_scope(opener) == Some(mount) && self.is_available(opener)
            })
    }

    pub(super) fn layer_parent_admitted(
        &self,
        surface: NodeId,
        root: NodeId,
        parent: NodeId,
        opener: Option<NodeId>,
        mount: Option<NodeId>,
    ) -> bool {
        if self.layer_surface(parent) != Some(surface)
            || !self.layer_presentation_is_live(parent)
            || !self.is_painted(parent)
            || self.is_lexically_within(parent, root)
            || self.surface_ancestors(parent).any(|node| node == root)
            || self
                .logical_layer_ancestors(parent)
                .any(|node| node == root)
        {
            return false;
        }
        self.layer_parent_mount_admitted(parent, opener, mount)
            && opener.is_none_or(|node| self.scope_contains(parent, node))
    }

    pub(super) fn layer_parent_mount_admitted(
        &self,
        parent: NodeId,
        opener: Option<NodeId>,
        mount: Option<NodeId>,
    ) -> bool {
        let parent_mount = self.mount_scope(parent);
        let contains_opening_mount = parent_mount.is_none()
            && opener.is_some()
            && mount.is_some_and(|mount| self.logical_scope_contains(parent, mount));
        self.layer_mount(parent) == parent_mount
            && (parent_mount == mount || contains_opening_mount)
    }

    fn logical_layer_parent(
        &self,
        surface: NodeId,
        layer: Layer,
        opener: Option<NodeId>,
        mount: Option<NodeId>,
        portal: bool,
    ) -> Result<Option<NodeId>, TreeError> {
        let authorized =
            |parent| self.layer_parent_admitted(surface, layer.root, parent, opener, mount);
        if let Some(parent) = layer.parent_layer {
            return authorized(parent)
                .then_some(Some(parent))
                .ok_or(TreeError::InvalidLayer);
        }
        if layer.kind == LayerKind::Persistent && !portal {
            return Ok(None);
        }
        Ok(self
            .surface_ancestors(opener.unwrap_or_else(|| self.parent(layer.root).unwrap_or(surface)))
            .find(|&node| authorized(node)))
    }

    pub(super) fn register_layer_scope(
        &mut self,
        surface: NodeId,
        layer: Layer,
        opener: Option<OccupantId>,
        mount: Option<NodeId>,
        (portal, modal_panel): (bool, Option<NodeId>),
        opening_seat: Option<SeatId>,
    ) -> u64 {
        let node = layer.root;
        let occupant = self.occupants.epoch(node);
        // A parked root can reopen using either presentation kind.
        self.scope_tree.close_presentation(node);
        let surface_scope = self.register_surface_scope(surface);
        let parent_presentation = layer
            .parent_layer
            .and_then(|parent| self.scope_tree.presentation(parent).map(|scope| scope.id));
        let logical_parent =
            self.layer_scope_logical_parent(opener, parent_presentation, mount, surface_scope);
        let opening_generation = next_identity();
        self.scope_tree.register(ScopeRecord {
            id: ScopeId(0),
            node,
            occupant,
            kind: if portal {
                ScopeKind::Portal
            } else {
                ScopeKind::Overlay
            },
            logical_parent,
            logical_opener: opener,
            surface_root: Some(surface),
            mount_scope: mount,
            opening_generation,
            opening_seat,
            scope_extent: if modal_panel.is_some() || mount.is_some() {
                ScopeExtent::LocalPanel
            } else {
                ScopeExtent::SurfaceGlobal
            },
            active: true,
            policy: Self::layer_policy(layer),
            modal_panel,
            surface_registration: surface_scope,
            parent_presentation,
        });
        opening_generation
    }

    fn layer_scope_logical_parent(
        &self,
        opener: Option<OccupantId>,
        parent_presentation: Option<ScopeId>,
        mount: Option<NodeId>,
        surface_scope: Option<ScopeId>,
    ) -> Option<ScopeId> {
        opener
            .and_then(|opener| self.nearest_scope(opener.node))
            .or(parent_presentation)
            .or_else(|| mount.and_then(|node| self.scope_tree.scope_for(node, ScopeKind::Mount)))
            .or(surface_scope)
    }

    pub(super) fn refresh_layer_scope_parent(&mut self, root: NodeId) {
        if let Some(mut scope) = self.scope_tree.presentation(root) {
            scope.logical_parent = self.layer_scope_logical_parent(
                scope.logical_opener,
                scope.parent_presentation,
                scope.mount_scope,
                scope.surface_registration,
            );
            self.scope_tree.update(scope);
        }
    }

    pub(super) fn update_layer_scope(&mut self, layer: Layer) {
        if let Some(mut scope) = self.scope_tree.presentation(layer.root) {
            scope.policy = Self::layer_policy(layer);
            self.scope_tree.update(scope);
        }
    }

    fn layer_policy(layer: Layer) -> ScopePolicy {
        let interactive = !layer.is_passive_menu();
        let traps_tab = interactive && layer.kind.traps_focus();
        ScopePolicy {
            traps_tab,
            dir_nav: if traps_tab {
                NavTrap::all()
            } else {
                NavTrap::empty()
            },
            pointer: traps_tab,
            wheel: layer.occlude || layer.kind == LayerKind::Modal,
            dismiss: [
                DismissReason::Backdrop,
                DismissReason::PointerDownOutside,
                DismissReason::Escape,
                DismissReason::Blur,
                DismissReason::FocusOutside,
                DismissReason::Wheel,
            ]
            .into_iter()
            .any(|reason| layer.allows_dismiss(reason)),
            shortcut: interactive && (layer.block_shortcuts || layer.kind == LayerKind::Modal),
            ..ScopePolicy::default()
        }
    }

    pub(super) fn stored_layer_opener(&self, root: NodeId) -> Option<OccupantId> {
        self.scope_tree.presentation(root)?.logical_opener
    }

    /// Returns the captured logical opener of a live presentation, when it has one.
    pub fn layer_logical_opener(&self, root: NodeId) -> Option<OccupantId> {
        self.stored_layer_opener(root)
            .filter(|opener| opener.is_live_in(self))
    }

    pub(crate) fn layer_opener_is_live(&self, root: NodeId) -> bool {
        self.stored_layer_opener(root)
            .is_none_or(|opener| opener.is_live_in(self))
    }

    pub(super) fn scope_layer_parent(&self, root: NodeId) -> Option<NodeId> {
        let parent = self
            .scope_tree
            .get(self.scope_tree.presentation(root)?.parent_presentation?)?;
        parent.kind.is_presentation().then_some(parent.node)
    }

    pub(crate) fn logical_layer_ancestors(
        &self,
        root: NodeId,
    ) -> impl Iterator<Item = NodeId> + '_ {
        successors(Some(root), |&layer| self.scope_layer_parent(layer))
    }

    pub(crate) fn containing_layer(&self, node: NodeId) -> Option<NodeId> {
        if self.scope_tree.is_empty() {
            return None;
        }
        self.surface_ancestors(node)
            .find(|&node| self.scope_tree.presentation(node).is_some())
    }

    pub(crate) fn routed_layer_scope(
        &self,
        surface: NodeId,
        target: NodeId,
    ) -> Option<ScopeRecord> {
        let scope = self.scope_tree.presentation(self.routed_root(target))?;
        (scope.surface_root == Some(surface) && self.layer_presentation_is_live(scope.node))
            .then_some(scope)
    }

    pub(super) fn layer_presentation_is_live(&self, root: NodeId) -> bool {
        self.scope_tree.presentation(root).is_some_and(|scope| {
            scope.active
                && self.occupant_epoch(root) == Some(scope.occupant)
                && scope.surface_registration.is_some_and(|surface| {
                    self.scope_tree.get(surface).is_some_and(|surface| {
                        self.occupant_epoch(surface.node) == Some(surface.occupant)
                    })
                })
                && !self.pseudo_state(root).contains(PseudoState::EXITING)
                && !self.is_exiting_snapshot(root)
                && self.interaction_mount_live(root)
                && self.portal_is_live(root)
        })
    }

    pub(super) fn layer_interaction_is_live(&self, root: NodeId) -> bool {
        !self.layers().is_placement_hidden(root) && self.layer_presentation_is_live(root)
    }

    /// Returns the opening generation of a live presented layer.
    pub fn layer_open_generation(&self, root: NodeId) -> Option<u64> {
        self.layer_presentation_is_live(root)
            .then(|| {
                self.scope_tree
                    .presentation(root)
                    .map(|scope| scope.opening_generation)
            })
            .flatten()
    }

    pub(crate) fn layer_mount(&self, root: NodeId) -> Option<NodeId> {
        self.scope_tree.presentation(root)?.mount_scope
    }

    pub(crate) fn portal_modal_panel(&self, root: NodeId) -> Option<NodeId> {
        self.scope_tree.presentation(root)?.modal_panel
    }

    pub(crate) fn layer_local_extent(&self, root: NodeId) -> Option<NodeId> {
        let scope = self.scope_tree.presentation(root)?;
        (scope.scope_extent == ScopeExtent::LocalPanel)
            .then(|| scope.modal_panel.or(scope.mount_scope))
            .flatten()
    }

    pub(crate) fn layer_matches_mount(&self, layer: Layer, target: Option<NodeId>) -> bool {
        let Some(scope) = self.scope_tree.presentation(layer.root) else {
            return true;
        };
        scope
            .mount_scope
            .is_none_or(|owner| target.and_then(|node| self.mount_scope(node)) == Some(owner))
            && scope.modal_panel.is_none_or(|panel| {
                target.is_some_and(|node| {
                    self.surface_ancestors(node)
                        .any(|ancestor| ancestor == panel)
                        || self.layer_contains_hit(layer, node)
                })
            })
    }

    pub(crate) fn layer_applies_with_global_scope(&self, surface: NodeId, layer: Layer) -> bool {
        self.layer_local_extent(layer.root).is_none()
            || self
                .active_modal(surface)
                .is_none_or(|global| self.scope_contains(global.root, layer.root))
    }

    pub(crate) fn scope_contains(&self, scope: NodeId, node: NodeId) -> bool {
        self.logical_scope_contains(scope, node)
            || self
                .scope_tree
                .presentation(scope)
                .or_else(|| self.live_scope_at(scope, ScopeKind::FocusScope))
                .is_some_and(|boundary| {
                    boundary.active
                        && self
                            .scope_tree
                            .focus_scope_branches(boundary.id)
                            .iter()
                            .any(|branch| {
                                branch.branch.is_live_in(self)
                                    && self.layer_open_generation(branch.branch.node)
                                        == Some(branch.opening_generation)
                                    && self.logical_scope_contains(branch.branch.node, node)
                            })
                })
    }

    /// Tests the live content branch of an opening, including portaled descendants.
    pub fn opening_contains(&self, opening: super::OpeningId, node: NodeId) -> bool {
        self.opening_id(opening.root().node) == Some(opening)
            && self.scope_contains(opening.root().node, node)
    }

    fn logical_scope_contains(&self, scope: NodeId, node: NodeId) -> bool {
        self.is_within(node, scope)
            || self.containing_layer(node).is_some_and(|child| {
                self.logical_layer_ancestors(child)
                    .take_while(|&parent| {
                        self.layer_presentation_is_live(parent) && self.layer_opener_is_live(parent)
                    })
                    .any(|parent| {
                        parent == scope
                            || self
                                .layer_logical_opener(parent)
                                .is_some_and(|opener| self.is_within(opener.node, scope))
                    })
            })
    }

    pub(crate) fn layer_contains_hit(&self, layer: Layer, hit: NodeId) -> bool {
        self.scope_contains(layer.root, hit)
            || layer.kind == LayerKind::Menu
                && self
                    .layers()
                    .menu_group(self.routed_root(hit))
                    .zip(self.layers().menu_group(layer.root))
                    .is_some_and(|(a, b)| a == b)
                && self.layer_presentation_is_live(self.routed_root(hit))
    }

    pub(crate) fn layer_focus_contains(&self, layer: Layer, node: NodeId) -> bool {
        self.layer_contains_hit(layer, node)
            || self
                .layer_logical_opener(layer.root)
                .is_some_and(|opener| self.is_within(node, opener.node))
            || Self::overlay_anchor(layer).is_some_and(|anchor| self.is_within(node, anchor))
            || self
                .layers()
                .open_layer(layer.root)
                .and_then(|entry| entry.floating)
                .is_some_and(|floating| {
                    matches!(floating.target, PlacementTarget::Anchor(anchor) if self.is_within(node, anchor))
                })
    }

    fn blocking_layer(
        &self,
        surface: NodeId,
        target: Option<NodeId>,
        closing: &[NodeId],
        matches: impl Fn(Layer, ScopePolicy) -> bool,
    ) -> Option<Layer> {
        let candidates = || {
            self.interactive_layers(surface).filter(|layer| {
                !closing.contains(&layer.root)
                    && self
                        .layer_scope_policy(layer.root)
                        .is_some_and(|policy| matches(*layer, policy))
            })
        };
        let global = candidates().rfind(|layer| self.layer_local_extent(layer.root).is_none());
        let target = match target {
            Some(target) => target,
            None => return global,
        };
        candidates()
            .rfind(|layer| {
                self.layer_local_extent(layer.root).is_some()
                    && self.layer_matches_mount(*layer, Some(target))
                    && global.is_none_or(|global| self.scope_contains(global.root, layer.root))
            })
            .or(global)
    }

    pub(crate) fn layer_scope_policy(&self, root: NodeId) -> Option<ScopePolicy> {
        let scope = self.scope_tree.presentation(root)?;
        (scope.active && !self.layers().is_placement_hidden(root)).then_some(scope.policy)
    }

    pub(crate) fn active_modal(&self, surface: NodeId) -> Option<Layer> {
        self.blocking_layer(surface, None, &[], |layer, _| {
            layer.kind == LayerKind::Modal
        })
    }

    /// Returns the modal governing this target, including an enclosing surface-wide modal.
    pub fn active_modal_for(&self, surface: NodeId, target: NodeId) -> Option<Layer> {
        self.blocking_layer(surface, Some(target), &[], |layer, _| {
            layer.kind == LayerKind::Modal
        })
    }

    pub(crate) fn layer_input_scope(&self, surface: NodeId) -> Option<NodeId> {
        self.layer_input_scope_for(surface, None)
    }

    pub(crate) fn layer_input_scope_for(
        &self,
        surface: NodeId,
        target: Option<NodeId>,
    ) -> Option<NodeId> {
        self.blocking_layer(surface, target, &[], |_, policy| {
            policy.traps_tab || policy.shortcut
        })
        .map(|layer| layer.root)
    }

    pub(super) fn keyboard_layer_after_close(
        &self,
        surface: NodeId,
        target: Option<NodeId>,
        closing: &[NodeId],
    ) -> Option<NodeId> {
        let blocking = self.blocking_layer(surface, target, closing, |_, policy| {
            policy.traps_tab || policy.shortcut
        })?;
        Some(
            self.popover_in_scope(surface, target, Some(blocking.root), closing)
                .unwrap_or(blocking.root),
        )
    }

    pub(super) fn top_popover(&self, surface: NodeId, target: Option<NodeId>) -> Option<NodeId> {
        self.popover_in_scope(
            surface,
            target,
            self.layer_input_scope_for(surface, target),
            &[],
        )
    }

    fn popover_in_scope(
        &self,
        surface: NodeId,
        target: Option<NodeId>,
        blocking: Option<NodeId>,
        closing: &[NodeId],
    ) -> Option<NodeId> {
        let scope = self.routed_layer_scope(surface, target?)?;
        let layer = self.layers().layer(scope.node)?;
        (layer.kind.is_popover()
            && !self.layers().is_placement_hidden(scope.node)
            && !scope.policy.shortcut
            && !closing.contains(&scope.node)
            && blocking.is_none_or(|boundary| self.scope_contains(boundary, scope.node)))
        .then_some(scope.node)
    }

    pub(crate) fn global_shortcuts_allowed(&self, surface: NodeId, target: Option<NodeId>) -> bool {
        self.blocking_layer(surface, target, &[], |_, policy| policy.shortcut)
            .is_none()
    }

    pub(super) fn layer_is_blocking(
        &self,
        surface: NodeId,
        root: NodeId,
        starting_exit: bool,
    ) -> bool {
        self.layers()
            .paint_order_in(surface)
            .rfind(|layer| {
                layer.kind.paint_rank() == 0
                    && !self.layers().is_placement_hidden(layer.root)
                    && self.layer_local_extent(layer.root) == self.layer_local_extent(root)
                    && self
                        .scope_tree
                        .presentation(layer.root)
                        .is_some_and(|scope| {
                            (scope.policy.traps_tab || scope.policy.shortcut)
                                && (starting_exit && layer.root == root || scope.active)
                        })
            })
            .is_some_and(|layer| layer.root == root)
    }

    /// Authorizes an opener in its owning tree, including each presented layer on its way
    /// to the surface or the modal that governs it. Native hosts also validate each edge's
    /// presentation and opening generation in their own window chain.
    pub fn popup_opener_is_authorized(&self, surface: NodeId, opener: OccupantId) -> bool {
        self.popup_opener_before(surface, opener, None)
    }

    fn popup_opener_before(
        &self,
        surface: NodeId,
        opener: OccupantId,
        mut later_opening: Option<u64>,
    ) -> bool {
        if !self.is_available(surface) {
            return false;
        }
        let mut current = opener;
        let mut modal = self
            .active_modal_for(surface, opener.node)
            .map(|layer| layer.root);
        loop {
            if !current.is_live_in(self)
                || !self.is_available(current.node)
                || !self.interaction_mount_live(current.node)
                || !self.anchor_presents_on(surface, current.node)
            {
                return false;
            }
            if modal.is_none() {
                modal = self
                    .active_modal_for(surface, current.node)
                    .map(|layer| layer.root);
            }
            let Some(scope) = self.routed_layer_scope(surface, current.node) else {
                return modal.is_none() && self.is_within(current.node, surface);
            };
            if later_opening.is_some_and(|later| scope.opening_generation >= later) {
                return false;
            }
            if modal == Some(scope.node) {
                return true;
            }
            let Some(opener) = scope.logical_opener else {
                return false;
            };
            current = opener;
            later_opening = Some(scope.opening_generation);
        }
    }

    /// Issues a credential for the current authorized opening of a layer on the surface.
    pub fn popup_hop_credential(
        &self,
        surface_root: NodeId,
        layer_root: NodeId,
    ) -> Option<PopupHopCredential> {
        let scope = self.routed_layer_scope(surface_root, layer_root)?;
        let logical_opener = scope.logical_opener?;
        (scope.node == layer_root
            && self.is_available(layer_root)
            && self.modal_allows(surface_root, layer_root)
            && self.popup_opener_before(
                surface_root,
                logical_opener,
                Some(scope.opening_generation),
            ))
        .then_some(PopupHopCredential {
            presented: true,
            tree: self.id(),
            surface_root,
            logical_opener,
            opening_generation: scope.opening_generation,
        })
    }

    /// Validates an in-tree popup hop against the current scope and its authorization chain.
    pub fn validate_popup_hop(&self, credential: PopupHopCredential) -> bool {
        if !credential.presented || credential.tree != self.id() {
            return false;
        }
        self.scope_tree
            .get(ScopeId(credential.opening_generation))
            .is_some_and(|scope| {
                self.popup_hop_credential(credential.surface_root, scope.node) == Some(credential)
            })
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::*;
    use crate::{NodeKind, NodeStyle};

    fn child(tree: &mut UiTree, parent: NodeId) -> NodeId {
        tree.spawn_child(parent, NodeKind::Box, NodeStyle::default())
            .unwrap()
    }

    #[test]
    fn ordinary_nodes_resolve_scopes_without_allocating() {
        let empty = allocation_counter::measure(|| {
            let scopes = ScopeTree::default();
            assert!(scopes.is_empty());
            assert!(scopes.columns.is_none());
        });
        assert_eq!(empty.count_total, 0);

        let mut tree = UiTree::new();
        let surface = tree.spawn(NodeKind::Box, NodeStyle::default());
        let ordinary = std::array::from_fn::<_, 128, _>(|_| child(&mut tree, surface));
        assert!(tree.scope_tree().is_empty());
        let boundary = tree.register_surface_scope(surface).unwrap();
        let lookups = allocation_counter::measure(|| {
            for node in ordinary {
                assert!(tree.scope_tree().registrations(node).is_empty());
                assert_eq!(tree.nearest_scope(node), Some(boundary));
            }
        });
        assert_eq!(lookups.count_total, 0);
        assert_eq!(tree.scope_tree().len(), 1);
    }

    #[test]
    fn scope_generations_follow_boundary_and_occupant_lifetimes() {
        let mut tree = UiTree::new();
        let surface = tree.spawn(NodeKind::Box, NodeStyle::default());
        let branch = child(&mut tree, surface);
        let surface_id = tree.register_surface_scope(surface).unwrap();
        let stack_id = tree
            .set_active_stack_scope(branch, Some(InputRoutePolicy::UiOnly))
            .unwrap();
        assert_eq!(
            tree.scope_record(stack_id).unwrap().logical_parent,
            Some(surface_id)
        );
        assert_eq!(
            tree.set_active_stack_scope(branch, Some(InputRoutePolicy::EngineOnly)),
            Some(stack_id)
        );

        let epoch = tree.retire_occupant(branch).unwrap();
        assert!(tree.scope_record(stack_id).is_none());
        assert_eq!(tree.nearest_scope(branch), Some(surface_id));
        let rebound = tree
            .set_active_stack_scope(branch, Some(InputRoutePolicy::UiThenEngine))
            .unwrap();
        assert_ne!(rebound, stack_id);
        assert!(tree.scope_tree().get(stack_id).is_none());
        assert_eq!(tree.scope_record(rebound).unwrap().occupant, epoch);

        assert!(tree.remove_subtree(branch));
        assert!(tree.scope_tree().get(rebound).is_none());
        assert_eq!(tree.nearest_scope(branch), None);
        assert_eq!(tree.nearest_scope(surface), Some(surface_id));
    }

    #[test]
    fn popup_hops_follow_the_modal_opener_chain_and_each_opening() {
        let mut tree = UiTree::new();
        let surface = tree.spawn(NodeKind::Box, NodeStyle::default());
        let pane = child(&mut tree, surface);
        let lease = Arc::new(());
        tree.set_mount_interaction_limits(pane, Arc::downgrade(&lease), 4, 4)
            .unwrap();

        let underlay_opener = child(&mut tree, pane);
        let sibling = child(&mut tree, pane);
        let sibling_item = child(&mut tree, sibling);
        let popover = |root, opener| {
            Layer::new(root, LayerKind::Popover).with(|layer| layer.anchor = Some(opener))
        };
        tree.open_layer(surface, popover(sibling, underlay_opener))
            .unwrap();
        let sibling_hop = tree.popup_hop_credential(surface, sibling).unwrap();
        assert!(tree.validate_popup_hop(sibling_hop));

        let modal = child(&mut tree, pane);
        let p_opener = child(&mut tree, modal);
        let p = child(&mut tree, pane);
        let q_opener = child(&mut tree, p);
        let q = child(&mut tree, pane);
        tree.open_layer(surface, Layer::new(modal, LayerKind::Modal))
            .unwrap();
        assert!(!tree.validate_popup_hop(sibling_hop));
        assert!(!tree.popup_opener_is_authorized(surface, tree.occupant_id(sibling_item).unwrap()));
        tree.open_layer(surface, popover(p, p_opener)).unwrap();
        tree.open_layer(surface, popover(q, q_opener)).unwrap();
        let p_hop = tree.popup_hop_credential(surface, p).unwrap();
        let q_hop = tree.popup_hop_credential(surface, q).unwrap();
        assert_eq!(p_hop.logical_opener, tree.occupant_id(p_opener).unwrap());
        assert_eq!(q_hop.logical_opener, tree.occupant_id(q_opener).unwrap());
        assert!(tree.validate_popup_hop(p_hop));
        assert!(tree.validate_popup_hop(q_hop));
        assert!(!tree.validate_popup_hop(PopupHopCredential {
            logical_opener: tree.occupant_id(sibling_item).unwrap(),
            ..q_hop
        }));
        assert!(!tree.validate_popup_hop(PopupHopCredential {
            presented: false,
            ..q_hop
        }));

        assert!(tree.close_layer(q));
        tree.open_layer(surface, popover(q, q_opener)).unwrap();
        let reopened = tree.popup_hop_credential(surface, q).unwrap();
        assert_ne!(q_hop.opening_generation, reopened.opening_generation);
        assert_eq!(q_hop.logical_opener, reopened.logical_opener);
        assert!(!tree.validate_popup_hop(q_hop));
        assert!(tree.validate_popup_hop(reopened));

        // Retiring the modal's opener immediately closes the detached popup chain and
        // invalidates every hop credential in it.
        assert_ne!(
            tree.retire_occupant(p_opener),
            Some(p_hop.logical_opener.epoch)
        );
        assert_eq!(tree.layer_open_generation(p), None);
        assert_eq!(tree.layer_open_generation(q), None);
        assert!(!tree.validate_popup_hop(p_hop));
        assert!(!tree.validate_popup_hop(reopened));
    }

    #[test]
    fn moving_the_opener_out_of_a_modal_retires_its_popup_chain() {
        let mut tree = UiTree::new();
        let surface = tree.spawn(NodeKind::Box, NodeStyle::default());
        let modal = child(&mut tree, surface);
        let opener = child(&mut tree, modal);
        let p = child(&mut tree, surface);
        let q = child(&mut tree, surface);
        let item = child(&mut tree, q);
        tree.open_layer(surface, Layer::new(modal, LayerKind::Modal))
            .unwrap();
        for (popup, opener) in [(p, opener), (q, p)] {
            tree.open_layer(
                surface,
                Layer::new(popup, LayerKind::Popover).with(|layer| layer.anchor = Some(opener)),
            )
            .unwrap();
        }
        let hop = tree.popup_hop_credential(surface, q).unwrap();
        assert!(tree.modal_allows(surface, item));

        tree.append_child(surface, opener).unwrap();
        assert!(tree.layers().contains(modal));
        assert!(!tree.layers().contains(p));
        assert!(!tree.layers().contains(q));
        assert!(!tree.modal_allows(surface, item));
        assert!(!tree.validate_popup_hop(hop));
    }
}
