use fret_core::{NodeId, UiTree};
use fret_data::{DataStore, UiValue, patch::MountedBlueprint};

pub(crate) fn seed_externs(store: &mut DataStore, source: &str, values: &[(&str, UiValue)]) {
    for (name, value) in values {
        let declaration = format!("extern {name}:");
        if source.lines().any(|line| line.starts_with(&declaration)) {
            let path = store.path(name);
            if store.get(path) != Some(value) {
                assert!(
                    store.set(path, value.clone()),
                    "could not initialize {name}"
                );
            }
        }
    }
}

pub(crate) fn matches_key(
    tree: &UiTree,
    store: &DataStore,
    mount: &MountedBlueprint,
    node: NodeId,
    key: &str,
) -> bool {
    tree.key(node) == Some(key)
        || mount
            .active_prop(store, node, "key")
            .as_ref()
            .and_then(UiValue::as_str)
            == Some(key)
}

pub(crate) fn find_by_key(
    tree: &UiTree,
    store: &DataStore,
    mount: &MountedBlueprint,
    root: NodeId,
    key: &str,
) -> Option<NodeId> {
    tree.kind(root)?;
    let mut pending: smallvec::SmallVec<[NodeId; 16]> = smallvec::smallvec![root];
    while let Some(node) = pending.pop() {
        if matches_key(tree, store, mount, node, key) {
            return Some(node);
        }
        pending.extend(tree.children(node).iter().rev().copied());
    }
    None
}
