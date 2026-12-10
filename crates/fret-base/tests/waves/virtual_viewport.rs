use std::{ops::Range, sync::Arc};

use fret_base::{BaseRuntime, VIRTUAL_ROW_RESET};
use fret_core::{
    UiTree,
    layout::{LayoutPass, ViewportMetrics},
};
use fret_data::{
    DataStore, UiValue, ValueKey, parse_blueprint,
    patch::{
        CustomTagSpec, MountOptions, MountedBlueprint, VirtualAdapterError, VirtualAdapters,
        VirtualAxis, VirtualAxisSize, VirtualAxisWindow, VirtualKeyOracle, VirtualRevision,
        VirtualWindowItem, VirtualWindowSnapshot,
    },
    schema::{AdapterDescriptor, AdapterTopology},
};

#[derive(Debug)]
struct Keys(VirtualRevision);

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
        Ok([7, 8, 9].get(index).copied().map(ValueKey::U64))
    }

    fn index_of(
        &self,
        revision: VirtualRevision,
        axis: VirtualAxis,
        key: &ValueKey,
    ) -> Result<Option<usize>, VirtualAdapterError> {
        assert_eq!((revision, axis), (self.0, VirtualAxis::Row));
        Ok([7, 8, 9]
            .iter()
            .position(|&value| ValueKey::U64(value) == *key))
    }
}

pub(super) fn window(
    revision: u64,
    visible: Range<usize>,
    payloads: Range<usize>,
) -> VirtualWindowSnapshot {
    let revision = VirtualRevision {
        generation: 1,
        revision,
    };
    VirtualWindowSnapshot::new(
        revision,
        Arc::new(Keys(revision)),
        VirtualAxisWindow {
            count: 3,
            visible,
            sticky: vec![],
            pinned: vec![],
            sizes: VirtualAxisSize::Fixed(40.0),
        },
        None,
        payloads.map(|row| VirtualWindowItem {
            row,
            column: None,
            value: UiValue::U64(row as u64 + 7),
            fields: vec![],
        }),
    )
    .unwrap()
}

pub(super) fn viewport(topology: AdapterTopology, capacity: u32) -> AdapterDescriptor {
    AdapterDescriptor {
        id: "test.rows".into(),
        viewport: "root".into(),
        topology,
        dimensions: 1,
        capacity,
        row_type: Some("U64".into()),
        cell_type: None,
        writable_fields: Default::default(),
        reset: VIRTUAL_ROW_RESET.id.into(),
        lease: "test.rows.lease".into(),
    }
}

pub(super) fn mount_virtual(
    source: &str,
    descriptor: fn() -> Vec<AdapterDescriptor>,
) -> (BaseRuntime, UiTree, DataStore, MountedBlueprint) {
    let mut tags = fret_base::CONTROL_TAGS.to_vec();
    tags.push(
        CustomTagSpec::new("test_viewport", &[])
            .with_adapters(descriptor)
            .with_projected_contract("test", 1),
    );
    let program = parse_blueprint(source).unwrap().compile(&tags).unwrap();
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mut adapters = VirtualAdapters::default();
    adapters.insert("test.rows", window(1, 0..1, 0..1)).unwrap();
    let mut mount = program
        .mount_with_virtual_adapters(
            &mut tree,
            &mut store,
            "Main",
            MountOptions {
                track_changes: true,
                ..Default::default()
            },
            adapters,
        )
        .unwrap();
    let mut runtime = BaseRuntime::default();
    runtime.attach(&mut tree, &mut store, &mount).unwrap();
    runtime.flush(&mut tree, &mut store, &mut mount).unwrap();
    (runtime, tree, store, mount)
}

pub(super) fn layout(tree: &mut UiTree) {
    tree.layout(LayoutPass::new(ViewportMetrics::new([320.0, 240.0])));
}
