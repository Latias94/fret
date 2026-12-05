use std::{collections::BTreeMap, sync::PoisonError};

use rustc_hash::FxHashSet;
use serde::{Deserialize, Serialize};
use smol_str::SmolStr;

use super::{DataStore, PathState};
use crate::value::{PathId, PathInterner, PathOrigin, UiValue, token_path, value_is_finite};

/// A serializable copy of initialized public source values, keyed by qualified path name.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DataSnapshot {
    paths: BTreeMap<SmolStr, SnapshotEntry>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct SnapshotEntry {
    origin: SnapshotOrigin,
    value: UiValue,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
enum SnapshotOrigin {
    Host,
    Local,
    MountedLocal,
}

impl SnapshotOrigin {
    fn path_origin(self) -> PathOrigin {
        match self {
            Self::Host => PathOrigin::Host,
            Self::Local | Self::MountedLocal => PathOrigin::Local,
        }
    }
}

impl DataStore {
    /// Captures named host and local sources. Omits secret paths, computed values, tokens,
    /// assets, synthetic projections, and local state owned by recycled rows.
    pub fn snapshot(&self) -> DataSnapshot {
        let excluded = self.snapshot_exclusions();
        let paths = self
            .state
            .interner
            .entries()
            .filter_map(|(index, path, name)| {
                let slot = &self.state.paths[index];
                if !slot.initialized || excluded.contains(&path) {
                    return None;
                }
                let origin = self.snapshot_origin(path, slot)?;
                let value = self.state.values[index].clone();
                Some((name.into(), SnapshotEntry { origin, value }))
            })
            .collect();
        DataSnapshot { paths }
    }

    /// Restores compatible public sources and returns the number of changed values.
    /// Mount the destination before restoring mount-owned state. A stable mount namespace
    /// addresses mount-level state across mounts. Generated instance names address live state.
    /// Writes retain the destination's origin, privacy, and type contracts and notify readers.
    pub fn hydrate(&mut self, snapshot: &DataSnapshot) -> usize {
        self.reap_dropped_mounts();
        let excluded = self.snapshot_exclusions();
        let mut changed = 0;
        for (name, entry) in &snapshot.paths {
            let origin = entry.origin.path_origin();
            let path = if let Some(path) = self.find_path(name) {
                let destination = self
                    .slot(path)
                    .and_then(|slot| self.snapshot_origin(path, slot));
                if excluded.contains(&path)
                    || destination.map(SnapshotOrigin::path_origin) != Some(origin)
                {
                    continue;
                }
                path
            } else {
                if entry.origin == SnapshotOrigin::MountedLocal
                    || token_path(name)
                    || !value_is_finite(&entry.value)
                {
                    continue;
                }
                self.path_with_origin(name, origin)
            };
            changed += usize::from(self.set_source(path, entry.value.clone()));
        }
        changed
    }

    fn snapshot_origin(&self, path: PathId, slot: &PathState) -> Option<SnapshotOrigin> {
        if self.is_diagnostic_redacted(path)
            || slot.computed.is_some()
            || self.state.projection_parent(path).is_some()
        {
            return None;
        }
        match slot.origin {
            PathOrigin::Host => Some(SnapshotOrigin::Host),
            PathOrigin::Local if PathInterner::temporary_since(path, 0) => {
                Some(SnapshotOrigin::MountedLocal)
            }
            PathOrigin::Local => Some(SnapshotOrigin::Local),
            PathOrigin::Token | PathOrigin::Asset => None,
        }
    }

    fn snapshot_exclusions(&self) -> FxHashSet<PathId> {
        let dropped = self
            .dropped_mounts
            .queue
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let dropped_mounts = dropped
            .iter()
            .filter_map(|(token, _)| self.mounts.get(token));
        let pooled_mounts = self.mounts.values().filter(|mount| mount.pooled);
        dropped_mounts
            .chain(pooled_mounts)
            .flat_map(|mount| {
                mount
                    .owned_paths
                    .iter()
                    .chain(&mount.sources.definitions.state)
            })
            .copied()
            .collect()
    }
}
