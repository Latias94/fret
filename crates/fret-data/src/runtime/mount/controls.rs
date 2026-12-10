//! Controller attachment metadata for a verified mount.

use std::collections::BTreeSet;

use fret_core::UiTree;
use fret_core::input::{CueSpec, HapticKind};
use fret_loader::blake3_64;
use rustc_hash::FxHashMap;

use super::{BundleError, DataStore, MountedBundle, NodeId};
use crate::{
    patch::{InstanceId, MountDelta, TagSpec},
    store::next_id,
};

pub(super) struct ControlChanges {
    instance: InstanceId,
    live: FxHashMap<NodeId, usize>,
    spawned: BTreeSet<NodeId>,
    removed: BTreeSet<NodeId>,
}

impl Default for ControlChanges {
    fn default() -> Self {
        Self {
            instance: InstanceId(next_id()),
            live: FxHashMap::default(),
            spawned: BTreeSet::new(),
            removed: BTreeSet::new(),
        }
    }
}

impl MountedBundle {
    /// Identifies this attachment across structural updates and compatible reloads.
    pub fn root_instance(&self) -> InstanceId {
        self.control_changes.instance
    }

    /// Validates the live tree and store that own this mount.
    pub fn check_control_owner(&self, tree: &UiTree, store: &DataStore) -> Result<(), BundleError> {
        self.check_owner(tree, store)
    }

    /// Enumerates authored nodes available for controller attachment, excluding exit snapshots.
    pub fn live_nodes(&self) -> impl Iterator<Item = NodeId> + '_ {
        self.control_changes.live.keys().copied()
    }

    /// Reports whether the mount currently owns an authored node for interaction.
    pub fn is_live_node(&self, node: NodeId) -> bool {
        self.control_changes.live.contains_key(&node)
    }

    #[cfg(feature = "source")]
    pub(super) fn live_node_index(&self, node: NodeId) -> Option<usize> {
        self.control_changes.live.get(&node).copied()
    }

    /// Returns the tag of a node available for controller attachment.
    pub fn live_tag(&self, node: NodeId) -> Option<&str> {
        Some(
            self.nodes
                .get(*self.control_changes.live.get(&node)?)?
                .tag
                .as_str(),
        )
    }

    /// Returns the authored part name of a node available for controller attachment.
    pub fn live_part(&self, node: NodeId) -> Option<&str> {
        self.nodes
            .get(*self.control_changes.live.get(&node)?)?
            .part_name
            .as_deref()
    }

    /// Returns the part role a live `wraps headless::*` control root declares for itself.
    pub fn live_self_part(&self, node: NodeId) -> Option<&str> {
        self.nodes
            .get(*self.control_changes.live.get(&node)?)?
            .self_part
            .as_deref()
    }

    pub(super) fn record_control_node(&mut self, node: NodeId, index: usize, live: bool) {
        let changes = &mut self.control_changes;
        if live {
            if let Some(existing) = changes.live.get_mut(&node) {
                *existing = index;
                return;
            }
            changes.live.insert(node, index);
            if changes.removed.remove(&node) {
                self.changed_parts.insert(node);
                self.reset_sessions.insert(node);
            } else {
                changes.spawned.insert(node);
            }
        } else if changes.live.remove(&node).is_some() {
            changes.spawned.remove(&node);
            changes.removed.insert(node);
        }
    }

    pub(super) fn inherit_control_changes(
        &mut self,
        previous: &mut Self,
        managed: &BTreeSet<NodeId>,
    ) {
        std::mem::swap(&mut self.control_changes, &mut previous.control_changes);
        let changes = &mut self.control_changes;
        changes.live.retain(|node, _| {
            if managed.contains(node) {
                return true;
            }
            changes.spawned.remove(node);
            changes.removed.insert(*node);
            false
        });
        self.changed_properties
            .append(&mut previous.changed_properties);
        self.changed_parts.append(&mut previous.changed_parts);
        self.reset_sessions.append(&mut previous.reset_sessions);
    }

    /// Drains coalesced attachment and property changes in node ID order.
    pub fn take_delta(&mut self) -> MountDelta {
        let changes = &mut self.control_changes;
        let spawned = std::mem::take(&mut changes.spawned);
        let surviving = |node: &NodeId| changes.live.contains_key(node) && !spawned.contains(node);
        let props_changed = std::mem::take(&mut self.changed_properties)
            .into_iter()
            .filter(surviving)
            .collect();
        let parts_changed = std::mem::take(&mut self.changed_parts)
            .into_iter()
            .filter(surviving)
            .collect();
        let sessions_reset = std::mem::take(&mut self.reset_sessions)
            .into_iter()
            .filter(surviving)
            .collect();
        MountDelta {
            spawned: spawned.into_iter().collect(),
            removed: std::mem::take(&mut changes.removed).into_iter().collect(),
            props_changed,
            parts_changed,
            sessions_reset,
            ..Default::default()
        }
    }

    /// Returns the host's tag descriptors used to admit this bundle.
    pub fn registered_tags(&self) -> &[TagSpec] {
        &self.tags
    }

    /// Resolves the verified cue asset and optional haptic configured on a controller.
    pub fn authored_cue(&self, store: &DataStore, node: NodeId) -> Option<CueSpec> {
        let asset = self.active_property(store, node, "cue_asset")?.as_u64()?;
        let cue = self.bundle.cue_id(u32::try_from(asset).ok()?)?;
        let haptic = self.active_property(store, node, "cue_haptic");
        let haptic = [
            ("light", HapticKind::Light),
            ("medium", HapticKind::Medium),
            ("heavy", HapticKind::Heavy),
            ("selection", HapticKind::Selection),
            ("success", HapticKind::Success),
            ("warning", HapticKind::Warning),
            ("error", HapticKind::Error),
        ]
        .into_iter()
        .find_map(|(name, kind)| {
            let value = haptic?;
            (value.as_str() == Some(name) || value.as_u64() == Some(blake3_64(name.as_bytes())))
                .then_some(kind)
        })
        .unwrap_or_default();
        Some(CueSpec {
            cue,
            haptic,
            param: None,
        })
    }
}
