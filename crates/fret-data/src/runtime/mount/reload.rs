//! Cold candidate admission and retained survivor reconciliation.

use std::{
    collections::{BTreeMap, BTreeSet},
    ops::Range,
    sync::Arc,
};

use crate::patch::{AdmittedWindow, VirtualAdmission};
use rustc_hash::FxHashSet;
use smallvec::SmallVec;
use smol_str::SmolStr;

use super::{
    BundleError, BundleMountOptions, DataStore, FretBundle, MountedBundle, NodeId, UiTree, UiValue,
    VirtualAdapterSnapshot, VirtualAdapters, WriteTarget,
    build::{VirtualRow, VirtualWindow, site_identity, virtual_row_identity},
    rom, tree_error,
    virtual_window::{
        AdmittedItems, EditPin, EditPins, ReadingView, WindowGeometry, WindowTracks, admit_window,
        occupant_value,
    },
};

struct ReloadPlan {
    // New-node ordinal to previous-node ordinal.
    previous: Vec<Option<usize>>,
    retiring_roots: Vec<NodeId>,
    retiring_scopes: BTreeSet<NodeId>,
    closing_layers: SmallVec<[NodeId; 4]>,
    exit_removals: Vec<NodeId>,
    closing: Vec<RowExit>,
    reopening: BTreeMap<usize, NodeId>,
    reopened_roots: BTreeSet<NodeId>,
    same_schemas: bool,
    replacement: bool,
    reset: bool,
    reset_sessions: BTreeSet<NodeId>,
    rebind_parts: BTreeSet<NodeId>,
    window_nodes: Option<Vec<usize>>,
}

pub(crate) type RetainedOutput<'a> = dyn Fn(NodeId, &str) -> Option<UiValue> + 'a;

#[derive(Clone, Copy, Default)]
pub(crate) struct BundleReconcile<'a> {
    pub(crate) replacement: bool,
    pub(crate) reset: bool,
    pub(crate) force: bool,
    pub(crate) dormant_children: Option<&'a FxHashSet<u64>>,
    pub(crate) retained_output: Option<&'a RetainedOutput<'a>>,
    pub(crate) defer_admission: bool,
    pub(crate) edit_pins: Option<&'a EditPins>,
    pub(crate) window_only: bool,
    pub(crate) settled_extents: Option<&'a rustc_hash::FxHashMap<u64, [Option<f32>; 2]>>,
}

pub(crate) struct PreparedReload {
    candidate: MountedBundle,
    staging: UiTree,
    plan: ReloadPlan,
    events: Option<super::events::PreparedEvents>,
    #[cfg(feature = "source")]
    anchors: std::sync::Mutex<BTreeMap<NodeId, Arc<std::sync::OnceLock<NodeId>>>>,
}

pub(crate) enum PreparedBundleUpdate {
    Structure(Box<PreparedReload>),
    Presentation(super::presentation_reload::PresentationReload),
    #[cfg(feature = "source")]
    Window(Box<PreparedVirtualUpdate>),
}

#[cfg(feature = "source")]
impl PreparedBundleUpdate {
    pub(crate) fn structure(&self) -> Option<&PreparedReload> {
        match self {
            Self::Structure(plan) => Some(plan),
            Self::Presentation(_) | Self::Window(_) => None,
        }
    }
}

pub(crate) struct PreparedVirtualUpdate {
    adapters: VirtualAdapters,
    id: SmolStr,
    plan: VirtualUpdate,
}

#[cfg(feature = "source")]
impl PreparedReload {
    pub(crate) fn next_dormancy(
        &self,
        decisions: rustc_hash::FxHashMap<u64, bool>,
    ) -> Option<FxHashSet<u64>> {
        let dormant = &self.candidate.dormant_children;
        if decisions.is_empty() && dormant.is_empty() {
            return None;
        }
        let next: FxHashSet<_> = decisions
            .into_iter()
            .filter_map(|(id, dormant)| dormant.then_some(id))
            .collect();
        (&next != dormant).then_some(next)
    }

    pub(crate) fn closing_layers(&self) -> &[NodeId] {
        &self.plan.closing_layers
    }

    pub(crate) fn controller_view<'a>(&'a self, current: &'a MountedBundle) -> BundleCandidate<'a> {
        BundleCandidate {
            prepared: Some(self),
            current,
            tree: &self.staging,
        }
    }

    pub(super) fn candidate(&self) -> &MountedBundle {
        &self.candidate
    }

    pub(super) fn retains_all_nodes(&self, count: usize) -> bool {
        self.plan.previous.len() == count
            && self.plan.previous.iter().all(Option::is_some)
            && self.plan.retiring_roots.is_empty()
            && self.plan.reset_sessions.is_empty()
    }

    pub(crate) fn new_row_parent_overlays(
        &self,
        current: &MountedBundle,
        tree: &UiTree,
        rebind: bool,
    ) -> usize {
        if self.candidate.sandbox.is_some() {
            return 0;
        }
        self.candidate
            .portal_sites
            .iter()
            .filter(|&&index| {
                self.staging
                    .layer_surface(self.candidate.nodes[index].node)
                    .is_some()
                    && (rebind
                        || self.plan.previous[index].is_none_or(|prior| {
                            tree.layer_surface(current.nodes[prior].node).is_none()
                        }))
            })
            .count()
    }
}

#[cfg(feature = "source")]
#[derive(Clone, Copy)]
pub(crate) struct BundleCandidate<'a> {
    prepared: Option<&'a PreparedReload>,
    current: &'a MountedBundle,
    tree: &'a UiTree,
}

#[cfg(feature = "source")]
impl<'a> BundleCandidate<'a> {
    pub(crate) fn retained(current: &'a MountedBundle, tree: &'a UiTree) -> Self {
        Self {
            prepared: None,
            current,
            tree,
        }
    }

    pub(crate) fn is_rebuilt(self) -> bool {
        self.prepared.is_some()
    }

    pub(crate) fn mount(self) -> &'a MountedBundle {
        self.prepared
            .map_or(self.current, |prepared| &prepared.candidate)
    }

    pub(crate) fn tree(self) -> &'a UiTree {
        self.tree
    }

    pub(crate) fn previous(self, staged: NodeId) -> Option<NodeId> {
        let Some(prepared) = self.prepared else {
            return self.current.is_live_node(staged).then_some(staged);
        };
        let index = self.mount().node_index(staged)?;
        prepared.plan.previous[index]
            .map(|prior| self.current.nodes[prior].node)
            .or_else(|| prepared.plan.reopening.get(&index).copied())
    }

    pub(crate) fn staged(self, previous: NodeId) -> Option<NodeId> {
        let old = self.current.node_index(previous)?;
        let Some(prepared) = self.prepared else {
            return self.current.is_live_node(previous).then_some(previous);
        };
        prepared
            .plan
            .previous
            .iter()
            .position(|&prior| prior == Some(old))
            .map(|index| self.mount().nodes[index].node)
    }

    pub(crate) fn identity(self, staged: NodeId) -> Option<u64> {
        let mount = self.mount();
        Some(mount.nodes[mount.node_index(staged)?].identity)
    }

    pub(crate) fn anchor(self, staged: NodeId) -> Arc<std::sync::OnceLock<NodeId>> {
        let Some(prepared) = self.prepared else {
            return Arc::new(std::sync::OnceLock::from(staged));
        };
        Arc::clone(
            prepared
                .anchors
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .entry(staged)
                .or_default(),
        )
    }

    pub(crate) fn property(self, store: &DataStore, staged: NodeId, name: &str) -> Option<UiValue> {
        if self.prepared.is_some() {
            self.mount()
                .candidate_property(Some(self.current), store, staged, name)
                .cloned()
        } else {
            self.current
                .projected_property(self.tree, store, staged, name)
        }
    }
}

#[cfg(feature = "hot-reload")]
impl PreparedReload {
    pub(crate) fn impact(
        &self,
        old: &MountedBundle,
        old_span: impl Fn((u16, u32)) -> Option<crate::SourceSpan>,
        new_span: impl Fn((u16, u32)) -> Option<crate::SourceSpan>,
    ) -> crate::patch::PatchImpactReport {
        use crate::patch::{
            PatchImpactReport, ReloadDecision, ReloadResetReason, ReloadResources, ReloadSurvivor,
        };

        let mut next_by_old = vec![None; old.nodes.len()];
        for (next, &prior) in self.plan.previous.iter().enumerate() {
            if let Some(prior) = prior {
                next_by_old[prior] = Some((next, &self.candidate.nodes[next]));
            }
        }
        let route_reset = ReloadDecision::Reset(ReloadResetReason::RouteChanged);
        let old_events: BTreeSet<_> = old.event_sites.iter().map(|site| site.node).collect();
        let mut survivors: Vec<_> = old
            .nodes
            .iter()
            .zip(next_by_old)
            .enumerate()
            .map(|(index, (node, next))| {
                let instance = &old.instances[node.instance];
                let retained = next.map_or(ReloadDecision::Remove, |_| ReloadDecision::Preserve);
                let decision = if self.plan.reset_sessions.contains(&node.node) {
                    route_reset
                } else {
                    retained
                };
                let event_route = next
                    .filter(|(index_next, next)| {
                        old_events.contains(&index)
                            || self
                                .events
                                .as_ref()
                                .is_some_and(|events| events.has_route(*index_next))
                            || !old.same_writebacks(&self.candidate, node, next)
                    })
                    .map_or(decision, |_| route_reset);
                ReloadSurvivor {
                    previous: node.node,
                    current: next.map(|_| node.node),
                    site: old_span((instance.owner, node.record)).unwrap_or_default(),
                    current_site: next.and_then(|(_, next)| {
                        new_span((self.candidate.instances[next.instance].owner, next.record))
                    }),
                    evidence: old.node_reload_evidence(node),
                    decision,
                    resources: ReloadResources {
                        retained_state: retained,
                        editor: decision,
                        ime: decision,
                        focus: decision,
                        capture: decision,
                        host_children: retained,
                        presence: retained,
                        event_route,
                    },
                }
            })
            .collect();
        survivors.sort_unstable_by_key(|entry| entry.previous);
        PatchImpactReport {
            survivors,
            entering: Vec::new(),
        }
    }
}

#[cfg(feature = "source")]
impl MountedBundle {
    pub(crate) fn set_children_mounted(&mut self, node: NodeId, mounted: bool) -> bool {
        let Some(index) = self.live_node_index(node) else {
            return false;
        };
        let identity = self.nodes[index].identity;
        if mounted {
            self.dormant_children.remove(&identity)
        } else {
            self.dormant_children.insert(identity)
        }
    }
}

#[cfg(feature = "hot-reload")]
impl MountedBundle {
    pub(crate) fn reload_evidence(
        &self,
    ) -> impl Iterator<Item = (NodeId, crate::patch::ReloadEvidence)> {
        self.nodes
            .iter()
            .map(|node| (node.node, self.node_reload_evidence(node)))
    }

    fn node_reload_evidence(&self, node: &super::Retained) -> crate::patch::ReloadEvidence {
        let instance = &self.instances[node.instance];
        let handle = self.rom.owners[&instance.owner]
            .records
            .get(node.record as usize)
            .and_then(|record| self.bundle.string(record.handle));
        crate::patch::ReloadEvidence {
            key: None,
            handle: handle.map(Into::into),
            instance: Some(crate::patch::InstanceId(instance.identity)),
            ordinal: handle.is_none().then_some(node.record as usize),
        }
    }
}

#[derive(Debug)]
pub(super) struct RowExit {
    root: NodeId,
    identity: u64,
    nodes: Vec<(u64, NodeId, bool)>,
    participants: Vec<NodeId>,
    motion: BTreeMap<NodeId, Box<super::motion::Projection>>,
}

impl RowExit {
    fn is_running(&self, tree: &UiTree, store: &DataStore, owner: (super::TreeId, NodeId)) -> bool {
        tree.kind(self.root).is_some()
            && (self
                .participants
                .iter()
                .any(|&node| tree.animation_running(node))
                || self.nodes.iter().any(|&(_, node, _)| {
                    store.bundle_choreography.holds_exit(owner.0, owner.1, node)
                }))
    }
}

#[derive(Default)]
struct VirtualUpdate {
    windows: SmallVec<[WindowUpdate; 1]>,
    writes: Vec<(Range<usize>, u16, UiValue)>,
    orders: BTreeMap<NodeId, rustc_hash::FxHashMap<NodeId, NodeId>>,
    recycled: Vec<RecycledRow>,
}

struct WindowUpdate {
    admitted: Arc<AdmittedWindow>,
    rows: Vec<VirtualRow>,
    geometry: WindowGeometry,
    grid_placements: Option<Vec<super::virtual_window::Placement>>,
    edit_pins: SmallVec<[EditPin; 1]>,
}

struct KeyedRows {
    survivors: Vec<Option<usize>>,
    departing: Vec<usize>,
}

impl KeyedRows {
    fn new(
        window: &VirtualWindow,
        occupants: &[super::virtual_window::Occupant],
        adapter: &str,
        adapters: &VirtualAdapters,
    ) -> Self {
        let mut previous: rustc_hash::FxHashMap<_, _> = window
            .rows
            .iter()
            .enumerate()
            .filter(|(_, row)| adapters.contains_key_lease(adapter, &row.lease))
            .map(|(index, row)| (&row.occupant.key, index))
            .collect();
        let mut retained = vec![false; window.rows.len()];
        let survivors = occupants
            .iter()
            .map(|occupant| {
                let index = previous.remove(&occupant.key)?;
                retained[index] = true;
                Some(index)
            })
            .collect();
        let departing = retained
            .into_iter()
            .enumerate()
            .filter_map(|(index, keep)| (!keep).then_some(index))
            .collect();
        Self {
            survivors,
            departing,
        }
    }
}

struct RecycledRow {
    frame: usize,
    identity: u64,
    nodes: Vec<(usize, u64)>,
    roots: SmallVec<[usize; 1]>,
    #[cfg(feature = "source")]
    key: crate::patch::VirtualItemKey,
}

pub(super) struct PriorState<'a> {
    mount: &'a MountedBundle,
    instances: BTreeMap<u64, Option<usize>>,
    nodes: BTreeMap<u64, Option<usize>>,
    pub(super) retained_output: Option<&'a RetainedOutput<'a>>,
}

pub(super) fn prior_diagnostic_path(
    next: &MountedBundle,
    old: &MountedBundle,
    target: WriteTarget,
) -> Option<crate::PathId> {
    let previous = match target {
        WriteTarget::Extern(path) => return Some(path),
        WriteTarget::State {
            instance: usize::MAX,
            slot,
        } => {
            let owner = next.rom.globals.iter().copied().find(|&owner| {
                next.rom
                    .survivors
                    .iter()
                    .any(|(&(id, ..), &value)| id == owner && value == slot)
            })?;
            let slot = PriorState::new(old).global_slot(next, owner, slot)?;
            WriteTarget::State {
                instance: usize::MAX,
                slot,
            }
        }
        WriteTarget::State { instance, slot } => {
            let (instance, slot) = PriorState::new(old).component_slot(next, instance, slot)?;
            WriteTarget::State { instance, slot }
        }
        WriteTarget::Backing { instance, slot } => {
            let (instance, slot) = PriorState::new(old).backing_slot(next, instance, slot)?;
            WriteTarget::Backing { instance, slot }
        }
    };
    old.diagnostic_target_path(previous)
}

impl<'a> PriorState<'a> {
    pub(super) fn new(mount: &'a MountedBundle) -> Self {
        Self {
            mount,
            instances: unique_indices(mount.instances.iter().map(|instance| instance.identity)),
            nodes: unique_indices(mount.nodes.iter().map(|node| node.identity)),
            retained_output: None,
        }
    }

    pub(super) fn forget_revoked_rows(&mut self, adapters: &VirtualAdapters) {
        for row in self.mount.revoked_virtual_rows(adapters) {
            for index in row.frames.clone() {
                self.instances.remove(&self.mount.instances[index].identity);
            }
            for index in row.nodes.clone() {
                self.nodes.remove(&self.mount.nodes[index].identity);
            }
        }
    }

    fn slot(&self, next: &MountedBundle, owner: u16, slot: u16, old_owner: u16) -> Option<u16> {
        let (&(_, name, ty), _) = next
            .rom
            .survivors
            .iter()
            .find(|&(&(id, ..), &value)| id == owner && value == slot)?;
        let &old_slot = self.mount.rom.survivors.get(&(old_owner, name, ty))?;
        compatible_slot(
            self.mount,
            &next.bundle,
            &next.rom,
            old_owner,
            owner,
            old_slot,
            slot,
        )
        .then_some(old_slot)
    }

    pub(super) fn component_slot(
        &self,
        next: &MountedBundle,
        index: usize,
        slot: u16,
    ) -> Option<(usize, u16)> {
        let instance = &next.instances[index];
        let index = (*self.instances.get(&instance.identity)?)?;
        let previous = &self.mount.instances[index];
        Some((
            index,
            self.slot(next, instance.owner, slot, previous.owner)?,
        ))
    }

    pub(super) fn component_value<'s>(
        &'s self,
        next: &MountedBundle,
        store: &'s DataStore,
        index: usize,
        slot: u16,
    ) -> Option<&'s super::UiValue> {
        let (index, slot) = self.component_slot(next, index, slot)?;
        self.mount
            .event_state(store, index, slot)
            .or_else(|| self.mount.instances[index].values.get(&slot))
    }

    pub(super) fn backing_slot(
        &self,
        next: &MountedBundle,
        index: usize,
        slot: u16,
    ) -> Option<(usize, u16)> {
        let instance = &next.instances[index];
        let prior = (*self.instances.get(&instance.identity)?)?;
        let previous = &self.mount.instances[prior];
        let old_slot = compatible_backing(self.mount, previous.owner, next, instance.owner, slot)?;
        previous.channels.get(&old_slot).filter(|channel| {
            channel.target
                == WriteTarget::Backing {
                    instance: prior,
                    slot: old_slot,
                }
        })?;
        Some((prior, old_slot))
    }

    pub(super) fn backing_value<'s>(
        &'s self,
        next: &MountedBundle,
        store: &'s DataStore,
        index: usize,
        slot: u16,
    ) -> Option<&'s super::UiValue> {
        let (prior, slot) = self.backing_slot(next, index, slot)?;
        self.mount
            .backing_value(store, prior, slot)
            .or_else(|| self.mount.instances[prior].parameters.get(&slot))
    }

    pub(super) fn global_slot(&self, next: &MountedBundle, owner: u16, slot: u16) -> Option<u16> {
        self.mount
            .rom
            .globals
            .iter()
            .find_map(|&old| self.slot(next, owner, slot, old))
    }

    pub(super) fn seed_globals(&self, next: &mut MountedBundle, store: &DataStore) {
        for (&(owner, ..), &slot) in &next.rom.survivors {
            if next.rom.globals.contains(&owner)
                && let Some(value) = self
                    .global_slot(next, owner, slot)
                    .and_then(|slot| self.mount.global_value(store, slot))
            {
                next.globals.insert(slot, value.clone());
            }
        }
    }

    pub(super) fn mount(&self) -> &MountedBundle {
        self.mount
    }

    pub(super) fn node(&self, next: &super::Retained) -> Option<NodeId> {
        let index = (*self.nodes.get(&next.identity)?)?;
        let previous = &self.mount.nodes[index];
        (previous.tag == next.tag && previous.secret == next.secret && previous.visible)
            .then_some(previous.node)
    }
}

impl MountedBundle {
    fn revoked_virtual_rows<'a>(
        &'a self,
        adapters: &'a VirtualAdapters,
    ) -> impl Iterator<Item = &'a VirtualRow> {
        self.virtual_windows
            .iter()
            .filter(move |(adapter, _)| {
                self.virtual_revisions.get(*adapter).copied().flatten()
                    != adapters.get(adapter).map(super::adapter_revision)
            })
            .flat_map(move |(adapter, windows)| {
                windows
                    .iter()
                    .flat_map(|window| &window.rows)
                    .filter(move |row| !adapters.contains_key_lease(adapter, &row.lease))
            })
    }

    /// Admits and publishes a new snapshot for a declared virtual adapter.
    /// The current window remains live on rejection. Rows whose provider generation
    /// and item key are unchanged keep their retained identities.
    pub fn set_virtual_adapter(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
        id: &str,
        snapshot: impl Into<VirtualAdapterSnapshot>,
    ) -> Result<(), BundleError> {
        self.check_owner(tree, store)?;
        if !self.virtual_revisions.contains_key(id) {
            return Err(super::mount_error("E410", "unknown virtual adapter"));
        }
        let mut adapters = self.virtual_adapters.clone();
        adapters
            .insert(id, snapshot)
            .map_err(BundleError::VirtualAdapter)?;
        if let Some((id, plan)) =
            self.plan_virtual_update(tree, store, &adapters, self.environment)?
        {
            let result = tree.defer_observer_invalidations(|tree| {
                self.publish_virtual_update(
                    tree,
                    store,
                    PreparedVirtualUpdate { adapters, id, plan },
                )
            });
            tree.flush_observer_invalidations();
            return result;
        }
        if let Some(prepared) = self.prepare_structure(
            tree,
            store,
            Some(&adapters),
            self.environment,
            BundleReconcile::default(),
        )? {
            self.publish_reconciliation(*prepared, tree, store)?;
        }
        Ok(())
    }

    #[cfg(feature = "source")]
    pub(crate) fn prepare_bundle_structure(
        &self,
        tree: &mut UiTree,
        store: &mut DataStore,
        adapters: Option<&VirtualAdapters>,
        environment: Option<crate::SurfaceEnvironment>,
        reconcile: BundleReconcile<'_>,
    ) -> Result<Option<PreparedBundleUpdate>, BundleError> {
        if !reconcile.reset
            && !reconcile.force
            && let Some(adapters) = adapters
            && let Some((id, plan)) =
                self.plan_virtual_update(tree, store, adapters, environment)?
        {
            return Ok(Some(PreparedBundleUpdate::Window(Box::new(
                PreparedVirtualUpdate {
                    adapters: adapters.clone(),
                    id,
                    plan,
                },
            ))));
        }
        self.prepare_structure(tree, store, adapters, environment, reconcile)
            .map(|plan| plan.map(PreparedBundleUpdate::Structure))
    }

    fn plan_virtual_update(
        &self,
        tree: &mut UiTree,
        store: &DataStore,
        adapters: &VirtualAdapters,
        environment: Option<crate::SurfaceEnvironment>,
    ) -> Result<Option<(SmolStr, VirtualUpdate)>, BundleError> {
        let mut changed = self.virtual_revisions.iter().filter_map(|(id, &old)| {
            let next = adapters.get(id);
            (next.map(super::adapter_revision) != old).then_some((id, old, next))
        });
        let Some((id, Some(_), Some(_))) = changed.next() else {
            return Ok(None);
        };
        if changed.next().is_some()
            || !self.structure_dependencies_current(tree, store, environment)
        {
            return Ok(None);
        }
        let mut edit_pins = EditPins::default();
        self.capture_edit_pins(tree, id, adapters, &mut edit_pins)?;
        self.prepare_virtual_update(tree, id, adapters, &edit_pins)
            .map(|plan| plan.map(|plan| (id.clone(), plan)))
    }

    fn prepare_virtual_update(
        &self,
        tree: &UiTree,
        id: &str,
        adapters: &VirtualAdapters,
        edit_pins: &EditPins,
    ) -> Result<Option<VirtualUpdate>, BundleError> {
        let mut plan = VirtualUpdate::default();
        let Some(windows) = self.virtual_windows.get(id) else {
            return Ok(Some(plan));
        };
        let old = self.virtual_adapters.get(id).ok_or(rom::INVALID)?;
        let next = adapters.get(id).ok_or(rom::INVALID)?;
        let mut admission = VirtualAdmission::default();
        for window in windows {
            let AdmittedItems {
                admitted,
                occupants,
                pins: edit_pins,
                grid_placements,
            } = admit_window(
                &mut admission,
                id,
                next,
                window.budget,
                edit_pins.get(&window.identity).cloned().unwrap_or_default(),
            )?;
            if occupants.len() as u64 > window.max_items {
                return Err(super::mount_error(
                    "W603",
                    "loop exceeds its @bounded maximum",
                ));
            }
            let delta = KeyedRows::new(window, &occupants, id, adapters);
            let mut vacant = delta.departing.iter().copied();
            let mut order = SmallVec::<[usize; 32]>::new();
            let mut rows = Vec::with_capacity(occupants.len());
            for (occupant, prior) in occupants.into_iter().zip(delta.survivors) {
                let item = occupant_value(next, &edit_pins, &occupant)?;
                let (prior, recycling) = match prior {
                    Some(prior) => (prior, false),
                    None => {
                        let Some(slot) = vacant.next() else {
                            return Ok(None);
                        };
                        (slot, true)
                    }
                };
                order.push(prior);
                let row = &window.rows[prior];
                if recycling {
                    let Some(recycled) = self.prepare_row_recycling(
                        tree,
                        id,
                        next.generation(),
                        &occupant.key,
                        window,
                        row,
                    )?
                    else {
                        return Ok(None);
                    };
                    plan.recycled.push(recycled);
                }
                let slots = self.instances[row.frames.start]
                    .loop_inputs
                    .ok_or(rom::INVALID)?;
                let mut changes = SmallVec::<[(u16, UiValue); 2]>::new();
                let old_item = occupant_value(old, &window.edit_pins, &row.occupant).ok();
                if recycling || old_item != Some(item) {
                    self.check_virtual_item(window.item_ty, item)?;
                }
                if let Some(slot) = slots.item
                    && (recycling || occupant != row.occupant || old_item != Some(item))
                {
                    changes.push((slot, occupant.project_value(item, window.budget)?));
                }
                if (occupant.row, occupant.column) != (row.occupant.row, row.occupant.column)
                    && let Some(slot) = slots.index
                {
                    changes.push((slot, occupant.index()?));
                }
                if !changes.is_empty() && self.row_requires_readmission(row) {
                    return Ok(None);
                }
                plan.writes.extend(
                    changes
                        .into_iter()
                        .map(|(slot, value)| (row.frames.clone(), slot, value)),
                );
                rows.push(VirtualRow {
                    lease: if recycling {
                        adapters
                            .lease_admitted_key(id, occupant.key.clone())
                            .ok_or(rom::INVALID)?
                    } else {
                        row.lease.clone()
                    },
                    occupant,
                    ..row.clone()
                });
            }
            if vacant.next().is_some() {
                return Ok(None);
            }
            if !order.iter().copied().eq(0..order.len()) {
                let roots = |row: &VirtualRow| {
                    row.nodes
                        .clone()
                        .map(|index| &self.nodes[index])
                        .filter(|node| node.parent == window.parent)
                        .map(|node| node.node)
                };
                let parent = window
                    .parent
                    .map_or(self.root, |index| self.nodes[index].node);
                let replacements = plan.orders.entry(parent).or_default();
                for (old, next) in window
                    .rows
                    .iter()
                    .flat_map(roots)
                    .zip(rows.iter().flat_map(roots))
                {
                    if tree.parent(old) != Some(parent) || replacements.insert(old, next).is_some()
                    {
                        return Ok(None);
                    }
                }
            }
            let mut geometry = WindowGeometry::default();
            if let Some(parent) = window.parent {
                let parent = self.nodes[parent].node;
                geometry.restore_from(
                    window,
                    old,
                    WindowTracks {
                        snapshot: next,
                        admitted: &admitted,
                        budget: window.budget,
                    },
                    ReadingView {
                        scroll: tree.scroll_offset(parent),
                        axes: window.scroll_axes(&self.nodes, tree),
                        layout: tree.surface_geometry_revision(parent),
                    },
                )?;
            }
            plan.windows.push(WindowUpdate {
                admitted,
                rows,
                geometry,
                grid_placements,
                edit_pins,
            });
        }
        Ok(Some(plan))
    }

    fn prepare_row_recycling(
        &self,
        tree: &UiTree,
        adapter: &str,
        generation: u64,
        key: &crate::patch::VirtualItemKey,
        window: &VirtualWindow,
        row: &VirtualRow,
    ) -> Result<Option<RecycledRow>, BundleError> {
        let Some(identity) = virtual_row_identity(window.identity, adapter, generation, key) else {
            return Err(rom::INVALID.into());
        };
        // Component lifetimes and shared projections require structural admission.
        // A single-frame row can renew its local routes after retiring its occupant.
        let frame = row.frames.start;
        if row.frames.len() != 1
            || row.nodes.is_empty()
            || self.sandbox.is_some()
            || self.structural_virtual_rows.contains(&frame)
            || !self.mods.is_empty()
            || self.port_schedule.has_native_outputs()
        {
            return Ok(None);
        }
        let instance = &self.instances[frame];
        let owner = &self.rom.owners[&instance.owner];
        let mut nodes = Vec::with_capacity(row.nodes.len());
        let mut roots = SmallVec::new();
        let owned: BTreeSet<_> = self.nodes[row.nodes.clone()]
            .iter()
            .map(|node| node.node)
            .collect();
        for index in row.nodes.clone() {
            let node = &self.nodes[index];
            let site = node.record as usize;
            if node.instance != frame
                || node.host_container
                    && (node.host_slot.is_some()
                        || !crate::schema::registered_tag(&self.tags, &node.tag)
                            .is_some_and(crate::patch::TagSpec::is_part_boundary))
                || !node.writebacks.is_empty()
                || node.motion.is_some()
                || node.portal_host
                || node.theme_scope.is_some()
                || node.secret
                || tree.text_edit(node.node).is_some()
                    && !matches!(tree.kind(node.node), Some(fret_core::NodeKind::Text(_)))
                || tree.is_exiting_subtree(node.node)
                || node.props.iter().any(|prop| prop.directive.is_some())
                || tree.parent(node.node)
                    != Some(
                        node.parent
                            .map_or(self.root, |index| self.nodes[index].node),
                    )
                || tree
                    .children(node.node)
                    .iter()
                    .any(|child| !owned.contains(child))
                || node.identity != site_identity(&self.bundle, instance.identity, owner, site)?
            {
                return Ok(None);
            }
            nodes.push((index, site_identity(&self.bundle, identity, owner, site)?));
            if node.parent == window.parent {
                roots.push(index);
            }
        }
        Ok(Some(RecycledRow {
            frame,
            identity,
            nodes,
            roots,
            #[cfg(feature = "source")]
            key: key.clone(),
        }))
    }

    fn row_requires_readmission(&self, row: &VirtualRow) -> bool {
        // Only a row whose input controls its topology needs ROM admission. Component
        // parameters, event reads, motion, controls and drafts all use ordinary value edges.
        self.sandbox.is_some()
            || self
                .structural_virtual_rows
                .range(row.frames.clone())
                .next()
                .is_some()
    }

    pub(crate) fn publish_virtual_update(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
        PreparedVirtualUpdate { adapters, id, plan }: PreparedVirtualUpdate,
    ) -> Result<(), BundleError> {
        let next = adapters.get(&id).ok_or(rom::INVALID)?;
        self.reap_row_exits(tree, store);
        let mut orders = SmallVec::<[_; 1]>::new();
        for (parent, replacements) in plan.orders {
            let before = tree.children(parent);
            if before
                .iter()
                .filter(|node| replacements.contains_key(node))
                .count()
                != replacements.len()
            {
                return Err(rom::INVALID.into());
            }
            let after = before
                .iter()
                .map(|node| replacements.get(node).unwrap_or(node))
                .copied()
                .collect::<SmallVec<[_; 32]>>();
            orders.push((parent, SmallVec::<[_; 32]>::from_slice(before), after));
        }
        for (index, (parent, _, order)) in orders.iter().enumerate() {
            if let Err(error) = tree.reorder_children(*parent, order) {
                for (parent, before, _) in orders[..index].iter().rev() {
                    tree.reorder_children(*parent, before).map_err(tree_error)?;
                }
                return Err(tree_error(error));
            }
        }
        let mut undo = Vec::new();
        for (frames, slot, value) in plan.writes {
            for frame in frames {
                if let Some(parameter) = self.instances[frame].parameters.get_mut(&slot) {
                    undo.push((frame, slot, std::mem::replace(parameter, value.clone())));
                    if let Some(dirty) = &mut self.invalidation {
                        dirty.parameter_changed(frame, slot);
                    }
                    self.refresh_event_value(Some(frame), fret_loader::OP_LOAD_PARAM, slot);
                }
            }
        }
        let mut undo_text_hashes = Vec::new();
        for &(index, _) in plan.recycled.iter().flat_map(|row| &row.nodes) {
            if let Some(hash) = self.nodes[index].projected_text_hash.take() {
                undo_text_hashes.push((index, hash));
            }
        }
        let mut editors = Vec::new();
        let projected = self.flush_admitted(tree, store, None).and_then(|()| {
            let mut scratch = fret_core::runtime::FrameScratchBytes::default();
            for &(index, _) in plan.recycled.iter().flat_map(|row| &row.nodes) {
                let node = self.nodes[index].node;
                if tree.text_edit(node).is_some() {
                    editors.push((
                        node,
                        self.recycled_editor_text(index, tree, store, &mut scratch)?,
                    ));
                }
            }
            Ok(())
        });
        if let Err(error) = projected {
            for (index, hash) in undo_text_hashes {
                self.nodes[index].projected_text_hash = Some(hash);
            }
            for (frame, slot, value) in undo.into_iter().rev() {
                self.instances[frame].parameters.insert(slot, value);
            }
            for (parent, before, _) in orders.into_iter().rev() {
                tree.reorder_children(parent, &before).map_err(tree_error)?;
            }
            let _ = self.refresh(tree, store);
            return Err(error);
        }
        tree.reset_interactive_subtrees(
            plan.recycled
                .iter()
                .flat_map(|row| row.roots.iter().map(|&index| self.nodes[index].node)),
        );
        for row in plan.recycled {
            self.instances[row.frame].identity = row.identity;
            for index in row.roots {
                let root = self.nodes[index].node;
                tree.retire_occupant(root).ok_or(rom::INVALID)?;
                #[cfg(feature = "source")]
                if let Some(metadata) = self.virtual_row_roots.get_mut(&index) {
                    metadata.generation = next.generation();
                    metadata.key = row.key.clone();
                }
            }
            for (index, identity) in row.nodes {
                self.nodes[index].identity = identity;
                self.reset_sessions.insert(self.nodes[index].node);
                self.renew_row_events(tree, store, &self.nodes[index]);
            }
        }
        for (node, text) in editors {
            tree.set_text_authoritative(node, text)
                .map_err(tree_error)?;
        }
        for (window, update) in self
            .virtual_windows
            .get_mut(&id)
            .into_iter()
            .flatten()
            .zip(plan.windows)
        {
            window.geometry = update.geometry;
            window.admitted = update.admitted;
            window.rows = update.rows;
            window.edit_pins = update.edit_pins;
            window.grid_placements = update.grid_placements;
        }
        self.virtual_revisions
            .insert(id, Some(super::adapter_revision(next)));
        self.virtual_adapters = adapters;
        if self.refresh_virtual_geometry(tree, store)? {
            self.refresh_dirty(tree, store)?;
        }
        Ok(())
    }

    pub(super) fn reap_row_exits(&mut self, tree: &mut UiTree, store: &mut DataStore) {
        let owner = (self.tree, self.root);
        let mut retired = Vec::new();
        self.row_exits.retain(|exit| {
            if exit.is_running(tree, store, owner) {
                true
            } else {
                retired.extend(exit.nodes.iter().map(|&(_, id, _)| id));
                retire_subtree(tree, store, exit.root);
                false
            }
        });
        for id in retired {
            self.portal_bindings.remove(&id);
        }
    }

    pub(super) fn reap_exit_removals(&mut self, tree: &mut UiTree, store: &mut DataStore) {
        self.exit_removals.retain(|&node| {
            if tree.is_exiting_snapshot(node) {
                true
            } else {
                retire_subtree(tree, store, node);
                false
            }
        });
    }

    pub(crate) fn prepare_structure(
        &self,
        tree: &mut UiTree,
        store: &mut DataStore,
        adapters: Option<&VirtualAdapters>,
        environment: Option<crate::SurfaceEnvironment>,
        reconcile: BundleReconcile<'_>,
    ) -> Result<Option<Box<PreparedReload>>, BundleError> {
        let adapters = adapters.unwrap_or(&self.virtual_adapters);
        if !reconcile.reset
            && !reconcile.force
            && self.structure_is_current(tree, store, adapters, environment)
        {
            return Ok(None);
        }
        let fields: Vec<_> = self
            .record_fields
            .iter()
            .map(|(&ty, fields)| {
                (
                    ty,
                    fields
                        .iter()
                        .map(|field| field.as_str())
                        .collect::<Vec<_>>(),
                )
            })
            .collect();
        let options = BundleMountOptions {
            extern_paths: &self
                .bus
                .externs
                .values()
                .map(|entry| entry.path)
                .collect::<Vec<_>>(),
            actions: &self
                .bus
                .action_keys
                .keys()
                .map(|name| name.as_str())
                .collect::<Vec<_>>(),
            tags: &self.tags,
            parameters: &self
                .entry
                .parameters
                .iter()
                .map(|(name, value)| (name.as_str(), value.clone()))
                .collect::<Vec<_>>(),
            record_fields: &fields
                .iter()
                .map(|(ty, fields)| (*ty, fields.as_slice()))
                .collect::<Vec<_>>(),
            package: self.entry.package_name.as_deref(),
            schema_names: &self
                .entry
                .schema_names
                .iter()
                .map(|name| name.as_str())
                .collect::<Vec<_>>(),
            environment: environment.or(self.environment),
            input_roles: &self.input_roles,
            presentation_seat: self.presentation_seat,
            virtual_adapters: Some(adapters),
            textures: &self
                .textures
                .iter()
                .map(|(&digest, &texture)| (digest, texture))
                .collect::<Vec<_>>(),
            icons: &self
                .icons
                .iter()
                .map(|(&digest, icon)| (digest, icon.clone()))
                .collect::<Vec<_>>(),
            cursors: &self
                .cursors
                .iter()
                .map(|(&digest, &cursor)| (digest, cursor))
                .collect::<Vec<_>>(),
            materials: &self
                .bus
                .material_bindings
                .values()
                .cloned()
                .collect::<Vec<_>>(),
            profile: self.profile,
            inherited_row_themes: &self.inherited_row_themes,
            sandbox: self.sandbox.as_ref().map(|sandbox| sandbox.policy.as_ref()),
            namespace: self.sandbox.as_ref().map(|sandbox| &sandbox.namespace),
            capture_properties: self.capture_properties,
            ..Default::default()
        };
        let window_only = !reconcile.force
            && !reconcile.reset
            && self.mods.is_empty()
            && self.sandbox.is_none()
            && !self.port_schedule.has_native_outputs()
            && environment.or(self.environment) == self.environment
            && self.structure_dependencies_current(tree, store, environment)
            && self.invalidation.as_ref().is_some_and(|dirty| {
                !dirty.paths_changed() && !dirty.environment_changed(self, tree, store)
            })
            && (self.edit_pins_expired(tree)
                || self.virtual_revisions.iter().any(|(id, &revision)| {
                    adapters.get(id).map(super::adapter_revision) != revision
                }));
        self.prepare_reconciliation(
            &self.bundle,
            &self.entry.name,
            (tree, store),
            options,
            BundleReconcile {
                window_only,
                ..reconcile
            },
        )
        .map(Some)
    }

    pub(super) fn structure_is_current(
        &self,
        tree: &mut UiTree,
        store: &DataStore,
        adapters: &VirtualAdapters,
        environment: Option<crate::SurfaceEnvironment>,
    ) -> bool {
        self.structure_dependencies_current(tree, store, environment)
            && self.virtual_revisions.iter().all(|(adapter, &revision)| {
                adapters.get(adapter).map(super::adapter_revision) == revision
            })
            && !self.edit_pins_expired(tree)
    }

    fn structure_dependencies_current(
        &self,
        tree: &mut UiTree,
        store: &DataStore,
        environment: Option<crate::SurfaceEnvironment>,
    ) -> bool {
        let environment = environment.or(self.environment);
        let direction = store
            .locale_direction()
            .unwrap_or_else(|| tree.root_direction());
        let same_view =
            self.structure_environment == environment && self.structure_direction == direction;
        (!self.has_structural_loops
            || same_view
                && self
                    .loop_revisions
                    .iter()
                    .all(|(&path, &revision)| store.revision(path) == revision))
            && (self.branches.is_empty()
                || match &self.invalidation {
                    Some(dirty) => dirty.branches_match(self, store, tree, environment),
                    None => self.branch_probe.matches(self, store, tree, environment),
                })
            && self
                .invalidation
                .as_ref()
                .is_none_or(|dirty| !dirty.has_missing_visible(self, tree, store))
    }

    /// Admits a replacement App image before reconciling its retained nodes.
    /// Compatible state slots and node identities survive the reload, and active
    /// Mods are re-admitted in their original order against the replacement.
    pub fn reload(
        &mut self,
        bundle: &FretBundle,
        entry: &str,
        tree: &mut UiTree,
        store: &mut DataStore,
        options: BundleMountOptions<'_>,
    ) -> Result<(), BundleError> {
        let prepared = self.prepare_replacement(
            bundle,
            entry,
            tree,
            store,
            options,
            BundleReconcile::default(),
        )?;
        match prepared {
            PreparedBundleUpdate::Structure(prepared) => {
                self.publish_reconciliation(*prepared, tree, store)
            }
            PreparedBundleUpdate::Presentation(prepared) => {
                let result = tree.defer_observer_invalidations(|tree| {
                    self.publish_presentation_reload(prepared, tree, store)
                });
                tree.flush_observer_invalidations();
                result
            }
            #[cfg(feature = "source")]
            PreparedBundleUpdate::Window(_) => Err(rom::INVALID.into()),
        }
    }

    pub(crate) fn prepare_replacement(
        &self,
        bundle: &FretBundle,
        entry: &str,
        tree: &mut UiTree,
        store: &mut DataStore,
        options: BundleMountOptions<'_>,
        reconcile: BundleReconcile<'_>,
    ) -> Result<PreparedBundleUpdate, BundleError> {
        self.check_owner(tree, store)?;
        bundle.check_app_header(options)?;
        if !reconcile.force
            && let Some(prepared) =
                self.prepare_presentation_reload(bundle, entry, tree, store, options)
        {
            return Ok(PreparedBundleUpdate::Presentation(prepared));
        }
        self.prepare_reconciliation(
            bundle,
            entry,
            (tree, store),
            options,
            BundleReconcile {
                replacement: true,
                ..reconcile
            },
        )
        .map(PreparedBundleUpdate::Structure)
    }

    pub(super) fn prepare_reconciliation(
        &self,
        bundle: &FretBundle,
        entry: &str,
        (tree, store): (&mut UiTree, &mut DataStore),
        options: BundleMountOptions<'_>,
        reconcile: BundleReconcile<'_>,
    ) -> Result<Box<PreparedReload>, BundleError> {
        self.check_owner(tree, store)?;
        bundle.check_app_header(options)?;
        let checkpoint = store.action_interner().checkpoint();
        let prepared = self
            .prepare_reload(bundle, entry, store, options, tree, reconcile)
            .and_then(|(candidate, staging)| {
                let plan = self.plan_reload(&candidate, &staging, tree, store, reconcile)?;
                let mut prepared = Box::new(PreparedReload {
                    candidate,
                    staging,
                    plan,
                    events: None,
                    #[cfg(feature = "source")]
                    anchors: Default::default(),
                });
                if !reconcile.defer_admission {
                    self.admit_reconciliation(tree, store, &mut prepared)?;
                }
                Ok(prepared)
            });
        if prepared.is_err() {
            store.action_interner_mut().rollback(checkpoint);
        }
        prepared
    }

    pub(crate) fn admit_reconciliation(
        &self,
        tree: &UiTree,
        store: &mut DataStore,
        prepared: &mut PreparedReload,
    ) -> Result<(), BundleError> {
        let PreparedReload {
            candidate,
            plan,
            events,
            ..
        } = prepared;
        candidate.check_sandbox_expansion()?;
        candidate.sandbox_gpu = candidate.preflight_sandbox_gpu()?;
        candidate.check_sandbox_scope(tree, self.root)?;
        *events = candidate.prepare_events(tree, store)?;
        candidate.sandbox_surface = self.sandbox_surface;
        if candidate.sandbox.is_some() {
            let retained = if !plan.closing.is_empty()
                || !plan.closing_layers.is_empty()
                || !plan.exit_removals.is_empty()
            {
                self.sandbox_gpu_budget()
            } else if self.row_exits.iter().any(|exit| {
                !plan.reopened_roots.contains(&exit.root)
                    && !plan.retiring_roots.contains(&exit.root)
                    && exit.is_running(tree, store, (self.tree, self.root))
            }) || self.has_portal_exit(tree)
                || !self.exit_removals.is_empty()
                || !self.frozen_bindings.is_empty()
            {
                self.sandbox_retained_gpu
            } else {
                Default::default()
            };
            candidate.prepare_sandbox_gpu(
                Some(self),
                tree,
                store,
                self.sandbox_presentation_surface(tree),
                retained,
            )?;
        }
        Ok(())
    }

    pub(super) fn publish_reconciliation(
        &mut self,
        prepared: PreparedReload,
        tree: &mut UiTree,
        store: &mut DataStore,
    ) -> Result<(), BundleError> {
        self.commit_reload(prepared, tree, store)
    }

    fn prepare_reload(
        &self,
        bundle: &FretBundle,
        entry: &str,
        store: &mut DataStore,
        mut options: BundleMountOptions<'_>,
        tree: &UiTree,
        reconcile: BundleReconcile<'_>,
    ) -> Result<(Self, UiTree), BundleError> {
        options.parent = None;
        let adapters = options.virtual_adapters.cloned().unwrap_or_default();
        let mut edit_pins = EditPins::default();
        if !reconcile.reset {
            for (adapter, windows) in &self.virtual_windows {
                if self.virtual_revisions.get(adapter).copied().flatten()
                    != adapters.get(adapter).map(super::adapter_revision)
                {
                    self.capture_edit_pins(tree, adapter, &adapters, &mut edit_pins)?;
                } else {
                    for window in windows.iter().filter(|window| !window.edit_pins.is_empty()) {
                        let pins: SmallVec<_> = window
                            .edit_pins
                            .iter()
                            .filter(|pin| pin.active(tree))
                            .cloned()
                            .collect();
                        if !pins.is_empty() {
                            edit_pins.insert(window.identity, pins);
                        }
                    }
                }
            }
        }
        let settled_extents = self.queries.snapshot(&self.nodes, tree);
        let reconcile = BundleReconcile {
            edit_pins: Some(&edit_pins),
            settled_extents: Some(&settled_extents),
            ..reconcile
        };
        let options = BundleMountOptions {
            virtual_adapters: Some(&adapters),
            ..options
        };
        let mut staging = UiTree::new();
        staging.set_reduced_motion(tree.reduced_motion());
        store.sync_tree_language(&mut staging);
        let root_direction = tree.root_direction();
        let surface_direction = super::style::layout_direction(tree, self.root);
        let direction = if surface_direction != root_direction {
            surface_direction
        } else {
            store.locale_direction().unwrap_or(root_direction)
        };
        let locale = staging
            .root_locale()
            .map(SmolStr::new)
            .or_else(|| tree.root_locale().map(SmolStr::new));
        staging.set_root_language(direction, locale);
        let mut candidate =
            bundle.mount_candidate(entry, &mut staging, store, options, Some((self, reconcile)))?;
        candidate.virtual_placements.clear();
        candidate.virtual_scrolls.clear();
        for (adapter, windows) in &mut candidate.virtual_windows {
            let next = candidate
                .virtual_adapters
                .get(adapter)
                .ok_or(rom::INVALID)?;
            for window in windows {
                window.geometry = WindowGeometry::default();
                if let Some((prior, old)) = self
                    .virtual_windows
                    .get(adapter)
                    .and_then(|windows| {
                        windows
                            .iter()
                            .find(|prior| prior.identity == window.identity)
                    })
                    .zip(self.virtual_adapters.get(adapter))
                    && let Some(parent) = prior.parent
                {
                    let parent = self.nodes[parent].node;
                    window.geometry.restore_from(
                        prior,
                        old,
                        WindowTracks {
                            snapshot: next,
                            admitted: &window.admitted,
                            budget: window.budget,
                        },
                        ReadingView {
                            scroll: tree.scroll_offset(parent),
                            axes: prior.scroll_axes(&self.nodes, tree),
                            layout: tree.surface_geometry_revision(parent),
                        },
                    )?;
                }
            }
        }
        for (&seat, &generation) in &self.seat_generations {
            if let Some(next) = candidate.seat_generations.get_mut(&seat) {
                *next = generation;
            }
        }
        let mut prior_ids = Vec::new();
        for layer in &self.mods {
            if !layer.active
                || tree.mod_runtime_state(layer.id) != Some(super::ModRuntimeState::Active)
            {
                continue;
            }
            if let Ok(admission) = candidate.mount_mod(&layer.archive, &mut staging, store)
                && let Some(id) = admission.id
            {
                prior_ids.push((id, layer.id));
            }
        }
        candidate.refresh(&mut staging, store)?;
        candidate.link_choreography(&mut staging, store)?;
        for (role, seat) in &candidate.input_roles {
            let generation = self
                .input_roles
                .iter()
                .any(|(prior_role, prior_seat)| (prior_role, prior_seat) == (role, seat))
                .then(|| self.role_generations.get(role).copied())
                .flatten();
            if let Some(next) = candidate.role_generations.get_mut(role) {
                *next = generation.unwrap_or_else(|| tree.input_seat_generation(*seat));
            }
        }
        candidate.presentation_seat_generation =
            if candidate.presentation_seat == self.presentation_seat {
                self.presentation_seat_generation
            } else {
                tree.input_seat_generation(candidate.presentation_seat)
            };
        for (layer, (staged, prior)) in candidate.mods.iter_mut().zip(prior_ids) {
            if layer.id != staged {
                return Err(rom::INVALID.into());
            }
            layer.id = prior;
        }
        Ok((candidate, staging))
    }

    fn plan_reload(
        &self,
        candidate: &Self,
        staging: &UiTree,
        tree: &mut UiTree,
        store: &DataStore,
        BundleReconcile {
            replacement,
            reset,
            window_only,
            ..
        }: BundleReconcile<'_>,
    ) -> Result<ReloadPlan, BundleError> {
        let mut reset_sessions = BTreeSet::new();
        let mut rebind_parts = BTreeSet::new();
        let mut old_indices = unique_indices(self.nodes.iter().map(|node| node.identity));
        for row in self.revoked_virtual_rows(&candidate.virtual_adapters) {
            for index in row.nodes.clone() {
                old_indices.remove(&self.nodes[index].identity);
            }
        }
        let new_indices = unique_indices(candidate.nodes.iter().map(|node| node.identity));
        let same_schemas = theme_schemas(self) == theme_schemas(candidate);
        let mut previous = Vec::with_capacity(candidate.nodes.len());
        let mut key_changed = Vec::with_capacity(candidate.nodes.len());
        let mut retained = BTreeSet::new();
        let mut retiring_scopes = BTreeSet::new();
        let mut reopening = BTreeMap::new();
        let mut reopened_roots = BTreeSet::new();
        let mut retired_exit_nodes = Vec::new();
        for exit in &self.row_exits {
            let running = exit.is_running(tree, store, (self.tree, self.root));
            let returns = new_indices.get(&exit.identity).is_some_and(Option::is_some);
            if !replacement && !reset && running && returns {
                reopened_roots.insert(exit.root);
                for &(identity, id, owned_scope) in &exit.nodes {
                    if let Some(&Some(index)) = new_indices.get(&identity) {
                        reopening.insert(index, id);
                        retained.insert(id);
                        if owned_scope {
                            retiring_scopes.insert(id);
                        }
                    } else {
                        retired_exit_nodes.push(id);
                    }
                }
            } else if reset || !running || replacement && returns {
                retired_exit_nodes.push(exit.root);
            }
        }
        let mut scopes = 0;
        for (next, node) in candidate.nodes.iter().enumerate() {
            let kind = staging.kind(node.node).ok_or(rom::INVALID)?;
            let parent_key_changed = node.parent.is_some_and(|parent| key_changed[parent]);
            let identity_match = old_indices
                .get(&node.identity)
                .copied()
                .flatten()
                .filter(|_| new_indices.get(&node.identity).is_some_and(Option::is_some));
            let self_key_changed = identity_match
                .is_some_and(|index| tree.key(self.nodes[index].node) != staging.key(node.node));
            let node_key_changed = parent_key_changed || self_key_changed;
            let prior = identity_match.filter(|&index| {
                let old = &self.nodes[index];
                !node_key_changed
                    && old.tag == node.tag
                    && old.secret == node.secret
                    && tree.kind(old.node).is_some_and(|live| {
                        let live = if old.material {
                            &old.defaults.kind
                        } else {
                            live
                        };
                        let kind = if node.material {
                            &node.defaults.kind
                        } else {
                            kind
                        };
                        matches!(node.tag.as_str(), "image" | "icon")
                            || std::mem::discriminant(live) == std::mem::discriminant(kind)
                    })
            });
            key_changed.push(node_key_changed);
            let retained_scope = prior.filter(|&index| self.nodes[index].theme_scope.is_some());
            let keep_scope = retained_scope.is_some() && node.theme_scope.is_some() && same_schemas;
            if let Some(index) = prior {
                reopening.remove(&next);
                let old = &self.nodes[index];
                retained.insert(old.node);
                if node.part_name.is_some()
                    && self.part_owner_index(old.parent).map(Some)
                        != candidate
                            .part_owner_index(node.parent)
                            .map(|owner| previous[owner])
                {
                    rebind_parts.insert(old.node);
                }
                let writebacks_changed = !self.same_writebacks(candidate, old, node);
                let editor_config_changed = tree.text_edit(old.node).is_some_and(|edit| {
                    edit.config()
                        != staging
                            .text_edit(node.node)
                            .and_then(fret_core::text::TextEditState::config)
                });
                if writebacks_changed || editor_config_changed {
                    reset_sessions.insert(old.node);
                }
                if retained_scope.is_some() && !keep_scope {
                    retiring_scopes.insert(self.nodes[index].node);
                }
            }
            if node.theme_scope.is_some() && !keep_scope {
                scopes += 1;
            }
            previous.push(prior);
        }

        let mut closing_layers = SmallVec::new();
        for layer in tree.layers().paint_order() {
            let root = layer.root;
            if tree.layer_open_generation(root).is_none() || !tree.can_retain_exit(root) {
                continue;
            }
            let Some(owner) = self
                .node_index(root)
                .and_then(|index| self.layer_part_owner(index))
            else {
                continue;
            };
            let Some(property) = self.presence_property(owner) else {
                continue;
            };
            let old = self.nodes[owner].node;
            if self
                .active_property(store, old, property)
                .and_then(UiValue::as_bool)
                != Some(true)
            {
                continue;
            }
            if let Some(index) = previous.iter().position(|&prior| prior == Some(owner))
                && candidate.presence_property(index) == Some(property)
                && candidate
                    .candidate_property(Some(self), store, candidate.nodes[index].node, property)
                    .and_then(UiValue::as_bool)
                    == Some(false)
            {
                closing_layers.push(root);
            }
        }

        let mut retiring = BTreeSet::new();
        let mut retiring_roots = Vec::new();
        let mut exit_removals = Vec::new();
        let mut pending = Vec::new();
        let mut closing = Vec::new();
        let mut frozen = BTreeSet::new();
        let choreography_targets: BTreeSet<_> = self.choreography_targets().collect();
        let indices_by_id: BTreeMap<_, _> =
            self.nodes.iter().map(|node| (node.node, node)).collect();
        for id in self
            .nodes
            .iter()
            .map(|node| node.node)
            .chain(retired_exit_nodes)
        {
            if retained.contains(&id)
                || retiring.contains(&id)
                || frozen.contains(&id)
                || tree.kind(id).is_none()
            {
                continue;
            }
            // An admitted candidate can remove children while their retained parent
            // is still painting an exit snapshot. Retire the authored routes now and
            // leave the physical children until the snapshot settles or reverses.
            if std::iter::successors(tree.parent(id), |&node| tree.parent(node)).any(|node| {
                retained.contains(&node)
                    && (closing_layers.contains(&node)
                        || tree.is_exiting_snapshot(node)
                            && tree
                                .pseudo_state(node)
                                .contains(fret_core::PseudoState::EXITING))
            }) {
                exit_removals.push(id);
                pending.push(id);
                while let Some(node) = pending.pop() {
                    if !retained.contains(&node) && frozen.insert(node) {
                        pending.extend_from_slice(tree.children(node));
                    }
                }
                continue;
            }
            if !replacement
                && !reset
                && let Some(old) = indices_by_id.get(&id)
                && (old.keyed_row || old.structural_branch)
                && old.visible
                && tree.bounds(id).is_some()
            {
                let mut branch = vec![id];
                let mut cursor = 0;
                while let Some(&node) = branch.get(cursor) {
                    branch.extend_from_slice(tree.children(node));
                    cursor += 1;
                }
                let participants = branch
                    .iter()
                    .copied()
                    .filter(|&node| {
                        tree.is_painted(node)
                            && !tree.is_exiting_snapshot(node)
                            && tree.can_retain_exit(node)
                    })
                    .collect::<Vec<_>>();
                if (!participants.is_empty()
                    || branch
                        .iter()
                        .any(|node| choreography_targets.contains(node)))
                    && branch.iter().all(|node| !retained.contains(node))
                {
                    let nodes = branch
                        .iter()
                        .filter_map(|node| indices_by_id.get(node))
                        .map(|node| (node.identity, node.node, node.theme_scope.is_some()))
                        .collect();
                    frozen.extend(branch);
                    closing.push(RowExit {
                        root: id,
                        identity: old.identity,
                        nodes,
                        participants,
                        motion: BTreeMap::new(),
                    });
                    continue;
                }
            }
            retiring_roots.push(id);
            pending.push(id);
            while let Some(id) = pending.pop() {
                if !retained.contains(&id) && retiring.insert(id) {
                    pending.extend_from_slice(tree.children(id));
                }
            }
        }
        if scopes != 0
            && !tree.reserve_theme_scope_replacement(scopes, |id| {
                retiring.contains(&id) || retiring_scopes.contains(&id)
            })
        {
            return Err(rom::QUOTA.into());
        }
        Ok(ReloadPlan {
            window_nodes: window_only.then(|| self.changed_window_nodes(candidate, &previous)),
            previous,
            retiring_roots,
            retiring_scopes,
            closing_layers,
            exit_removals,
            closing,
            reopening,
            reopened_roots,
            same_schemas,
            replacement,
            reset,
            reset_sessions,
            rebind_parts,
        })
    }

    fn changed_window_nodes(&self, candidate: &Self, previous: &[Option<usize>]) -> Vec<usize> {
        let mut nodes: Vec<_> = previous
            .iter()
            .enumerate()
            .filter_map(|(index, old)| old.is_none().then_some(index))
            .collect();
        for (id, windows) in &candidate.virtual_windows {
            let (Some(old), Some(next)) = (
                self.virtual_adapters.get(id),
                candidate.virtual_adapters.get(id),
            ) else {
                continue;
            };
            for window in windows {
                let Some(earlier) = self
                    .virtual_windows
                    .get(id)
                    .into_iter()
                    .flatten()
                    .find(|earlier| earlier.identity == window.identity)
                else {
                    continue;
                };
                let rows: rustc_hash::FxHashMap<_, _> = earlier
                    .rows
                    .iter()
                    .map(|row| (&row.occupant.key, row))
                    .collect();
                for row in &window.rows {
                    if let Some(prior) = rows.get(&row.occupant.key)
                        && (prior.occupant != row.occupant
                            || occupant_value(old, &earlier.edit_pins, &prior.occupant).ok()
                                != occupant_value(next, &window.edit_pins, &row.occupant).ok())
                    {
                        nodes.extend(row.nodes.clone());
                    }
                }
            }
        }
        nodes.sort_unstable();
        nodes.dedup();
        nodes
    }

    fn commit_reload(
        &mut self,
        PreparedReload {
            mut candidate,
            staging,
            plan,
            events,
            #[cfg(feature = "source")]
            anchors,
        }: PreparedReload,
        tree: &mut UiTree,
        store: &mut DataStore,
    ) -> Result<(), BundleError> {
        let mut ids = BTreeMap::new();
        candidate.root = self.root;
        candidate.tree = self.tree;
        #[cfg(feature = "source")]
        {
            candidate.binding_mount = self.binding_mount;
        }
        candidate.lifetime = self.lifetime.clone();
        candidate.install_sandbox_scope(tree)?;
        for &parent in self.virtual_scrolls.keys() {
            tree.node_mut(parent)
                .map_err(tree_error)?
                .set_scroll_content_extent([0.0; 2])
                .map_err(tree_error)?;
        }
        let schema_mask = theme_schemas(&candidate);
        self.release_preview_paint(tree);
        // Staging registrations belong to the staging tree, even when its IDs match live IDs.
        candidate.queries.clear_staging_scopes();
        candidate.scroll_reveals = std::mem::take(&mut self.scroll_reveals);
        candidate.closing_layers = plan.closing_layers;
        let reset_sessions = plan.reset_sessions;
        let window_nodes = plan.window_nodes;
        if plan.reset {
            for node in &self.nodes {
                tree.reset_interactive_state(node.node);
            }
        }
        let reset_focus: Vec<_> = tree
            .focused_seats()
            .filter(|(_, id)| reset_sessions.contains(id))
            .collect();
        for &(seat, id) in &reset_focus {
            let _ = tree.cancel_text_editing(id);
            tree.clear_focus_for_seat(seat);
        }
        for &id in &reset_sessions {
            tree.reset_interactive_state(id);
            tree.retire_occupant(id).ok_or(rom::INVALID)?;
        }
        if plan.replacement {
            self.retire_positional_drags(tree);
            let owner = std::sync::Arc::downgrade(&self.lifetime);
            for (&node, config) in &self.drag {
                config.renew_source(tree, node, owner.clone());
            }
        }

        for exit in &self.row_exits {
            if plan.reopened_roots.contains(&exit.root) {
                for node in exit
                    .participants
                    .iter()
                    .copied()
                    .filter(|&node| node != exit.root)
                    .chain(std::iter::once(exit.root))
                {
                    super::portal_binding::PortalBinding::cancel_exit(
                        self.portal_bindings.get_mut(&node),
                        tree,
                        node,
                    );
                }
            }
        }
        for (index, (node, &prior)) in candidate.nodes.iter_mut().zip(&plan.previous).enumerate() {
            let staged_node = node.node;
            if let Some(index) = prior {
                let old = &self.nodes[index];
                node.node = old.node;
                if old.features.has(super::dirty::Features::COMMAND_CONTEXT)
                    && !node.features.has(super::dirty::Features::COMMAND_CONTEXT)
                {
                    tree.set_owned_command_context_slots(
                        node.node,
                        [],
                        std::sync::Arc::downgrade(&self.lifetime),
                    );
                }
                if !plan.reset
                    && !reset_sessions.contains(&old.node)
                    && old.input_role == node.input_role
                    && let Some(observation) = self.focus_observations.remove(&old.node)
                {
                    candidate.focus_observations.insert(node.node, observation);
                }
                if plan.rebind_parts.contains(&node.node)
                    || old.part_name != node.part_name
                    || old.self_part != node.self_part
                    || old.parts != node.parts
                {
                    candidate.changed_parts.insert(node.node);
                }
                if node.theme_scope.is_some() && old.theme_scope.is_some() && plan.same_schemas {
                    node.theme_scope = old.theme_scope;
                    node.themes.clone_from(&old.themes);
                    node.theme_context = old.theme_context;
                }
                let portal = super::dirty::Features::PORTAL;
                if old.features.has(portal)
                    && (plan.reset
                        || !node.features.has(portal)
                        || reset_sessions.contains(&old.node))
                {
                    if !self.foreign_portal_opening(old.node, tree) {
                        tree.unregister_layer(old.node);
                    }
                    self.portal_bindings.remove(&old.node);
                }
            } else if let Some(&id) = plan.reopening.get(&index) {
                node.node = id;
            } else {
                let kind = staging.kind(staged_node).ok_or(rom::INVALID)?;
                node.node = tree.spawn(kind.clone(), node.defaults.style.clone());
                if node.defaults.semantics.is_some() {
                    tree.node_mut(node.node)
                        .map_err(tree_error)?
                        .set_semantics(node.defaults.semantics.clone())
                        .map_err(tree_error)?;
                }
            }
            if let Some(key) = staging
                .key(staged_node)
                .filter(|key| tree.key(node.node) != Some(key))
            {
                tree.node_mut(node.node)
                    .map_err(tree_error)?
                    .set_key(key)
                    .map_err(tree_error)?;
            }
            ids.insert(staged_node, node.node);
        }
        #[cfg(feature = "source")]
        for (staged, anchor) in anchors
            .into_inner()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
        {
            if let Some(&node) = ids.get(&staged) {
                let _ = anchor.set(node);
            }
        }

        let mut order: BTreeMap<NodeId, Vec<NodeId>> = BTreeMap::new();
        for index in 0..candidate.nodes.len() {
            let parent = candidate.nodes[index]
                .parent
                .map_or(candidate.root, |index| candidate.nodes[index].node);
            let node = &mut candidate.nodes[index];
            if tree.parent(node.node) != Some(parent) {
                tree.append_child(parent, node.node).map_err(tree_error)?;
            }
            order.entry(parent).or_default().push(node.node);
        }
        // Reparenting rescues retained children of obsolete containers. Retire the
        // old scopes before using the slots reserved for their replacements.
        for old in plan.retiring_roots {
            retire_subtree(tree, store, old);
        }
        candidate.exit_removals = std::mem::take(&mut self.exit_removals);
        candidate.exit_removals.extend(plan.exit_removals);
        let mut reopened_motion = BTreeMap::new();
        for mut exit in std::mem::take(&mut self.row_exits) {
            if plan.reopened_roots.contains(&exit.root) {
                reopened_motion.append(&mut exit.motion);
            } else if tree.kind(exit.root).is_some() {
                candidate.row_exits.push(exit);
            }
        }
        for id in &plan.retiring_scopes {
            tree.unmount_theme_scope(*id);
        }
        for (node, &prior) in candidate.nodes.iter_mut().zip(&plan.previous) {
            let keep = prior
                .is_some_and(|index| plan.same_schemas && self.nodes[index].theme_scope.is_some());
            if node.theme_scope.is_some() && !keep {
                node.theme_scope = Some(
                    tree.mount_theme_scope(node.node, super::ThemeContextId(0), schema_mask)
                        .ok_or(rom::QUOTA)?,
                );
                node.themes.clear();
                node.theme_context = 0;
            }
        }
        let managed: BTreeSet<_> = ids.values().copied().collect();
        let containers: BTreeSet<_> = candidate
            .nodes
            .iter()
            .filter(|node| node.host_container)
            .map(|node| node.node)
            .collect();
        for (parent, children) in order {
            let current = tree.children(parent);
            let mut next = Vec::with_capacity(current.len());
            if containers.contains(&parent) {
                let mut authored = children.into_iter();
                for &id in current {
                    if managed.contains(&id) {
                        next.extend(authored.next());
                    } else {
                        next.push(id);
                    }
                }
                next.extend(authored);
            } else {
                next.extend(children);
                next.extend(current.iter().copied().filter(|id| !managed.contains(id)));
            }
            tree.reorder_children(parent, &next).map_err(tree_error)?;
        }
        for instance in &mut candidate.instances {
            instance.handles.retain(|_, node| {
                if let Some(&live) = ids.get(node) {
                    *node = live;
                    true
                } else {
                    false
                }
            });
        }
        for layer in &self.mods {
            if !candidate.mods.iter().any(|next| next.id == layer.id) {
                tree.rollback_mod_runtime(layer.id);
            }
        }
        // Staging validated the candidate but its playheads belong to a different tree.
        // Rebuild cached tracks with the newly bound action grants and token scopes.
        candidate.motion_generation = self
            .motion_generation
            .wrapping_add(u64::from(plan.replacement));
        candidate.structure_generation = self.structure_generation.wrapping_add(1);
        for (index, (node, &prior)) in candidate.nodes.iter_mut().zip(&plan.previous).enumerate() {
            let mut old = prior.map(|index| &mut self.nodes[index]);
            node.exiting =
                old.as_ref().is_some_and(|old| old.exiting) && tree.is_exiting_snapshot(node.node);
            node.visible =
                old.as_ref().is_some_and(|old| old.visible) || plan.reopening.contains_key(&index);
            node.transform = old.as_ref().is_some_and(|old| old.transform);
            node.gradient = old.as_ref().is_some_and(|old| old.gradient);
            node.text_reveal_mask = old.as_ref().map_or(0, |old| old.text_reveal_mask);
            node.media_mask = old.as_ref().map_or(0, |old| old.media_mask);
            node.authored_pseudo_mask =
                old.as_ref().map_or(fret_core::PseudoState::empty(), |old| {
                    old.authored_pseudo_mask
                });
            // Reopening reuses the snapshot's kind, even when the staged
            // material no longer resolves. Clear that projection during publish.
            node.material = matches!(node.defaults.kind, super::NodeKind::Box)
                && matches!(tree.kind(node.node), Some(super::NodeKind::Custom { .. }));
            let reset_node = plan.reset || reset_sessions.contains(&node.node);
            node.authored_display = if !reset_node {
                old.as_ref().and_then(|old| old.authored_display)
            } else {
                None
            };
            node.projected_text_hash = if !reset_node {
                old.as_ref().and_then(|old| old.projected_text_hash)
            } else {
                None
            };
            node.host_slot_style = if !reset_node && node.host_slot.is_some() {
                old.as_mut().and_then(|old| old.host_slot_style.take())
            } else {
                None
            };
            node.motion = old
                .and_then(|old| old.motion.take())
                .or_else(|| reopened_motion.remove(&node.node));
        }
        candidate.drag = std::mem::take(&mut self.drag);
        candidate.drag.retain(|id, config| {
            if managed.contains(id) {
                true
            } else {
                crate::patch::configuration::DragConfig::default().apply(
                    tree,
                    *id,
                    config,
                    std::sync::Arc::downgrade(&self.lifetime),
                );
                false
            }
        });
        candidate.properties = std::mem::take(&mut self.properties);
        candidate.property_scratch = std::mem::take(&mut self.property_scratch);
        candidate.frozen_bindings = std::mem::take(&mut self.frozen_bindings);
        candidate.frozen_bindings.retain(|id| managed.contains(id));
        if window_nodes.is_some() {
            candidate.computed_styles = std::mem::take(&mut self.computed_styles);
            candidate
                .computed_styles
                .retain(|id, _| managed.contains(id));
            candidate.node_cursors = std::mem::take(&mut self.node_cursors);
            candidate.node_cursors.retain(|id, _| managed.contains(id));
        } else {
            candidate.computed_styles.clear();
            candidate.node_cursors.clear();
        }
        candidate.control_properties = std::mem::take(&mut self.control_properties);
        candidate.control_properties.retain(|id, properties| {
            if window_nodes.is_none()
                && !tree.is_exiting_snapshot(*id)
                && !crate::store::in_closing_layer(tree, *id, &candidate.closing_layers)
            {
                for property in properties {
                    property.active = false;
                }
            }
            managed.contains(id)
        });
        candidate.properties.retain(|id, _| managed.contains(id));
        candidate.inspected_node = self
            .inspected_node
            .filter(|id| managed.contains(&id.node) && id.is_live_in(tree));
        candidate.pseudo_previews = std::mem::take(&mut self.pseudo_previews);
        candidate
            .pseudo_previews
            .retain(|id, (occupant, _)| managed.contains(id) && occupant.is_live_in(tree));
        let exiting_portals: BTreeSet<_> = candidate
            .row_exits
            .iter()
            .chain(&plan.closing)
            .flat_map(|exit| exit.nodes.iter().map(|&(_, id, _)| id))
            .collect();
        candidate.portal_bindings = std::mem::take(&mut self.portal_bindings);
        candidate
            .portal_bindings
            .retain(|&id, _| managed.contains(&id) || exiting_portals.contains(&id));
        candidate.changed_properties.clear();
        candidate.inherit_control_changes(self, &managed);
        for (index, &prior) in plan.previous.iter().enumerate() {
            let Some(old_index) = prior else { continue };
            let next = &candidate.nodes[index];
            let old = &self.nodes[old_index];
            let next_parent_role = next
                .parent
                .and_then(|parent| candidate.nodes[parent].input_role.as_deref());
            let old_parent_role = old
                .parent
                .and_then(|parent| self.nodes[parent].input_role.as_deref());
            if next.input_role != old.input_role || next_parent_role != old_parent_role {
                candidate.changed_properties.insert(next.node);
            }
        }
        let preserved_routes = if !plan.reset {
            let mut map = super::events::PreservedRoutes::new();
            for &id in &managed {
                if !reset_sessions.contains(&id)
                    && let Some(routes) = store.bundle_route_fingerprints(tree.id(), id)
                {
                    map.insert(id, routes);
                }
            }
            (!map.is_empty()).then_some(map)
        } else {
            None
        };
        self.clear_event_routes(tree, store);
        let surface = self.sandbox_presentation_surface(tree);
        candidate.publish_sandbox_gpu(Some(self), store, surface);
        let mut previous = std::mem::replace(self, candidate);
        tree.retain_declarative_portals(self.root, |id| {
            self.node_index(id).is_some_and(|index| {
                self.nodes[index]
                    .features
                    .has(super::dirty::Features::PORTAL)
            })
        });
        self.refresh_values(tree, store)?;
        self.update_choreography(tree, store, Some((&previous, plan.replacement)))?;
        let mut closing = plan.closing;
        let closing_nodes: BTreeMap<_, _> = closing
            .iter()
            .enumerate()
            .flat_map(|(index, exit)| exit.nodes.iter().map(move |&(_, node, _)| (node, index)))
            .collect();
        for node in &mut previous.nodes {
            if let Some(&index) = closing_nodes.get(&node.node)
                && let Some(motion) = node.motion.take()
            {
                closing[index].motion.insert(node.node, motion);
            }
        }
        for exit in closing {
            let held = exit
                .nodes
                .iter()
                .any(|&(_, node, _)| self.holds_choreography_exit(store, node));
            let mut running = false;
            for &node in exit.participants.iter().rev() {
                running |= tree.start_branch_exit(node);
            }
            if held || running {
                tree.set_pseudo_state(
                    exit.root,
                    fret_core::PseudoState::EXITING | fret_core::PseudoState::ENDING,
                    true,
                );
                self.row_exits.push(exit);
            } else {
                for &(_, id, _) in &exit.nodes {
                    self.portal_bindings.remove(&id);
                }
                retire_subtree(tree, store, exit.root);
            }
        }
        self.install_queries(tree, store, Some(&previous))?;
        if let Some(nodes) = window_nodes {
            self.activate_events(
                tree,
                store,
                events,
                Some(&previous),
                plan.reset,
                preserved_routes.as_ref(),
            );
            self.bind_structure_reads(store);
            self.bind_invalidation(tree, store);
            if let Some(dirty) = &mut self.invalidation {
                for index in nodes {
                    dirty.mark_node(index);
                }
            }
            self.refresh_dirty(tree, store)?;
        } else {
            self.publish_nodes(tree, store)?;
            self.activate_events(
                tree,
                store,
                events,
                Some(&previous),
                plan.reset,
                preserved_routes.as_ref(),
            );
        }
        self.refresh_virtual_geometry(tree, store)?;
        self.install_shortcuts(tree, store)?;
        self.install_layout_scopes(tree, store, Some(&previous))?;
        // Refresh any newly spawned container-query hosts whose base style was just published.
        self.refresh_query_scopes(tree, store, |_| {})?;
        self.queries.clear_staged_extents();
        previous.retire_events(store);
        self.bind_structure_reads(store);
        self.bind_invalidation(tree, store);
        let remaining_positional: BTreeSet<_> = self
            .nodes
            .iter()
            .filter(|node| node.positional && !node.keyed_row)
            .map(|node| node.node)
            .collect();
        for (seat, id) in reset_focus {
            tree.recover_reset_focus(seat, id, |target| {
                reset_sessions.contains(&target)
                    || plan.replacement && remaining_positional.contains(&target)
            });
        }
        if plan.reset {
            self.reset_sessions
                .extend(self.nodes.iter().map(|node| node.node));
        } else {
            self.reset_sessions.extend(reset_sessions);
        }
        self.observe_focus_requests(tree, store);
        self.publish_motion_faults(store);
        Ok(())
    }

    pub(super) fn part_owner_index(&self, parent: Option<usize>) -> Option<usize> {
        std::iter::successors(parent, |&index| self.nodes[index].parent).find(|&index| {
            crate::schema::registered_tag(&self.tags, &self.nodes[index].tag)
                .is_some_and(crate::patch::TagSpec::is_part_boundary)
        })
    }

    pub(crate) fn retire_positional_drags(&self, tree: &mut UiTree) {
        for node in &self.nodes {
            if node.positional
                && !node.keyed_row
                && tree.drag_source_active(node.node)
                && let Some(occupant) = tree.occupant_id(node.node)
            {
                tree.cancel_gestures_for_occupant(occupant);
            }
        }
    }

    fn same_writebacks(&self, next: &Self, old: &super::Retained, new: &super::Retained) -> bool {
        old.writebacks.len() == new.writebacks.len()
            && old.writebacks.iter().all(|(name, old)| {
                new.writebacks.iter().any(|(other, new)| {
                    name == other
                        && old.commit == new.commit
                        && old.fields == new.fields
                        && self.same_write_target(old.target, next, new.target)
                })
            })
    }

    fn same_write_target(&self, old: WriteTarget, next: &Self, new: WriteTarget) -> bool {
        let (old_instance, old_slot, new_instance, new_slot) = match (old, new) {
            (WriteTarget::Extern(old), WriteTarget::Extern(new)) => return old == new,
            (
                WriteTarget::State {
                    instance: left,
                    slot: a,
                },
                WriteTarget::State {
                    instance: right,
                    slot: b,
                },
            )
            | (
                WriteTarget::Backing {
                    instance: left,
                    slot: a,
                },
                WriteTarget::Backing {
                    instance: right,
                    slot: b,
                },
            ) => (left, a, right, b),
            _ => return false,
        };
        let left = self.instances.get(old_instance);
        let right = next.instances.get(new_instance);
        let same_instance = left
            .zip(right)
            .filter(|(left, right)| left.identity == right.identity);
        match old {
            WriteTarget::State { .. } => {
                self.rom
                    .survivors
                    .iter()
                    .any(|(&(owner, name, ty), &slot)| {
                        let global = self.rom.globals.contains(&owner);
                        (global || same_instance.is_some_and(|(left, _)| owner == left.owner))
                            && slot == old_slot
                            && next
                                .rom
                                .survivors
                                .iter()
                                .any(|(&(callee, key, tag), &target)| {
                                    (if global {
                                        next.rom.globals.contains(&callee)
                                    } else {
                                        right.is_some_and(|right| callee == right.owner)
                                    }) && (name, ty, new_slot) == (key, tag, target)
                                        && compatible_slot(
                                            self,
                                            &next.bundle,
                                            &next.rom,
                                            owner,
                                            callee,
                                            slot,
                                            target,
                                        )
                                })
                    })
            }
            WriteTarget::Backing { .. } => same_instance.is_some_and(|(left, right)| {
                compatible_backing(self, left.owner, next, right.owner, new_slot) == Some(old_slot)
            }),
            WriteTarget::Extern(_) => false,
        }
    }
}

fn retire_subtree(tree: &mut UiTree, store: &mut DataStore, root: NodeId) {
    let mut pending = vec![root];
    let mut mounts = Vec::new();
    while let Some(node) = pending.pop() {
        if let Some(token) = store.mount_at_root(tree.id(), node) {
            mounts.push((node, token));
        }
        pending.extend_from_slice(tree.children(node));
    }
    let _ = tree.remove_subtree(root);
    for (root, token) in mounts {
        store.retire_removed_mount(tree, root, token);
    }
}

fn compatible_backing(
    old: &MountedBundle,
    old_owner: u16,
    new: &MountedBundle,
    new_owner: u16,
    new_slot: u16,
) -> Option<u16> {
    let (_, name, default, mode) =
        super::build::parameters(&new.bundle, new.rom.owners.get(&new_owner)?)
            .ok()?
            .into_iter()
            .find(|&(slot, ..)| slot == new_slot)?;
    let (slot, _, previous, old_mode) =
        super::build::parameters(&old.bundle, old.rom.owners.get(&old_owner)?)
            .ok()?
            .into_iter()
            .find(|&(_, old_name, ..)| old_name == name)?;
    let old_ty = old.bundle.dag(previous?.dag)?.result_ty;
    let new_ty = new.bundle.dag(default?.dag)?.result_ty;
    (mode != 0 && mode == old_mode && same_type(&old.bundle, old_ty, &new.bundle, new_ty))
        .then_some(slot)
}

fn unique_indices(values: impl Iterator<Item = u64>) -> BTreeMap<u64, Option<usize>> {
    let mut index = BTreeMap::new();
    for (ordinal, value) in values.enumerate() {
        index
            .entry(value)
            .and_modify(|prior| *prior = None)
            .or_insert(Some(ordinal));
    }
    index
}

pub(super) fn theme_schemas(mount: &MountedBundle) -> [u64; 4] {
    let mut mask = [0; 4];
    for theme in mount.pools.themes.values() {
        let schema = usize::from(theme.schema);
        mask[schema / 64] |= 1 << (schema % 64);
    }
    mask
}

fn compatible_slot(
    prior: &MountedBundle,
    next: &FretBundle,
    rom: &rom::Templates,
    old_owner: u16,
    owner: u16,
    old_slot: u16,
    slot: u16,
) -> bool {
    let slot_type = |bundle: &FretBundle, owner: &rom::Owner, slot| {
        owner
            .records
            .iter()
            .filter(|record| record.tag == rom::STATE)
            .find_map(|record| {
                let binding = owner
                    .refs(record)
                    .find(|binding| binding.slot == Some(slot))?;
                owner.state_type(bundle, record, binding)
            })
    };
    let Some(old) = prior
        .rom
        .owners
        .get(&old_owner)
        .and_then(|owner| slot_type(&prior.bundle, owner, old_slot))
    else {
        return false;
    };
    let Some(new) = rom
        .owners
        .get(&owner)
        .and_then(|owner| slot_type(next, owner, slot))
    else {
        return false;
    };
    same_type(&prior.bundle, old, next, new)
}

fn same_type(old: &FretBundle, old_ty: u16, new: &FretBundle, new_ty: u16) -> bool {
    use fret_loader::{FIRST_NOMINAL_TYPE_ID, NULLABLE_TYPE_BIT};
    let mut checked = BTreeSet::new();
    let mut pending = vec![(old_ty, new_ty)];
    while let Some((left, right)) = pending.pop() {
        if !checked.insert((left, right)) {
            continue;
        }
        let left_base = left & !NULLABLE_TYPE_BIT;
        let right_base = right & !NULLABLE_TYPE_BIT;
        if (left ^ right) & NULLABLE_TYPE_BIT != 0 || old.taint(left) != new.taint(right) {
            return false;
        }
        if left_base < FIRST_NOMINAL_TYPE_ID || right_base < FIRST_NOMINAL_TYPE_ID {
            if left != right {
                return false;
            }
            continue;
        }
        if old.nominal_kind(left) != new.nominal_kind(right)
            || old.child_count(left) != new.child_count(right)
        {
            return false;
        }
        for field in 0..old.child_count(left).unwrap_or_default() {
            match (old.child_type(left, field), new.child_type(right, field)) {
                (Some(left), Some(right)) => pending.push((left, right)),
                (None, None) => (),
                _ => return false,
            }
        }
    }
    true
}
