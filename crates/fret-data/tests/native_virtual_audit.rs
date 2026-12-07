use std::{ops::Range, sync::Arc};

use fret_core::UiTree;
use fret_data::{
    DataStore, UiValue, ValueKey, parse_blueprint,
    patch::{
        CustomTagSpec, MountOptions, VirtualAdapterError, VirtualAdapters, VirtualAxis,
        VirtualAxisSize, VirtualAxisWindow, VirtualItemKey, VirtualKeyOracle, VirtualRevision,
        VirtualWindowItem, VirtualWindowSnapshot,
    },
    schema::{AdapterDescriptor, AdapterTopology},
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
            value: UiValue::U64(key),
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

fn descriptors() -> Vec<AdapterDescriptor> {
    vec![AdapterDescriptor {
        id: "native.rows".into(),
        viewport: "root".into(),
        topology: AdapterTopology::Fixed,
        dimensions: 1,
        capacity: 32,
        row_type: Some("U64".into()),
        cell_type: None,
        writable_fields: Default::default(),
        reset: "native.reset".into(),
        lease: "native.lease".into(),
    }]
}

fn mount(
    capacity: usize,
    snapshot: VirtualWindowSnapshot,
) -> (UiTree, DataStore, fret_data::patch::MountedBlueprint) {
    let source = r#"@fret(1)
    template Main {
        native_viewport @virtual(adapter: "native.rows") {
            key: "viewport"
            for row @virtual(adapter: "native.rows", capacity: CAPACITY) { box {} }
        }
    }
    "#;
    let program = parse_blueprint(&source.replace("CAPACITY", &capacity.to_string()))
        .unwrap()
        .compile(&[CustomTagSpec::new("native_viewport", &[])
            .with_adapters(descriptors)
            .with_projected_contract("audit", 1)])
        .unwrap();
    let mut adapters = VirtualAdapters::default();
    adapters.insert("native.rows", snapshot).unwrap();
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mounted = program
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

#[test]
fn full_window_counts_all_mandatory_bands_by_unique_occupant() {
    let (mut tree, mut store, mut mounted) = mount(32, window(1, 1, 0..33, 0..32, vec![], vec![]));
    let viewport = tree.children(mounted.root())[0];
    let previously_visible = tree.children(viewport).to_vec();
    let overlap = mounted
        .lease_virtual_key("native.rows", VirtualItemKey::Row(ValueKey::U64(7)))
        .unwrap()
        .unwrap();
    let offscreen = mounted
        .lease_virtual_key("native.rows", VirtualItemKey::Row(ValueKey::U64(32)))
        .unwrap()
        .unwrap();
    assert_eq!(
        mounted
            .resolve_virtual_key_lease("native.rows", &offscreen)
            .unwrap(),
        Some((32, None))
    );

    // The same row is visible, sticky, pinned for editing/capture, and persisted twice.
    mounted
        .set_virtual_adapter(
            "native.rows",
            window(1, 2, 0..33, 0..32, vec![7], vec![7])
                .with_persisted_keys([overlap.clone(), overlap.clone()]),
        )
        .unwrap();
    mounted.flush(&mut tree, &mut store).unwrap();
    assert_eq!(tree.children(viewport), previously_visible);
    let published = mounted
        .virtual_viewport_snapshot(viewport)
        .unwrap()
        .as_window()
        .unwrap();
    assert_eq!(
        published.persisted_keys().collect::<Vec<_>>(),
        vec![overlap.key()]
    );
    let occupant = mounted
        .virtual_row_lease(&tree, previously_visible[7])
        .unwrap();

    mounted
        .set_virtual_adapter(
            "native.rows",
            window(1, 3, 0..33, 0..32, vec![7], vec![7])
                .with_persisted_keys([overlap.clone(), offscreen.clone()]),
        )
        .unwrap();
    let error = mounted.flush(&mut tree, &mut store).unwrap_err();
    assert!(
        error.message.contains("virtual window exceeds capacity"),
        "{error}"
    );
    assert_eq!(tree.children(viewport), previously_visible);
    assert!(mounted.accepts_virtual_row_lease(&tree, occupant));
    assert_eq!(
        mounted
            .virtual_viewport_snapshot(viewport)
            .unwrap()
            .revision(),
        2
    );

    mounted
        .set_virtual_adapter(
            "native.rows",
            window(1, 4, 0..33, 0..31, vec![7, 32], vec![32])
                .with_persisted_keys([offscreen.clone(), overlap]),
        )
        .unwrap();
    mounted.flush(&mut tree, &mut store).unwrap();
    assert_eq!(tree.children(viewport).len(), 32);
    let last = tree.children(viewport)[31];
    assert_eq!(mounted.virtual_item_key(&tree, last), Some(offscreen.key()));
    assert!(mounted.accepts_virtual_row_lease(&tree, occupant));
}

#[test]
fn filtered_provider_keys_cannot_resume_old_pins_or_reveal_requests() {
    let (mut tree, mut store, mut mounted) = mount(2, window(1, 1, 0..3, 1..2, vec![], vec![]));
    let viewport = tree.children(mounted.root())[0];
    let key = VirtualItemKey::Row(ValueKey::U64(0));
    let original = mounted
        .lease_virtual_key("native.rows", key.clone())
        .unwrap()
        .unwrap();
    mounted
        .set_virtual_adapter(
            "native.rows",
            window(1, 2, 0..3, 1..2, vec![], vec![]).with_persisted_keys([original.clone()]),
        )
        .unwrap();
    mounted.flush(&mut tree, &mut store).unwrap();
    assert_eq!(tree.children(viewport).len(), 2);

    // A staged filter revokes the request before a flush or another producer revision.
    mounted
        .set_virtual_adapter(
            "native.rows",
            window(1, 3, 1..3, 0..1, vec![], vec![]).with_persisted_keys([original.clone()]),
        )
        .unwrap();
    assert_eq!(
        mounted
            .resolve_virtual_key_lease("native.rows", &original)
            .unwrap(),
        None
    );
    mounted
        .set_virtual_adapter(
            "native.rows",
            window(1, 4, 0..3, 1..2, vec![], vec![]).with_persisted_keys([original.clone()]),
        )
        .unwrap();
    mounted.flush(&mut tree, &mut store).unwrap();
    assert_eq!(tree.children(viewport).len(), 1);
    assert_eq!(
        mounted
            .resolve_virtual_key_lease("native.rows", &original)
            .unwrap(),
        None
    );
    let fresh = mounted
        .lease_virtual_key("native.rows", key.clone())
        .unwrap()
        .unwrap();
    assert_eq!(
        mounted
            .resolve_virtual_key_lease("native.rows", &fresh)
            .unwrap(),
        Some((0, None))
    );
    assert_eq!(
        mounted
            .resolve_virtual_key_lease("native.rows", &original)
            .unwrap(),
        None
    );

    mounted
        .set_virtual_adapter(
            "native.rows",
            window(2, 1, 0..3, 1..2, vec![], vec![]).with_persisted_keys([fresh.clone()]),
        )
        .unwrap();
    assert_eq!(
        mounted
            .resolve_virtual_key_lease("native.rows", &fresh)
            .unwrap(),
        None
    );
    mounted.flush(&mut tree, &mut store).unwrap();
    assert_eq!(tree.children(viewport).len(), 1);
    assert_eq!(
        mounted
            .lease_virtual_key("native.rows", key)
            .unwrap()
            .unwrap()
            .provider_generation(),
        2
    );
    assert_eq!(
        mounted
            .resolve_virtual_key_lease("native.rows", &fresh)
            .unwrap(),
        None
    );
}

#[test]
fn physical_slot_recycle_cannot_revive_an_old_occupant_lease() {
    let (mut tree, mut store, mut mounted) = mount(1, window(1, 1, 0..2, 0..1, vec![], vec![]));
    let viewport = tree.children(mounted.root())[0];
    let slot = tree.children(viewport)[0];
    let first = mounted.virtual_row_lease(&tree, slot).unwrap();
    for (revision, index) in [(2, 1), (3, 0)] {
        mounted
            .set_virtual_adapter(
                "native.rows",
                window(1, revision, 0..2, index..index + 1, vec![], vec![]),
            )
            .unwrap();
        mounted.flush(&mut tree, &mut store).unwrap();
        assert_eq!(tree.children(viewport), [slot]);
        assert_eq!(
            mounted.virtual_item_key(&tree, slot),
            Some(&VirtualItemKey::Row(ValueKey::U64(index as u64)))
        );
        assert!(!mounted.accepts_virtual_row_lease(&tree, first));
    }
    assert_ne!(mounted.virtual_row_lease(&tree, slot).unwrap(), first);
}
