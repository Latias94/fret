//! Source contracts and host-provided snapshots for windowed collections.

#![cfg(feature = "source")]

use std::{
    ops::Range,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering::Relaxed},
    },
};

use fret_data::{
    UiValue, ValueKey,
    omega::OmegaBundle,
    patch::{
        VirtualAdapterError, VirtualAdapterSnapshot, VirtualAdapters, VirtualAxis, VirtualAxisSize,
        VirtualAxisWindow, VirtualItemKey, VirtualKeyOracle, VirtualReadingAnchor, VirtualRevision,
        VirtualRowSize, VirtualWindowItem, VirtualWindowSnapshot,
    },
};

const ROWS: &str = r#"@fret(1)
extern readonly records: VirtualAdapter<String> = "audit.records"
export component Main() {
    scroll_view &viewport(w: 100dp, h: 40dp) {
        for item, index in @virtual(records, extent: 20dp, capacity: 3, overscan: 1) {
            text(f"{index}: {item}")
        }
    }
}
"#;

#[test]
fn virtual_loop_typechecks_the_item_and_the_index() {
    let bundle = OmegaBundle::compile_single_module(ROWS).unwrap();
    assert_eq!(bundle.host_bus().unwrap().header.extern_count, 1);

    let wrong = ROWS.replace("{item}", "{item:.2}");
    let error = OmegaBundle::compile_single_module(&wrong).unwrap_err();
    assert_eq!(error.diagnostic_code(), "E210", "{error}");

    let wrong = ROWS.replace("VirtualAdapter<String>", "String");
    let error = OmegaBundle::compile_single_module(&wrong).unwrap_err();
    assert_eq!(error.diagnostic_code(), "E205", "{error}");
}

#[test]
fn virtual_guard_cannot_read_an_outer_secret() {
    let source = ROWS
        .replace(
            "export component",
            "extern readonly secret enabled: Bool\nexport component",
        )
        .replace("overscan: 1", "overscan: 1, when: enabled");
    let error = OmegaBundle::compile_single_module(&source).unwrap_err();
    assert_eq!(error.diagnostic_code(), "E501", "{error}");
}

#[derive(Debug)]
struct Oracle {
    revision: VirtualRevision,
    rows: Vec<u64>,
    columns: Vec<u64>,
    calls: AtomicUsize,
}

impl Oracle {
    fn keys(&self, axis: VirtualAxis) -> &[u64] {
        match axis {
            VirtualAxis::Row => &self.rows,
            VirtualAxis::Column => &self.columns,
        }
    }
}

impl VirtualKeyOracle for Oracle {
    fn revision(&self) -> VirtualRevision {
        self.revision
    }

    fn key_at(
        &self,
        revision: VirtualRevision,
        axis: VirtualAxis,
        index: usize,
    ) -> Result<Option<ValueKey>, VirtualAdapterError> {
        assert_eq!(revision, self.revision);
        self.calls.fetch_add(1, Relaxed);
        Ok(self.keys(axis).get(index).copied().map(ValueKey::U64))
    }

    fn index_of(
        &self,
        revision: VirtualRevision,
        axis: VirtualAxis,
        key: &ValueKey,
    ) -> Result<Option<usize>, VirtualAdapterError> {
        assert_eq!(revision, self.revision);
        self.calls.fetch_add(1, Relaxed);
        Ok(self
            .keys(axis)
            .iter()
            .position(|&k| ValueKey::U64(k) == *key))
    }
}

fn axis(count: usize, visible: Range<usize>) -> VirtualAxisWindow {
    VirtualAxisWindow {
        count,
        visible,
        sticky: vec![],
        pinned: vec![],
        sizes: VirtualAxisSize::Fixed(20.0),
    }
}

fn grid(revision: u64, rows: Vec<u64>, columns: Vec<u64>) -> (VirtualWindowSnapshot, Arc<Oracle>) {
    let oracle = Arc::new(Oracle {
        revision: VirtualRevision {
            generation: 1,
            revision,
        },
        rows,
        columns,
        calls: AtomicUsize::new(0),
    });
    let snapshot = VirtualWindowSnapshot::new(
        oracle.revision,
        oracle.clone(),
        axis(oracle.rows.len(), 1..2),
        Some(axis(oracle.columns.len(), 0..1)),
        [VirtualWindowItem {
            row: 1,
            column: Some(0),
            value: "Visible".into(),
            fields: vec![],
        }],
    )
    .unwrap();
    (snapshot, oracle)
}

#[test]
fn sparse_grid_keys_track_both_axes_across_reorder() {
    let (first, oracle) = grid(1, vec![10, 20, 30], vec![100, 200]);
    assert_eq!(oracle.calls.load(Relaxed), 0);
    assert_eq!(
        first.item(1, Some(0)).unwrap().value,
        UiValue::from("Visible")
    );
    assert!(first.item(2, Some(1)).is_none());
    let cell = VirtualItemKey::Cell {
        row: ValueKey::U64(30),
        column: ValueKey::U64(200),
    };
    assert!(matches!(
        first.item_indices(&VirtualItemKey::Row(ValueKey::U64(30))),
        Err(VirtualAdapterError::Dimensions)
    ));
    let mut adapters = VirtualAdapters::default();
    adapters.insert("grid", first).unwrap();
    let lease = adapters.lease_key("grid", cell.clone()).unwrap().unwrap();
    assert_eq!(oracle.calls.load(Relaxed), 6);
    assert_eq!(
        adapters.resolve_key_lease("grid", &lease).unwrap(),
        Some((2, Some(1)))
    );

    let (reordered, _) = grid(2, vec![30, 20, 10], vec![200, 100]);
    adapters
        .insert(
            "grid",
            reordered.with_persisted_keys([lease.clone(), lease.clone()]),
        )
        .unwrap();
    assert_eq!(
        adapters.resolve_key_lease("grid", &lease).unwrap(),
        Some((0, Some(0)))
    );
    let published = adapters.get("grid").unwrap().as_window().unwrap();
    assert_eq!(published.persisted_keys().collect::<Vec<_>>(), [&cell]);
    let old_anchor = VirtualReadingAnchor {
        key: ValueKey::U64(30),
        within_item_offset: 25.0,
    };
    let (index, anchor) = published
        .resolve_reading_anchor(VirtualAxis::Row, &old_anchor, &[])
        .unwrap()
        .unwrap();
    assert_eq!(
        (index, anchor.key, anchor.within_item_offset),
        (0, ValueKey::U64(30), 20.0)
    );

    let (filtered, _) = grid(3, vec![20, 10], vec![100, 200]);
    adapters.insert("grid", filtered).unwrap();
    assert_eq!(adapters.resolve_key_lease("grid", &lease).unwrap(), None);
    let published = adapters.get("grid").unwrap().as_window().unwrap();
    let (index, anchor) = published
        .resolve_reading_anchor(VirtualAxis::Row, &old_anchor, &[ValueKey::U64(20)])
        .unwrap()
        .unwrap();
    assert_eq!(
        (index, anchor.key, anchor.within_item_offset),
        (0, ValueKey::U64(20), 0.0)
    );
}

#[test]
fn invalid_keys_and_windows_are_rejected_at_their_public_boundary() {
    let duplicates = vec![(ValueKey::U64(1), UiValue::Null); 2];
    assert!(matches!(
        VirtualAdapterSnapshot::new(1, 1, duplicates, 0..1, VirtualRowSize::Fixed(18.0)),
        Err(VirtualAdapterError::InvalidKey)
    ));
    let (snapshot, oracle) = grid(1, vec![10, 10], vec![100]);
    assert!(matches!(
        snapshot.key_at(VirtualAxis::Row, 1),
        Err(VirtualAdapterError::InvalidKey)
    ));
    assert!(matches!(
        VirtualWindowSnapshot::new(oracle.revision, oracle.clone(), axis(2, 0..3), None, []),
        Err(VirtualAdapterError::InvalidWindow)
    ));
    assert!(matches!(
        VirtualWindowSnapshot::new(
            VirtualRevision {
                generation: 1,
                revision: 2
            },
            oracle,
            axis(2, 0..1),
            None,
            []
        ),
        Err(VirtualAdapterError::StaleRevision)
    ));
}
