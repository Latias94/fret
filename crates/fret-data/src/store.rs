//! Fine-grained reactive [`DataStore`] (`ADR-0002`).
//!
//! `P2-U1` expands this module with static-DAG topological `flush`, `PathOrigin::Local`
//! auto-apply, O(1) value-indexed selector fanout, and O(k) swap-remove reverse unsubscription.

use fret_core::NodeId;

use crate::value::{PathId, PathInterner, PathOrigin, UiValue};

/// Fine-grained property store returning exact subscribed [`NodeId`]s on value mutation.
#[derive(Debug, Default)]
pub struct DataStore {
    interner: PathInterner,
    origins: Vec<PathOrigin>,
    values: Vec<UiValue>,
    subscribers: Vec<Vec<NodeId>>,
}

impl DataStore {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn path(&mut self, path: &str) -> PathId {
        self.path_with_origin(path, PathOrigin::Host)
    }

    pub fn path_with_origin(&mut self, path: &str, origin: PathOrigin) -> PathId {
        let id = self.interner.intern(path);
        let idx = id.0 as usize;
        if self.values.len() <= idx {
            self.origins.resize(idx + 1, origin);
            self.values.resize(idx + 1, UiValue::Null);
            self.subscribers.resize_with(idx + 1, Vec::new);
        }
        id
    }

    pub fn origin(&self, id: PathId) -> Option<PathOrigin> {
        self.origins.get(id.0 as usize).copied()
    }

    pub fn resolve_path(&self, id: PathId) -> Option<&str> {
        self.interner.resolve(id)
    }

    pub fn subscribe(&mut self, path: PathId, node: NodeId) {
        if let Some(subs) = self.subscribers.get_mut(path.0 as usize)
            && !subs.contains(&node)
        {
            subs.push(node);
        }
    }

    pub fn unsubscribe_node(&mut self, node: NodeId) {
        for subs in &mut self.subscribers {
            subs.retain(|&n| n != node);
        }
    }

    pub fn get(&self, path: PathId) -> Option<&UiValue> {
        self.values.get(path.0 as usize)
    }

    /// Updates a path value and returns the exact subscribed nodes ONLY when the value changed.
    pub fn set(&mut self, path: PathId, value: UiValue) -> &[NodeId] {
        let idx = path.0 as usize;
        let Some(slot) = self.values.get_mut(idx) else {
            return &[];
        };
        if *slot == value {
            return &[];
        }
        *slot = value;
        self.subscribers.get(idx).map_or(&[], Vec::as_slice)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use fret_core::{NodeKind, NodeStyle, UiTree};

    #[test]
    fn data_store_dirties_only_exact_subscribers_on_change() {
        let mut tree = UiTree::new();
        let hp_node = tree.spawn(NodeKind::Box, NodeStyle::default());
        let mp_node = tree.spawn(NodeKind::Box, NodeStyle::default());

        let mut store = DataStore::new();
        let hp_path = store.path("player.hp_ratio");
        let mp_path = store.path_with_origin("ui.tab", PathOrigin::Local);
        store.subscribe(hp_path, hp_node);
        store.subscribe(mp_path, mp_node);

        assert_eq!(store.origin(hp_path), Some(PathOrigin::Host));
        assert_eq!(store.origin(mp_path), Some(PathOrigin::Local));
        assert_eq!(store.set(hp_path, UiValue::F64(0.75)), &[hp_node]);
        assert!(store.set(hp_path, UiValue::F64(0.75)).is_empty());
        assert_eq!(store.set(mp_path, UiValue::F64(0.50)), &[mp_node]);
    }
}
