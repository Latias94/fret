use fret_core::{NodeId, UiTree};
use fret_data::{
    BlueprintError, UiBlueprint,
    frame::{EditSettlement, SettlementOutcome},
    patch::{
        ControllerCandidate, ControllerProjections, MountAdmission, MountDelta, MountPublication,
        ResidentMountCandidate,
    },
};
use smallvec::SmallVec;

use super::tree_view::{TreeViewPoolMounts, TreeViewPoolReload, TreeViewPoolReloads};
use super::{
    BaseRuntime, ControlId, ControlMount, DataStore, InstanceId, MountedBlueprint, UiValue,
};
use crate::{CONTROL_SPECS, ValuePort, controls::Behavior, port::ReadPort};

impl BaseRuntime {
    pub(super) fn retained_controller_output(
        &self,
        instance: InstanceId,
        node: NodeId,
        name: &str,
    ) -> Option<UiValue> {
        let control = self.state(self.mount_control(instance, node)?)?;
        (control.spec.value_port()?.name == name && !control.secret)
            .then(|| control.accepted_value().clone())
    }

    /// Admits a reload and its affected peers together. The kit sees the final candidate
    /// during admission and receives committed deltas only after a successful publication.
    pub fn reload_with_mount_admission<'mount>(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
        mount: &'mount mut MountedBlueprint,
        blueprint: UiBlueprint,
        peers: impl IntoIterator<Item = &'mount mut MountedBlueprint>,
        admission: &mut dyn MountAdmission,
    ) -> Result<(), BlueprintError> {
        self.check_owner(tree, store)?;
        let mut peers = peers.into_iter().collect::<SmallVec<[_; 4]>>();
        let mut publication = BasePublication::new(self);
        publication.admission = Some(admission);
        store.reload_mount_group_with(
            tree,
            mount,
            blueprint,
            peers.iter_mut().map(|peer| &mut **peer),
            &mut publication,
        )?;
        let admission = publication
            .admission
            .take()
            .expect("installed admission hook");
        for instance in std::mem::take(&mut publication.admitted) {
            if let Some(mount) = std::iter::once(&*mount)
                .chain(peers.iter().map(|peer| &**peer))
                .find(|mount| mount.root_instance() == instance)
            {
                let delta = publication.take_delta(mount).unwrap_or_default();
                admission.commit(tree, store, mount, &delta);
                publication
                    .controls_for_mut(mount)
                    .recycle_mount_delta(instance, delta);
            }
        }
        Ok(())
    }

    pub(super) fn queue_value_output(&mut self, id: ControlId) {
        let control = &self.controls[id];
        if let Some(instance) = control.mount_instance.filter(|_| control.has_value_output) {
            self.pending_value_outputs
                .entry(instance)
                .or_default()
                .insert(id);
        }
    }

    pub(super) fn clear_pending_value_outputs(&mut self, instance: InstanceId) {
        if let Some(pending) = self.pending_value_outputs.get_mut(&instance) {
            pending.clear();
        }
    }

    fn recycle_mount_delta(&mut self, instance: InstanceId, delta: MountDelta) {
        if let Some(mounted) = self.mount_controls.get_mut(&instance) {
            mounted.delta = delta;
        }
    }
}

/// Stages controller projections without consuming pending work or changing a controller.
pub(crate) struct BasePublication<'a> {
    controls: &'a mut BaseRuntime,
    additional: Option<(InstanceId, &'a mut BaseRuntime)>,
    admission: Option<&'a mut dyn MountAdmission>,
    admitted: SmallVec<[InstanceId; 4]>,
    deltas: SmallVec<[(InstanceId, MountDelta); 4]>,
    resident_reloads: SmallVec<[(InstanceId, TreeViewPoolReloads); 2]>,
    replacement_pools: SmallVec<[(InstanceId, TreeViewPoolMounts); 2]>,
    candidate_tree_views: SmallVec<[InstanceId; 2]>,
}

impl<'a> BasePublication<'a> {
    pub(crate) fn new(controls: &'a mut BaseRuntime) -> Self {
        Self {
            controls,
            additional: None,
            admission: None,
            admitted: SmallVec::new(),
            deltas: SmallVec::new(),
            resident_reloads: SmallVec::new(),
            replacement_pools: SmallVec::new(),
            candidate_tree_views: SmallVec::new(),
        }
    }

    pub(crate) fn with_additional(
        mut self,
        additional: Option<(InstanceId, &'a mut BaseRuntime)>,
    ) -> Self {
        self.additional = additional;
        self
    }

    fn controls_for(&self, mount: &MountedBlueprint) -> &BaseRuntime {
        self.additional
            .as_ref()
            .filter(|(instance, _)| *instance == mount.root_instance())
            .map_or(&*self.controls, |(_, controls)| &**controls)
    }

    fn controls_for_mut(&mut self, mount: &MountedBlueprint) -> &mut BaseRuntime {
        match &mut self.additional {
            Some((instance, controls)) if *instance == mount.root_instance() => controls,
            _ => self.controls,
        }
    }

    pub(crate) fn take_delta(&mut self, mount: &MountedBlueprint) -> Option<MountDelta> {
        let index = self
            .deltas
            .iter()
            .position(|(instance, _)| *instance == mount.root_instance())?;
        Some(self.deltas.remove(index).1)
    }

    pub(crate) fn finish_flush<'mount>(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
        mounts: impl Iterator<Item = &'mount MountedBlueprint> + Clone,
        mut receive: impl FnMut(&mut UiTree, &DataStore, &MountedBlueprint, &MountDelta),
    ) {
        self.controls.floating.refresh(tree);
        if let Some((_, controls)) = &mut self.additional {
            controls.floating.refresh(tree);
        }
        for (instance, delta) in std::mem::take(&mut self.deltas) {
            if let Some(mount) = mounts
                .clone()
                .find(|mount| mount.root_instance() == instance)
            {
                // A bound row skin can become available while the parent is publishing.
                // Its pool needs its own admission once the parent transaction has finished.
                self.controls_for_mut(mount)
                    .settle_published_tree_skins(tree, store, mount);
                receive(tree, store, mount, &delta);
                self.controls_for_mut(mount)
                    .recycle_mount_delta(instance, delta);
            }
        }
    }
}

impl MountPublication for BasePublication<'_> {
    fn retained_output(
        &self,
        mount: &MountedBlueprint,
        node: NodeId,
        name: &str,
    ) -> Option<UiValue> {
        self.controls_for(mount)
            .retained_controller_output(mount.root_instance(), node, name)
    }

    fn admission(&mut self, mount: &MountedBlueprint) -> Option<&mut dyn MountAdmission> {
        let hook = self.admission.as_mut()?;
        let instance = mount.root_instance();
        if !self.admitted.contains(&instance) {
            self.admitted.push(instance);
        }
        Some(&mut **hook)
    }

    fn pending(&self, tree: &UiTree, store: &DataStore, mount: &MountedBlueprint) -> bool {
        let controls = self.controls_for(mount);
        if controls.tabs_count == 0 && controls.tree_views.is_empty() {
            return false;
        }
        let instance = mount.root_instance();
        if controls.tabs_lifecycle.iter().any(|&id| {
            let control = &controls.controls[id];
            control.mount_instance == Some(instance)
                && matches!(control.behavior, Behavior::Tabs(_))
        }) {
            return true;
        }
        let mut pending = false;
        mount.visit_pending_binding_nodes(
            tree,
            store,
            |node, property| {
                controls
                    .mount_control(instance, node)
                    .or_else(|| controls.part_owner(node).map(|owner| owner.control))
                    .is_some_and(|id| {
                        controls.control_owned_by(id, instance)
                            && (matches!(controls.controls[id].behavior, Behavior::Tabs(_))
                                || (controls.tree_views.contains(&id)
                                    && ((controls.controls[id].root == node
                                        && matches!(
                                            property,
                                            "row-template"
                                                | "row-height"
                                                | "row-overscan"
                                                | "row-capacity"
                                        ))
                                        || property == "part")))
                    })
            },
            |_| pending = true,
        );
        pending
    }

    fn stage(
        &mut self,
        tree: &UiTree,
        store: &mut DataStore,
        mount: &MountedBlueprint,
        settlements: &[EditSettlement],
    ) {
        let instance = mount.root_instance();
        let controls = self.controls_for_mut(mount);
        let mut pending = std::mem::take(&mut controls.value_output_work);
        let mut seen = std::mem::take(&mut controls.value_output_seen);
        let mut collect = |id| {
            if seen.insert(id) {
                pending.push(id);
            }
        };
        for &id in controls
            .pending_value_outputs
            .get(&instance)
            .into_iter()
            .flatten()
        {
            collect(id);
        }
        mount.visit_pending_binding_nodes(
            tree,
            store,
            |node, _| {
                controls
                    .mount_control(instance, node)
                    .is_some_and(|id| controls.controls[id].has_value_output)
            },
            |node| {
                if let Some(id) = controls.mount_control(instance, node) {
                    collect(id);
                }
            },
        );
        for settlement in settlements {
            if let Some(id) = controls.mount_control(instance, settlement.occupant.node) {
                collect(id);
            }
        }
        for id in pending.drain(..) {
            seen.remove(&id);
            let Some(control) = controls.controls.get(id).filter(|control| {
                control.mount_instance == Some(instance)
                    && control.has_value_output
                    && tree.occupant_id(control.root).is_some()
            }) else {
                continue;
            };
            let Some(port) = control.spec.value_port() else {
                continue;
            };
            let value = if control.secret || control.port.is_secret(store) {
                UiValue::Null
            } else {
                let applied = control.draft.as_ref().is_some_and(|draft| {
                    settlements.iter().any(|receipt| {
                        receipt.tx.0 == draft.key.tx
                            && receipt.occupant == draft.control_occupant
                            && matches!(receipt.outcome, SettlementOutcome::Applied { .. })
                    })
                });
                let authored = match &control.port {
                    ValuePort::Local(_) if control.local_edited => None,
                    ValuePort::Local(_) => port.default_prop.and_then(|name| {
                        mount.evaluate_controller_property(store, control.root, name)
                    }),
                    _ => mount.evaluate_controller_property(store, control.root, port.name),
                };
                authored
                    .filter(|value| applied || *value != control.observed)
                    .unwrap_or_else(|| control.accepted_value().clone())
            };
            mount.publish_controller_output(store, control.root, port.name, &value);
        }
        controls.value_output_work = pending;
        controls.value_output_seen = seen;
    }

    fn prepare(
        &mut self,
        tree: &UiTree,
        store: &mut DataStore,
        mount: &MountedBlueprint,
        candidate: ControllerCandidate<'_>,
        edits: &mut ControllerProjections<'_>,
    ) {
        if candidate.tag() == super::tree_view::TREE_VIEW.tag
            && !self.candidate_tree_views.contains(&mount.root_instance())
        {
            self.candidate_tree_views.push(mount.root_instance());
        }
        let controls = self.controls_for(mount);
        controls.stage_tabs_candidate(
            store,
            mount.root_instance(),
            &candidate,
            candidate.owned_parts(tree, mount),
            edits,
        );
        let Some(spec) = CONTROL_SPECS
            .iter()
            .find(|spec| spec.tag == candidate.tag())
        else {
            return;
        };
        let Some(port) = spec
            .value_port()
            .filter(|port| candidate.has_output(port.name))
        else {
            return;
        };
        let previous = candidate
            .previous()
            .and_then(|node| controls.mount_control(mount.root_instance(), node))
            .and_then(|id| controls.state(id));
        let value = if let Some(value) = candidate.property(store, port.name) {
            let read = candidate.read_binding(port.name);
            let write = candidate.write_binding(port.name);
            let same_read = |previous: &ReadPort| match previous {
                ReadPort::Literal => read.is_none(),
                ReadPort::Binding(previous) => read == Some(previous),
            };
            previous
                .filter(|control| {
                    control.observed == value
                        && match &control.port {
                            ValuePort::Local(_) => false,
                            ValuePort::Controlled { read, .. }
                            | ValuePort::AuthoredControlled { read, .. } => {
                                same_read(read) && write.is_none()
                            }
                            ValuePort::TwoWay {
                                read,
                                write: previous,
                            } => same_read(read) && write == Some(*previous),
                        }
                })
                .map_or(value, |control| control.accepted_value().clone())
        } else if let Some(previous) = previous.filter(|control| {
            control.value_state.local_edited && matches!(control.port, crate::ValuePort::Local(_))
        }) {
            previous.accepted_value().clone()
        } else if let Some(default) = port
            .default_prop
            .and_then(|name| candidate.property(store, name))
        {
            default
        } else {
            let mut behavior = Behavior::new(spec.kind);
            let properties = candidate.evaluated_properties(store);
            behavior.configure(
                |key| {
                    properties
                        .iter()
                        .rfind(|(name, _)| *name == key)
                        .map_or(UiValue::Null, |(_, value)| value.clone())
                },
                controls.timed.now(tree),
            );
            behavior.default_value()
        };
        edits.value(port.name, value);
    }

    fn has_resident_mounts(&self, mount: &MountedBlueprint, _reloading: bool) -> bool {
        let controls = self.controls_for(mount);
        self.candidate_tree_views.contains(&mount.root_instance())
            || controls
                .tree_views
                .iter()
                .any(|&id| controls.control_owned_by(id, mount.root_instance()))
    }

    fn prepare_resident_mounts(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
        mount: &MountedBlueprint,
        candidate: &ResidentMountCandidate<'_>,
    ) -> Result<SmallVec<[NodeId; 4]>, BlueprintError> {
        let instance = mount.root_instance();
        self.resident_reloads
            .retain(|(owner, _)| *owner != instance);
        self.replacement_pools
            .retain(|(owner, _)| *owner != instance);
        let plans = self
            .controls_for(mount)
            .prepare_tree_view_pool_reloads(tree, store, mount, candidate)?;
        if candidate.has_tree() {
            let replacements = self
                .controls_for(mount)
                .prepare_tree_view_pool_mounts(tree, store, mount, candidate, &plans)?;
            if !replacements.is_empty() {
                self.replacement_pools
                    .push((mount.root_instance(), replacements));
            }
        }
        let closing = plans
            .iter()
            .flat_map(TreeViewPoolReload::closing_layers)
            .collect();
        if !plans.is_empty() {
            self.resident_reloads.push((mount.root_instance(), plans));
        }
        Ok(closing)
    }

    fn publish_resident_mounts(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
        mount: &MountedBlueprint,
    ) {
        if let Some(index) = self
            .resident_reloads
            .iter()
            .position(|(instance, _)| *instance == mount.root_instance())
        {
            let (_, plans) = self.resident_reloads.swap_remove(index);
            self.controls_for_mut(mount)
                .publish_tree_view_pool_reloads(tree, store, plans);
        }
    }

    fn commit(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
        mount: &mut MountedBlueprint,
        presence: &[NodeId],
        settlements: &[EditSettlement],
    ) {
        let replacements = self
            .replacement_pools
            .iter()
            .position(|(instance, _)| *instance == mount.root_instance())
            .map(|index| self.replacement_pools.swap_remove(index).1);
        let controls = self.controls_for_mut(mount);
        let instance = mount.root_instance();
        controls.clear_pending_value_outputs(instance);
        controls.settle_published_edits(tree, store, mount, settlements);
        let mut delta = controls
            .mount_controls
            .get_mut(&instance)
            .map_or_else(MountDelta::default, |mounted| {
                std::mem::take(&mut mounted.delta)
            });
        mount.take_delta_into(store, &mut delta);
        controls.sync_closing_controls(tree, store, mount, presence);
        controls.reconcile(tree, store, mount, &delta);
        if let Some(replacements) = replacements {
            controls.publish_tree_view_pool_mounts(tree, store, mount, replacements);
        }
        controls.retire_stale_edits(tree);
        controls.settle_logical_focus(tree);
        controls.sync_tabs_mount(ControlMount::Source(mount), store, true);
        if mount.publish_resumed_bindings(tree, store) {
            let resumed = mount.take_delta(store);
            controls.reconcile(tree, store, mount, &resumed);
            for (changed, resumed) in [
                (&mut delta.spawned, resumed.spawned),
                (&mut delta.props_changed, resumed.props_changed),
                (&mut delta.removed, resumed.removed),
                (&mut delta.sessions_reset, resumed.sessions_reset),
                (&mut delta.parts_changed, resumed.parts_changed),
                (&mut delta.reordered, resumed.reordered),
                (&mut delta.dirty_parents, resumed.dirty_parents),
            ] {
                changed.extend(resumed);
                changed.sort_unstable();
                changed.dedup();
            }
            delta
                .props_changed
                .retain(|node| !delta.spawned.contains(node) && !delta.removed.contains(node));
        }
        controls.flush_tree_view_selectors(tree, store, mount);
        if delta == MountDelta::default() {
            controls.recycle_mount_delta(instance, delta);
        } else {
            self.deltas.push((instance, delta));
        }
    }
}
