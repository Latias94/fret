use fret_core::{ChangeSource, EditPhase, NodeId, PathId, UiAction, UiTree, UiValue};
use fret_data::{DataStore, store::StoreId};

use super::{Primitive, Widgets};

#[derive(Debug, Copy, Clone, Hash, PartialEq, Eq)]
pub(super) enum ValueSlot {
    Value,
    Selection,
    Expanded,
    Open,
}

#[derive(Debug)]
pub(super) struct StoreValue {
    path: PathId,
    seen: Option<(StoreId, u64)>,
}

impl Widgets {
    pub(super) fn track_value(&mut self, node: NodeId, path: Option<PathId>) {
        self.track_slot(node, ValueSlot::Value, path);
    }

    pub(super) fn track_slot(&mut self, node: NodeId, slot: ValueSlot, path: Option<PathId>) {
        let key = (node, slot);
        if let Some(path) = path {
            if self
                .store_values
                .get(&key)
                .is_none_or(|value| value.path != path)
            {
                self.store_values
                    .insert(key, StoreValue { path, seen: None });
            }
        } else {
            self.store_values.remove(&key);
        }
    }

    pub(super) fn forget_store_values(&mut self, node: NodeId) {
        for slot in SLOTS {
            self.store_values.remove(&(node, slot));
        }
    }

    pub(super) fn invalidate_store_edits(&mut self, tree: &UiTree, from: usize) {
        for action in tree.pending_actions().get(from..).into_iter().flatten() {
            if let UiAction::SetPath {
                source,
                path,
                phase: EditPhase::Commit | EditPhase::Cancel,
                ..
            } = action
            {
                for slot in SLOTS {
                    if let Some(value) = self
                        .store_values
                        .get_mut(&(*source, slot))
                        .filter(|value| value.path == *path)
                    {
                        value.seen = None;
                    }
                }
            }
        }
    }

    /// Synchronizes model revisions without disturbing an active edit or capture.
    pub fn sync_store(&mut self, tree: &mut UiTree, store: &DataStore) {
        if !self.owns_tree(tree) || self.store_values.is_empty() {
            return;
        }
        self.cancel_interrupted_number(tree);
        let mut tracked = std::mem::take(&mut self.store_values);
        tracked.retain(|&(node, slot), value| {
            if tree.kind(node).is_none() {
                return false;
            }
            if let Some(revision) = store.revision(value.path) {
                let stamp = (store.id(), revision);
                if value.seen != Some(stamp) {
                    let next = store.public_value(value.path);
                    if next.is_none() {
                        self.cancel_number(tree, node, ChangeSource::Programmatic);
                        let _ = tree.cancel_text_editing(node);
                    }
                    let next = next.unwrap_or(&UiValue::Null);
                    let applied = match slot {
                        ValueSlot::Value => {
                            self.set_menu_item_value(tree, node, next)
                                || self.apply_value(tree, node, next.clone())
                        }
                        ValueSlot::Selection => self.set_tree_selection_value(tree, node, next),
                        ValueSlot::Expanded => self.set_tree_expanded_value(tree, node, next),
                        ValueSlot::Open => {
                            self.apply_modal_value(tree, node, *next == UiValue::Bool(true))
                        }
                    };
                    if applied {
                        value.seen = Some(stamp);
                    }
                }
            }
            true
        });
        self.store_values = tracked;
    }
}

pub(super) const SLOTS: [ValueSlot; 4] = [
    ValueSlot::Value,
    ValueSlot::Selection,
    ValueSlot::Expanded,
    ValueSlot::Open,
];

impl Primitive {
    pub(super) fn value_path(&self) -> Option<PathId> {
        match self {
            Self::TextInput { binding, .. } => binding.map(|binding| binding.path),
            Self::DragNumber(config) => config.path,
            Self::Toggle(config) => config.path,
            Self::Dropdown(config) => config.path,
            Self::Tabs(config) => config.path,
            Self::Slider(config) => config.path,
            Self::SplitPane(config) => config.path,
            Self::ScrollBar(config) => config.source.path(),
            _ => None,
        }
    }
}
