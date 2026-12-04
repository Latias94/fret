use fret_core::{NodeId, UiTree, behaviors::MountTimer};
use rustc_hash::FxHashMap;
use std::collections::hash_map::Keys;

use crate::ControlId;

/// A scheduled controller holds one timer slot until it leaves the active set.
#[derive(Debug, Default)]
pub(super) struct TimedControls(FxHashMap<ControlId, Option<MountTimer>>);

impl TimedControls {
    pub(super) fn insert(&mut self, tree: &UiTree, id: ControlId, owner: NodeId) -> bool {
        use std::collections::hash_map::Entry;
        if let Entry::Vacant(entry) = self.0.entry(id) {
            let Ok(reservation) = tree.reserve_mount_timer(owner) else {
                return false;
            };
            entry.insert(reservation);
        }
        true
    }

    /// Each expiring toast carries its own reservation. The deck advances them in one step.
    pub(super) fn schedule_toast_deck(&mut self, id: ControlId) {
        self.0.entry(id).or_insert(None);
    }

    pub(super) fn remove(&mut self, id: &ControlId) {
        self.0.remove(id);
    }

    pub(super) fn retain(&mut self, mut keep: impl FnMut(&ControlId) -> bool) {
        self.0.retain(|id, _| keep(id));
    }

    pub(super) fn iter(&self) -> Keys<'_, ControlId, Option<MountTimer>> {
        self.0.keys()
    }

    pub(super) fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}
