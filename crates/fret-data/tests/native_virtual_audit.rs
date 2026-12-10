use std::{ops::Range, sync::Arc};

use fret_core::{NodeId, NodeKind, UiTree};
use fret_data::{
    DataStore, UiValue, ValueKey, parse_blueprint,
    patch::{
        CustomTagSpec, MountOptions, MountedBlueprint, VirtualAdapterError, VirtualAdapters,
        VirtualAxis, VirtualAxisSize, VirtualAxisWindow, VirtualItemKey, VirtualKeyOracle,
        VirtualRevision, VirtualWindowItem, VirtualWindowSnapshot,
    },
};

#[derive(Debug)]
struct Keys(VirtualRevision, Vec<u64>);

impl VirtualKeyOracle for Keys {
    fn revision(&self) -> VirtualRevision {
        self.0
    }

    fn key_at(
        &self,
        revision: VirtualRevision,
        axis: VirtualAxis,
        index: usize,
    ) -> Result<Option<ValueKey>, VirtualAdapterError> {
        assert_eq!((revision, axis), (self.0, VirtualAxis::Row));
        Ok(self.1.get(index).copied().map(ValueKey::U64))
    }

    fn index_of(
        &self,
        revision: VirtualRevision,
        axis: VirtualAxis,
        key: &ValueKey,
    ) -> Result<Option<usize>, VirtualAdapterError> {
        assert_eq!((revision, axis), (self.0, VirtualAxis::Row));
        Ok(self
            .1
            .iter()
            .position(|value| ValueKey::U64(*value) == *key))
    }
}

fn window(
    generation: u64,
    revision: u64,
    keys: Range<u64>,
    visible: Range<usize>,
    sticky: Vec<usize>,
    pinned: Vec<usize>,
) -> VirtualWindowSnapshot {
    let revision = VirtualRevision {
        generation,
        revision,
    };
    let keys: Vec<_> = keys.collect();
    let rows = VirtualAxisWindow {
        count: keys.len(),
        visible,
        sticky,
        pinned,
        sizes: VirtualAxisSize::Fixed(20.0),
    };
    let items = keys
        .iter()
        .enumerate()
        .map(|(row, &key)| VirtualWindowItem {
            row,
            column: None,
            value: UiValue::I64(i64::try_from(key).unwrap()),
            fields: vec![],
        });
    VirtualWindowSnapshot::new(
        revision,
        Arc::new(Keys(revision, keys.clone())),
        rows,
        None,
        items,
    )
    .unwrap()
}

fn mount(snapshot: VirtualWindowSnapshot) -> (UiTree, DataStore, MountedBlueprint) {
    let mut adapters = VirtualAdapters::default();
    adapters.insert("rows", snapshot).unwrap();
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mounted = parse_blueprint(
        r#"@fret(1)
extern readonly rows: VirtualAdapter<Int>
export component Main() {
    native_viewport &viewport {
        for item, _index in @virtual(rows, extent: 20dp, capacity: 32, overscan: 0) {
            text(f"{item}")
        }
    }
}
"#,
    )
    .unwrap()
    .compile(&[CustomTagSpec::new("native_viewport", &[])])
    .unwrap()
    .mount_with_virtual_adapters(
        &mut tree,
        &mut store,
        "Main",
        MountOptions::default(),
        adapters,
    )
    .unwrap();
    (tree, store, mounted)
}

fn rows(tree: &UiTree, viewport: NodeId) -> Vec<(u64, NodeId)> {
    tree.children(viewport)
        .iter()
        .filter_map(|&id| Some((tree.text_content(id)?.as_str().parse().unwrap(), id)))
        .collect()
}

#[test]
fn full_window_counts_all_mandatory_bands_by_unique_occupant() {
    let (mut tree, mut store, mut mounted) = mount(window(1, 1, 0..33, 0..32, vec![], vec![]));
    let viewport = mounted.named_node("viewport").unwrap();
    assert!(mounted.is_host_container(viewport));
    let child = tree
        .spawn_child(viewport, NodeKind::Box, Default::default())
        .unwrap();
    let occupant = tree.occupant_id(child).unwrap();
    let initial = rows(&tree, viewport);
    assert_eq!(
        initial.iter().map(|&(key, _)| key).collect::<Vec<_>>(),
        (0..32).collect::<Vec<_>>()
    );
    let overlap = mounted
        .lease_virtual_key("rows", VirtualItemKey::Row(ValueKey::U64(7)))
        .unwrap()
        .unwrap();
    let offscreen = mounted
        .lease_virtual_key("rows", VirtualItemKey::Row(ValueKey::U64(32)))
        .unwrap()
        .unwrap();
    assert_eq!(
        mounted
            .resolve_virtual_key_lease("rows", &offscreen)
            .unwrap(),
        Some((32, None))
    );

    mounted
        .set_virtual_adapter(
            "rows",
            window(1, 2, 0..33, 0..32, vec![7], vec![7])
                .with_persisted_keys([overlap.clone(), overlap.clone()]),
        )
        .unwrap();
    mounted.flush(&mut tree, &mut store).unwrap();
    assert_eq!(rows(&tree, viewport), initial);

    mounted
        .set_virtual_adapter(
            "rows",
            window(1, 3, 0..33, 0..32, vec![7], vec![7])
                .with_persisted_keys([overlap.clone(), offscreen.clone()]),
        )
        .unwrap();
    let error = mounted.flush(&mut tree, &mut store).unwrap_err();
    assert!(
        error
            .message
            .contains("virtual adapter window exceeds its budget"),
        "{error}"
    );
    assert_eq!(rows(&tree, viewport), initial);
    assert!(occupant.is_live_in(&tree));

    mounted
        .set_virtual_adapter(
            "rows",
            window(1, 4, 0..33, 0..31, vec![7, 32], vec![32])
                .with_persisted_keys([offscreen, overlap]),
        )
        .unwrap();
    mounted.flush(&mut tree, &mut store).unwrap();
    let published = rows(&tree, viewport);
    assert_eq!(&published[..31], &initial[..31]);
    assert_eq!(published.len(), 32);
    assert_eq!(published[31].0, 32);
    assert!(tree.kind(initial[31].1).is_none());
    assert_eq!(tree.parent(child), Some(viewport));
    assert!(occupant.is_live_in(&tree));
}

#[test]
fn filtered_provider_keys_cannot_resume_old_pins_or_reveal_requests() {
    let (mut tree, mut store, mut mounted) = mount(window(1, 1, 0..3, 1..2, vec![], vec![]));
    let viewport = mounted.named_node("viewport").unwrap();
    let key = VirtualItemKey::Row(ValueKey::U64(0));
    let original = mounted
        .lease_virtual_key("rows", key.clone())
        .unwrap()
        .unwrap();
    let visible = rows(&tree, viewport);
    assert_eq!(visible.len(), 1);
    assert_eq!(visible[0].0, 1);
    mounted
        .set_virtual_adapter(
            "rows",
            window(1, 2, 0..3, 1..2, vec![], vec![]).with_persisted_keys([original.clone()]),
        )
        .unwrap();
    mounted.flush(&mut tree, &mut store).unwrap();
    let pinned = rows(&tree, viewport);
    assert_eq!(pinned.len(), 2);
    assert_eq!(pinned[0].0, 0);
    assert_eq!(pinned[1], visible[0]);

    // A staged filter revokes the request before a flush or another producer revision.
    mounted
        .set_virtual_adapter(
            "rows",
            window(1, 3, 1..3, 0..1, vec![], vec![]).with_persisted_keys([original.clone()]),
        )
        .unwrap();
    assert_eq!(
        mounted
            .resolve_virtual_key_lease("rows", &original)
            .unwrap(),
        None
    );
    mounted
        .set_virtual_adapter(
            "rows",
            window(1, 4, 0..3, 1..2, vec![], vec![]).with_persisted_keys([original.clone()]),
        )
        .unwrap();
    mounted.flush(&mut tree, &mut store).unwrap();
    assert_eq!(rows(&tree, viewport), visible);
    assert!(tree.kind(pinned[0].1).is_none());
    assert_eq!(
        mounted
            .resolve_virtual_key_lease("rows", &original)
            .unwrap(),
        None
    );
    let fresh = mounted
        .lease_virtual_key("rows", key.clone())
        .unwrap()
        .unwrap();
    assert_eq!(
        mounted.resolve_virtual_key_lease("rows", &fresh).unwrap(),
        Some((0, None))
    );

    mounted
        .set_virtual_adapter(
            "rows",
            window(2, 1, 0..3, 1..2, vec![], vec![]).with_persisted_keys([fresh.clone()]),
        )
        .unwrap();
    assert_eq!(
        mounted.resolve_virtual_key_lease("rows", &fresh).unwrap(),
        None
    );
    mounted.flush(&mut tree, &mut store).unwrap();
    let published = rows(&tree, viewport);
    assert_eq!(published.len(), 1);
    assert_eq!(published[0].0, 1);
    assert!(tree.kind(visible[0].1).is_none());
    assert_eq!(
        mounted
            .lease_virtual_key("rows", key)
            .unwrap()
            .unwrap()
            .provider_generation(),
        2
    );
    assert_eq!(
        mounted.resolve_virtual_key_lease("rows", &fresh).unwrap(),
        None
    );
}
