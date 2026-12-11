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
    nodes: FxHashMap<NodeId, u32>,
    spawned: BTreeSet<NodeId>,
    removed: BTreeSet<NodeId>,
}

const LIVE: u32 = 1 << 31;

impl Default for ControlChanges {
    fn default() -> Self {
        Self {
            instance: InstanceId(next_id()),
            nodes: FxHashMap::default(),
            spawned: BTreeSet::new(),
            removed: BTreeSet::new(),
        }
    }
}

impl ControlChanges {
    pub(super) fn node_index(&self, node: NodeId) -> Option<usize> {
        Some((*self.nodes.get(&node)? & !LIVE) as usize)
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
        self.control_changes
            .nodes
            .iter()
            .filter_map(|(&node, &index)| (index & LIVE != 0).then_some(node))
    }

    /// Reports whether the mount currently owns an authored node for interaction.
    pub fn is_live_node(&self, node: NodeId) -> bool {
        self.live_node_index(node).is_some()
    }

    pub(super) fn node_index(&self, node: NodeId) -> Option<usize> {
        self.control_changes.node_index(node)
    }

    pub(super) fn live_node_index(&self, node: NodeId) -> Option<usize> {
        let index = *self.control_changes.nodes.get(&node)?;
        (index & LIVE != 0).then_some((index & !LIVE) as usize)
    }

    /// Returns the tag of a node available for controller attachment.
    pub fn live_tag(&self, node: NodeId) -> Option<&str> {
        Some(self.nodes.get(self.live_node_index(node)?)?.tag.as_str())
    }

    /// Returns the authored part name of a node available for controller attachment.
    pub fn live_part(&self, node: NodeId) -> Option<&str> {
        self.nodes
            .get(self.live_node_index(node)?)?
            .part_name
            .as_deref()
    }

    /// Returns the part role a live `wraps headless::*` control root declares for itself.
    pub fn live_self_part(&self, node: NodeId) -> Option<&str> {
        self.nodes
            .get(self.live_node_index(node)?)?
            .self_part
            .as_deref()
    }

    pub(super) fn record_control_node(&mut self, node: NodeId, index: usize, live: bool) {
        let changes = &mut self.control_changes;
        let entry = index as u32 | if live { LIVE } else { 0 };
        let was_live = changes
            .nodes
            .insert(node, entry)
            .is_some_and(|old| old & LIVE != 0);
        if live == was_live {
            return;
        }
        if live {
            if changes.removed.remove(&node) {
                self.changed_parts.insert(node);
                self.reset_sessions.insert(node);
            } else {
                changes.spawned.insert(node);
            }
        } else {
            changes.spawned.remove(&node);
            changes.removed.insert(node);
        }
    }

    pub(super) fn reindex_nodes(&mut self) {
        let nodes = &mut self.control_changes.nodes;
        for (index, node) in self.nodes.iter().enumerate() {
            let entry = nodes.entry(node.node).or_default();
            *entry = (*entry & LIVE) | index as u32;
        }
    }

    #[cfg(feature = "source")]
    pub(super) fn clear_control_nodes(&mut self) {
        self.control_changes.nodes.clear();
        self.control_changes.spawned.clear();
        self.control_changes.removed.clear();
    }

    pub(super) fn inherit_control_changes(
        &mut self,
        previous: &mut Self,
        managed: &BTreeSet<NodeId>,
    ) {
        std::mem::swap(&mut self.control_changes, &mut previous.control_changes);
        let changes = &mut self.control_changes;
        changes.nodes.retain(|node, index| {
            if managed.contains(node) {
                return true;
            }
            changes.spawned.remove(node);
            if *index & LIVE != 0 {
                changes.removed.insert(*node);
            }
            false
        });
        self.reindex_nodes();
        self.changed_properties
            .extend(previous.changed_properties.drain());
        self.changed_parts.append(&mut previous.changed_parts);
        self.reset_sessions.append(&mut previous.reset_sessions);
    }

    /// Drains coalesced attachment and property changes in node ID order.
    pub fn take_delta(&mut self) -> MountDelta {
        let changes = &mut self.control_changes;
        let spawned = std::mem::take(&mut changes.spawned);
        let surviving = |node: &NodeId| {
            changes
                .nodes
                .get(node)
                .is_some_and(|index| index & LIVE != 0)
                && !spawned.contains(node)
        };
        let mut props_changed: Vec<_> = self.changed_properties.drain().filter(surviving).collect();
        props_changed.sort_unstable();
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
