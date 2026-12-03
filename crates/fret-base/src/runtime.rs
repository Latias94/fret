mod input;
mod transaction;

use fret_core::{ChangeSource, NodeId, PointerId, PseudoState, TreeId, UiTree};
use fret_data::{
    BlueprintError, DataStore, UiBlueprint, UiValue,
    patch::{MountDelta, MountOptions, MountedBlueprint, patch_blueprint},
    store::StoreId,
};
use rustc_hash::{FxHashMap, FxHashSet};
use slotmap::SlotMap;
use smallvec::SmallVec;
use smol_str::SmolStr;

use crate::{
    CONTROL_TAGS, ControlId, ControlProjector, ControlSpec, DraftPhase, EditKey, PartBinding,
    PartDelta, PartId, PartOwner, PortDelta, ValuePort, WriteIssue,
    controls::Behavior,
    registry::{self, INPUT, PANEL, TAB},
    write::{Draft, InFlightWrite},
};

pub use input::{ControlEvent, ControlInput};

#[derive(Debug, Default)]
pub struct BaseDelta {
    pub parts: Vec<PartDelta>,
    pub ports: Vec<PortDelta>,
    pub cancelled: Vec<EditKey>,
    /// Number of node candidates visited to maintain the part index.
    pub part_nodes_visited: usize,
}

#[derive(Debug)]
pub struct ControlState {
    pub(crate) root: NodeId,
    pub(crate) spec: &'static ControlSpec,
    pub(crate) port: ValuePort,
    pub(crate) accepted: UiValue,
    pub(crate) draft: Option<Draft>,
    pub(crate) issue: Option<WriteIssue>,
    pub(crate) parts: SmallVec<[PartBinding; 6]>,
    behavior: Behavior,
    keys: FxHashMap<NodeId, SmolStr>,
    observed: UiValue,
    observed_revision: Option<u64>,
    revision: u64,
    source: ChangeSource,
    generation: u32,
    initialized: bool,
    secret: bool,
}

impl ControlState {
    pub fn node(&self) -> NodeId {
        self.root
    }
    pub fn spec(&self) -> &'static ControlSpec {
        self.spec
    }
    pub fn port(&self) -> &ValuePort {
        &self.port
    }
    pub fn accepted_value(&self) -> &UiValue {
        &self.accepted
    }
    pub fn revision(&self) -> u64 {
        self.revision
    }
    pub fn change_source(&self) -> ChangeSource {
        self.source
    }
    pub fn draft_phase(&self) -> Option<DraftPhase> {
        self.draft.as_ref().map(|draft| draft.phase)
    }
    pub fn draft_value(&self) -> Option<&UiValue> {
        self.draft.as_ref().map(|draft| &draft.value)
    }
    pub fn draft_text(&self) -> Option<&str> {
        self.draft.as_ref()?.text.as_deref()
    }
    pub fn edit_key(&self) -> Option<EditKey> {
        self.draft.as_ref().map(|draft| draft.key)
    }
    pub fn issue(&self) -> Option<&WriteIssue> {
        self.issue.as_ref()
    }
    pub fn parts(&self) -> &[PartBinding] {
        &self.parts
    }
    pub fn part(&self, part: PartId) -> Option<NodeId> {
        self.parts
            .iter()
            .find(|binding| binding.owner.part == part)
            .map(|binding| binding.node)
    }

    pub fn displayed_value(&self) -> &UiValue {
        self.draft
            .as_ref()
            .filter(|draft| draft.phase != DraftPhase::AwaitingReceipt)
            .map_or(&self.accepted, |draft| &draft.value)
    }

    pub(crate) fn projected_state(&self) -> PseudoState {
        let mut state = PseudoState::empty();
        state.set(PseudoState::INVALID, self.issue.is_some());
        state.set(PseudoState::READ_ONLY, !self.writable());
        state
    }

    pub(crate) fn writable(&self) -> bool {
        !self.secret && self.port.writable()
    }
}

/// Retains controls for one tree and store. A presenter supplies input events and frame numbers.
#[derive(Debug, Default)]
pub struct BaseRuntime {
    owner: Option<(TreeId, StoreId)>,
    projector: Option<ControlProjector>,
    controls: SlotMap<ControlId, ControlState>,
    roots: FxHashMap<NodeId, ControlId>,
    owners: FxHashMap<NodeId, PartOwner>,
    frame: u64,
    in_flight_writes: SmallVec<[InFlightWrite; 4]>,
    scrubs: FxHashMap<PointerId, ControlId>,
    delta: BaseDelta,
}

impl BaseRuntime {
    /// Compiles, validates, mounts, and attaches a document using the shared control descriptors.
    pub fn mount(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
        blueprint: UiBlueprint,
        template: &str,
        mut options: MountOptions,
    ) -> Result<MountedBlueprint, BlueprintError> {
        self.check_owner(tree, store)?;
        options.track_changes = true;
        let mut mounted = blueprint
            .compile(CONTROL_TAGS)?
            .mount(tree, store, template, options)?;
        if let Err(error) = self.attach(tree, store, &mut mounted) {
            mounted.unmount(tree, store);
            return Err(error);
        }
        Ok(mounted)
    }

    /// Attaches an already validated, change-tracked mount using the control tag descriptors.
    pub fn attach(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
        mount: &mut MountedBlueprint,
    ) -> Result<(), BlueprintError> {
        self.check_owner(tree, store)?;
        if mount.tree_id() != tree.id()
            || !mount.tracks_changes(store)
            || tree.kind(mount.root()).is_none()
        {
            return Err(BlueprintError::new(
                Default::default(),
                "base controls require a live change-tracked mount in this tree and store",
            ));
        }
        self.owner = Some((tree.id(), store.id()));
        self.projector
            .get_or_insert_with(|| ControlProjector::new(tree));
        let _ = mount.take_delta(store);
        let mut spawned: Vec<_> = mount.live_nodes().collect();
        spawned.sort_unstable();
        self.reconcile(
            tree,
            store,
            mount,
            &MountDelta {
                spawned,
                ..Default::default()
            },
        );
        Ok(())
    }

    /// Rejects an invalid source candidate before the retained tree or attachment is changed.
    pub fn reload(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
        mount: &mut MountedBlueprint,
        blueprint: UiBlueprint,
    ) -> Result<(), BlueprintError> {
        self.check_owner(tree, store)?;
        patch_blueprint(tree, store, mount, blueprint)?;
        let delta = mount.take_delta(store);
        self.reconcile(tree, store, mount, &delta);
        Ok(())
    }

    /// Settles authored bindings and applies the resulting mount delta.
    pub fn flush(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
        mount: &mut MountedBlueprint,
    ) -> Result<(), BlueprintError> {
        self.check_owner(tree, store)?;
        mount.flush(tree, store)?;
        let delta = mount.take_delta(store);
        self.reconcile(tree, store, mount, &delta);
        Ok(())
    }

    pub fn unmount(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
        mount: &mut MountedBlueprint,
    ) {
        let delta = mount.unmount(tree, store);
        self.reconcile(tree, store, mount, &delta);
    }

    pub fn control(&self, root: NodeId) -> Option<ControlId> {
        self.roots.get(&root).copied()
    }
    pub fn state(&self, control: ControlId) -> Option<&ControlState> {
        self.controls.get(control)
    }
    pub fn part_owner(&self, node: NodeId) -> Option<PartOwner> {
        self.owners.get(&node).copied()
    }
    pub fn take_delta(&mut self) -> BaseDelta {
        std::mem::take(&mut self.delta)
    }

    /// Applies an initial or incremental mount delta. Only structural candidates visit ancestry.
    pub fn reconcile(
        &mut self,
        tree: &mut UiTree,
        store: &DataStore,
        mount: &MountedBlueprint,
        delta: &MountDelta,
    ) {
        if !self.owns(tree, store) || mount.tree_id() != tree.id() {
            return;
        }
        let mut candidates: Vec<_> = delta
            .spawned
            .iter()
            .chain(&delta.parts_changed)
            .copied()
            .collect();
        let mut affected = FxHashSet::default();
        let mut parts_dirty = FxHashSet::default();
        let mut removed = SmallVec::<[PartBinding; 8]>::new();
        let mut added = SmallVec::<[PartBinding; 8]>::new();
        for &node in delta.removed.iter().chain(&delta.parts_changed) {
            if let Some(id) = self.control(node) {
                let current = registry::mounted_spec(mount, node);
                if current.is_none_or(|spec| spec.kind != self.controls[id].spec.kind)
                    || tree.kind(node).is_none()
                {
                    self.retire(tree, store, id, &mut removed);
                    candidates.extend(tree.children(node));
                }
            }
        }
        for &node in &delta.parts_changed {
            if self.control(node).is_none() && registry::mounted_spec(mount, node).is_some() {
                candidates.extend(tree.children(node));
            }
        }
        let mut index = delta.spawned.len() + delta.parts_changed.len();
        while let Some(&node) = candidates.get(index) {
            candidates.extend(tree.children(node));
            index += 1;
        }
        candidates.sort_unstable();
        candidates.dedup();
        for &node in &candidates {
            if let Some(spec) =
                registry::mounted_spec(mount, node).filter(|_| tree.kind(node).is_some())
            {
                let id = self.ensure_control(node, spec);
                affected.insert(id);
            }
        }
        for node in delta.removed.iter().copied().chain(candidates) {
            self.delta.part_nodes_visited += 1;
            let previous = self.part_owner(node);
            let part = mount.is_live_node(node).then(|| mount.part(node)).flatten();
            let next = part.and_then(|name| {
                let control = self.control(registry::boundary(tree, mount, node)?)?;
                let part = self.controls[control]
                    .spec
                    .parts
                    .iter()
                    .find(|part| part.name == name)?
                    .id();
                Some(PartOwner { control, part })
            });
            if previous == next {
                continue;
            }
            if let Some(owner) = previous {
                self.detach_part(tree, store, node, owner);
                parts_dirty.insert(owner.control);
                removed.push(PartBinding { node, owner });
            }
            if let Some(owner) = next {
                let binding = PartBinding { node, owner };
                self.owners.insert(node, owner);
                self.controls[owner.control].parts.push(binding);
                self.sync_part_key(tree, store, mount, node, owner);
                parts_dirty.insert(owner.control);
                added.push(binding);
            }
        }
        self.publish_parts(removed, added);
        for &node in &delta.reordered {
            if let Some(id) = self
                .control(node)
                .or_else(|| self.control(registry::boundary(tree, mount, node)?))
            {
                parts_dirty.insert(id);
            }
        }
        for &node in &delta.props_changed {
            if let Some(id) = self.control(node) {
                affected.insert(id);
            }
            if let Some(owner) = self.part_owner(node) {
                affected.insert(owner.control);
                if self.sync_part_key(tree, store, mount, node, owner) {
                    parts_dirty.insert(owner.control);
                }
            }
        }
        for &node in &delta.sessions_reset {
            let owner = self
                .part_owner(node)
                .filter(|owner| owner.part == INPUT)
                .map(|owner| owner.control);
            for id in [self.control(node), owner].into_iter().flatten() {
                self.cancel(tree, store, id, true);
                affected.insert(id);
            }
        }
        affected.extend(self.in_flight_writes.iter().filter_map(|write| {
            let control = self.controls.get(write.key.control)?;
            (write.acknowledged_revision.is_some()
                && mount.is_live_node(control.root)
                && control.port.writes_locally(store))
            .then_some(write.key.control)
        }));
        affected.extend(parts_dirty.iter().copied());
        let mut affected: SmallVec<[_; 8]> = affected.into_iter().collect();
        affected.sort_unstable();
        for id in affected {
            let Some(control) = self.controls.get_mut(id) else {
                continue;
            };
            let root = control.root;
            control
                .behavior
                .configure(|prop| mount.active_prop(store, root, prop).unwrap_or_default());
            if parts_dirty.contains(&id)
                && let Behavior::Tabs(tabs) = &mut control.behavior
            {
                tabs.sync_parts(tree, root, &control.parts, &control.keys);
            }
            self.sync_port(tree, store, mount, id);
            self.project(tree, id);
        }
    }

    fn check_owner(&self, tree: &UiTree, store: &DataStore) -> Result<(), BlueprintError> {
        if self.owner.is_some() && !self.owns(tree, store) {
            return Err(BlueprintError::new(
                Default::default(),
                "base runtime belongs to a different tree or store",
            ));
        }
        Ok(())
    }

    fn owns(&self, tree: &UiTree, store: &DataStore) -> bool {
        self.owner == Some((tree.id(), store.id()))
    }

    fn ensure_control(&mut self, root: NodeId, spec: &'static ControlSpec) -> ControlId {
        *self.roots.entry(root).or_insert_with(|| {
            self.controls.insert_with_key(|id| ControlState {
                root,
                spec,
                port: ValuePort::Local(crate::LocalSlotId(id)),
                accepted: UiValue::Null,
                draft: None,
                issue: None,
                parts: SmallVec::new(),
                behavior: Behavior::new(spec.kind),
                keys: FxHashMap::default(),
                observed: UiValue::Null,
                observed_revision: None,
                revision: 0,
                source: ChangeSource::Programmatic,
                generation: 0,
                initialized: false,
                secret: false,
            })
        })
    }

    fn detach_part(
        &mut self,
        tree: &mut UiTree,
        store: &DataStore,
        node: NodeId,
        owner: PartOwner,
    ) {
        if self.controls[owner.control]
            .draft
            .as_ref()
            .is_some_and(|draft| draft.target == node)
        {
            self.cancel(tree, store, owner.control, false);
        }
        if owner.part == INPUT {
            let _ = tree.cancel_text_editing(node);
        }
        let control = &mut self.controls[owner.control];
        control.parts.retain(|binding| binding.node != node);
        control.keys.remove(&node);
        self.owners.remove(&node);
        if let Some(projector) = &self.projector {
            projector.clear(tree, node);
        }
    }

    fn retire(
        &mut self,
        tree: &mut UiTree,
        store: &DataStore,
        id: ControlId,
        removed: &mut SmallVec<[PartBinding; 8]>,
    ) {
        self.cancel(tree, store, id, true);
        let Some(control) = self.controls.remove(id) else {
            return;
        };
        self.roots.remove(&control.root);
        if let Some(projector) = &self.projector {
            projector.clear(tree, control.root);
        }
        for binding in control.parts {
            self.owners.remove(&binding.node);
            if let Some(projector) = &self.projector {
                projector.clear(tree, binding.node);
            }
            removed.push(binding);
        }
    }

    fn publish_parts(
        &mut self,
        removed: SmallVec<[PartBinding; 8]>,
        mut added: SmallVec<[PartBinding; 8]>,
    ) {
        for previous in removed {
            let singleton = self
                .controls
                .get(previous.owner.control)
                .is_some_and(|control| {
                    control.spec.parts.iter().any(|part| {
                        part.id() == previous.owner.part && part.to_part_spec().max_count == Some(1)
                    })
                });
            let current = added.iter().position(|added| {
                added.node == previous.node || singleton && added.owner == previous.owner
            });
            self.delta.parts.push(match current {
                Some(index) => PartDelta::Retargeted {
                    previous,
                    current: added.remove(index),
                },
                None => PartDelta::Removed(previous),
            });
        }
        self.delta
            .parts
            .extend(added.into_iter().map(PartDelta::Added));
    }

    fn sync_part_key(
        &mut self,
        tree: &UiTree,
        store: &DataStore,
        mount: &MountedBlueprint,
        node: NodeId,
        owner: PartOwner,
    ) -> bool {
        if !matches!(owner.part, TAB | PANEL) {
            return false;
        }
        let keys = &mut self.controls[owner.control].keys;
        let key = mount
            .active_prop(store, node, "item-key")
            .as_ref()
            .and_then(|value| value.as_str().map(SmolStr::new))
            .or_else(|| tree.key(node).map(SmolStr::new));
        if keys.get(&node) == key.as_ref() {
            return false;
        }
        if let Some(key) = key {
            keys.insert(node, key);
        } else {
            keys.remove(&node);
        }
        true
    }

    fn project(&self, tree: &mut UiTree, id: ControlId) {
        if let (Some(projector), Some(control)) = (&self.projector, self.controls.get(id)) {
            control.behavior.project(projector, tree, control);
        }
    }
}
