//! Converts host row pulls into windowed snapshots for a one-dimensional `String` adapter.

use std::{ffi::c_void, sync::Arc};

use fret_data::{
    UiValue, ValueKey,
    patch::{
        VirtualAdapterError, VirtualAxis, VirtualAxisSize, VirtualAxisWindow, VirtualKeyOracle,
        VirtualRevision, VirtualWindowItem, VirtualWindowSnapshot,
    },
};

use crate::abi::{
    FRET_ERR_CAPACITY, FRET_ERR_INVALID_ARGUMENT, FRET_ERR_NOT_FOUND, FRET_ERR_STALE_HANDLE,
    FRET_OK, FretBytes, FretChainedStruct, FretResult, FretStatus, FretVirtualRows,
    FretVirtualSource, read_slice,
};

/// Returns the stable key at a global row index in the requested provider revision.
pub type FretVirtualKeyAtFn = unsafe extern "C" fn(
    user_data: *mut c_void,
    generation: u64,
    revision: u64,
    index: u64,
    key: *mut u64,
) -> FretStatus;

/// Resolves a stable key to a global row index in the requested provider revision.
pub type FretVirtualIndexOfFn = unsafe extern "C" fn(
    user_data: *mut c_void,
    generation: u64,
    revision: u64,
    key: u64,
    index: *mut u64,
) -> FretStatus;

/// Requests a published window of read-only UTF-8 labels. The adapter declares `row_type: String`.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct FretVirtualWindowDesc {
    /// Reserved for descriptor extensions. Pass null.
    pub next_in_chain: *const FretChainedStruct,
    /// UTF-8 adapter ID from the mount's schema.
    pub adapter_id: FretBytes,
    /// Nonzero provider lifetime. Advance when replacing the provider or reusing its keys.
    pub generation: u64,
    /// Advance for any change to the data or window within this generation.
    pub revision: u64,
    /// First visible global index, at most the source count.
    pub first: u64,
    /// Number of visible rows, clipped at the end of the source.
    pub visible_count: u32,
    /// Rows to fetch on each side of a nonempty visible band, clipped to the source bounds.
    /// Match the authored loop's overscan and account for it in the session row limit.
    pub overscan: u32,
    /// Fixed row height in logical pixels. Must be finite and positive.
    pub row_height: f32,
    /// Optional global lookup by index, using the source's `user_data`.
    pub key_at_fn: Option<FretVirtualKeyAtFn>,
    /// Optional global lookup by key. Supply both callbacks or use stable index keys.
    pub index_of_fn: Option<FretVirtualIndexOfFn>,
}

#[derive(Debug)]
struct HostKeys {
    user_data: *mut c_void,
    at: FretVirtualKeyAtFn,
    index_of: FretVirtualIndexOfFn,
}

// SAFETY: Snapshot construction requires the host to keep these callbacks and their state
// valid on any querying thread, with shared access synchronized for all retained snapshots.
unsafe impl Send for HostKeys {}
// SAFETY: The same host contract covers simultaneous queries from shared snapshots.
unsafe impl Sync for HostKeys {}

#[derive(Debug)]
struct RowKeys {
    revision: VirtualRevision,
    count: usize,
    host: Option<HostKeys>,
}

impl VirtualKeyOracle for RowKeys {
    fn revision(&self) -> VirtualRevision {
        self.revision
    }

    fn key_at(
        &self,
        revision: VirtualRevision,
        axis: VirtualAxis,
        index: usize,
    ) -> Result<Option<ValueKey>, VirtualAdapterError> {
        if revision != self.revision {
            return Err(VirtualAdapterError::StaleRevision);
        }
        if axis != VirtualAxis::Row || index >= self.count {
            return Ok(None);
        }
        let Some(host) = &self.host else {
            return Ok(Some(ValueKey::U64(index as u64)));
        };
        let mut key = 0;
        // SAFETY: The host owns the callback state for the snapshot lifetime. The output is local.
        let status = unsafe {
            (host.at)(
                host.user_data,
                revision.generation,
                revision.revision,
                index as u64,
                &mut key,
            )
        };
        query_result(status, key).map(|key| key.map(ValueKey::U64))
    }

    fn index_of(
        &self,
        revision: VirtualRevision,
        axis: VirtualAxis,
        key: &ValueKey,
    ) -> Result<Option<usize>, VirtualAdapterError> {
        if revision != self.revision {
            return Err(VirtualAdapterError::StaleRevision);
        }
        let ValueKey::U64(key) = *key else {
            return Ok(None);
        };
        if axis != VirtualAxis::Row {
            return Ok(None);
        }
        let Some(host) = &self.host else {
            return Ok((key < self.count as u64).then_some(key as usize));
        };
        let mut index = u64::MAX;
        // SAFETY: The host owns the callback state for the snapshot lifetime. The output is local.
        let status = unsafe {
            (host.index_of)(
                host.user_data,
                revision.generation,
                revision.revision,
                key,
                &mut index,
            )
        };
        match query_result(status, index)? {
            Some(index) if index < self.count as u64 => Ok(Some(index as usize)),
            Some(_) => Err(VirtualAdapterError::InvalidKey),
            None => Ok(None),
        }
    }
}

fn query_result(status: FretStatus, value: u64) -> Result<Option<u64>, VirtualAdapterError> {
    match status {
        FRET_OK => Ok(Some(value)),
        FRET_ERR_NOT_FOUND => Ok(None),
        FRET_ERR_STALE_HANDLE => Err(VirtualAdapterError::StaleRevision),
        FRET_ERR_CAPACITY => Err(VirtualAdapterError::Capacity),
        _ => Err(VirtualAdapterError::InvalidKey),
    }
}

pub(crate) fn virtual_adapter_status(error: VirtualAdapterError) -> FretStatus {
    match error {
        VirtualAdapterError::StaleRevision => FRET_ERR_STALE_HANDLE,
        VirtualAdapterError::Capacity => FRET_ERR_CAPACITY,
        _ => FRET_ERR_INVALID_ARGUMENT,
    }
}

/// Builds a snapshot for `VirtualAdapters::insert` or `MountedBlueprint::set_virtual_adapter`.
/// Borrows the pulled rows and retains only the selected labels as owned `UiValue::Str` values.
/// Visible rows and overscan must fit `max_rows`. A nonempty pull must return the exact band,
/// in source order, with globally unique keys. With both callbacks null, each row key must
/// equal its global index and continue to identify the same logical row within the generation.
///
/// # Safety
/// `adapter_id` must be readable for this call. The source must serve the requested generation
/// and revision during the synchronous pull. Successful pulls must keep the row slice and label
/// bytes readable and immutable through consumption, until the next provider call or return
/// from this function. Callbacks must return normally and must not reenter the calling pool.
/// Lookup callbacks and their user data must remain valid and support queries on any thread
/// until the last snapshot clone is dropped. They must serve the requested version or return
/// `FRET_ERR_STALE_HANDLE`, and use `FRET_ERR_NOT_FOUND` for a missing key. A successful lookup
/// writes its output. The host must maintain global key uniqueness for each served version.
pub(crate) unsafe fn build_virtual_window(
    source: FretVirtualSource,
    desc: FretVirtualWindowDesc,
    max_rows: u32,
) -> FretResult<(String, VirtualWindowSnapshot)> {
    let FretVirtualWindowDesc {
        next_in_chain,
        adapter_id,
        generation,
        revision,
        first,
        visible_count,
        overscan,
        row_height,
        key_at_fn,
        index_of_fn,
    } = desc;
    crate::no_chain(next_in_chain)?;
    if generation == 0 {
        return Err(FRET_ERR_STALE_HANDLE);
    }
    if first > source.count || !row_height.is_finite() || row_height <= 0.0 {
        return Err(FRET_ERR_INVALID_ARGUMENT);
    }
    // Fret uses usize for coordinates and Int for source indices.
    if source.count > i64::MAX as u64 {
        return Err(FRET_ERR_CAPACITY);
    }
    let count = usize::try_from(source.count).map_err(|_| FRET_ERR_CAPACITY)?;
    let visible_end = first
        .saturating_add(u64::from(visible_count))
        .min(source.count);
    let (start, end) = if first == visible_end {
        (first, visible_end)
    } else {
        let overscan = u64::from(overscan);
        (
            first.saturating_sub(overscan),
            visible_end.saturating_add(overscan).min(source.count),
        )
    };
    let pull_count = u32::try_from(end - start).map_err(|_| FRET_ERR_CAPACITY)?;
    if pull_count > max_rows {
        return Err(FRET_ERR_CAPACITY);
    }
    let revision = VirtualRevision {
        generation,
        revision,
    };
    let host = match (key_at_fn, index_of_fn) {
        (None, None) => None,
        (Some(at), Some(index_of)) => Some(HostKeys {
            user_data: source.user_data,
            at,
            index_of,
        }),
        _ => return Err(FRET_ERR_INVALID_ARGUMENT),
    };
    // SAFETY: The caller provides readable bytes for the descriptor ID.
    let adapter_id = unsafe { adapter_id.utf8()? };
    if adapter_id.is_empty() {
        return Err(FRET_ERR_INVALID_ARGUMENT);
    }
    let adapter_id = adapter_id.to_owned();

    let band = start as usize..end as usize;
    let (keys, items) = {
        let rows = if pull_count == 0 {
            &[]
        } else {
            let pull = source.pull_fn.ok_or(FRET_ERR_INVALID_ARGUMENT)?;
            let mut out = FretVirtualRows::default();
            // SAFETY: The caller supplies a live callback and user data. The output is local.
            let status = unsafe { pull(source.user_data, start, pull_count, &mut out) };
            if status != FRET_OK {
                return Err(status);
            }
            if out.count != pull_count || out.reserved != 0 {
                return Err(FRET_ERR_INVALID_ARGUMENT);
            }
            // SAFETY: The source keeps the returned slice readable through consumption.
            unsafe { read_slice(out.rows, out.count as usize)? }
        };
        let mut keys = Vec::with_capacity(rows.len());
        let mut items = Vec::with_capacity(rows.len());
        for (row, source_row) in band.clone().zip(rows) {
            // SAFETY: The source keeps each label readable through consumption.
            let label = unsafe { source_row.label.utf8()? };
            keys.push(source_row.key);
            items.push(VirtualWindowItem {
                row,
                column: None,
                value: UiValue::from(label),
                fields: Vec::new(),
            });
        }
        (keys, items)
    };

    let snapshot = VirtualWindowSnapshot::new(
        revision,
        Arc::new(RowKeys {
            revision,
            count,
            host,
        }),
        VirtualAxisWindow {
            count,
            visible: first as usize..visible_end as usize,
            sticky: Vec::new(),
            pinned: Vec::new(),
            sizes: VirtualAxisSize::Fixed(row_height),
        },
        None,
        items,
    )
    .map_err(virtual_adapter_status)?;
    // The public check verifies both directions. The pulled slice has been consumed, so the
    // host can reuse its scratch in a key query.
    for (index, key) in band.zip(keys) {
        let verified = snapshot
            .key_at(VirtualAxis::Row, index)
            .map_err(virtual_adapter_status)?;
        if verified != Some(ValueKey::U64(key)) {
            return Err(FRET_ERR_INVALID_ARGUMENT);
        }
    }
    Ok((adapter_id, snapshot))
}

#[cfg(test)]
mod tests {
    use std::{
        ptr,
        sync::atomic::{AtomicU64, AtomicUsize, Ordering::Relaxed},
    };

    use fret_core::{NodeKind, UiTree};
    use fret_data::{
        DataStore, parse_blueprint,
        patch::{CustomTagSpec, MountOptions, VirtualAdapters},
        schema::{AdapterDescriptor, AdapterTopology},
    };

    use super::*;
    use crate::abi::FretVirtualRow;

    const TOTAL: u64 = 1_000_000_000;
    const FIRST: u64 = 100;
    const GENERATION: u64 = 5;
    const REVISION: u64 = 7;
    const ID: &str = "ffi.rows";

    struct Rows<'a> {
        rows: &'a [FretVirtualRow],
        pulls: AtomicUsize,
        revision: AtomicU64,
    }

    impl<'a> Rows<'a> {
        fn new(rows: &'a [FretVirtualRow]) -> Self {
            Self {
                rows,
                pulls: AtomicUsize::new(0),
                revision: AtomicU64::new(REVISION),
            }
        }

        fn build(
            &self,
            desc: FretVirtualWindowDesc,
            max_rows: u32,
        ) -> FretResult<(String, VirtualWindowSnapshot)> {
            let source = FretVirtualSource {
                pull_fn: Some(pull),
                user_data: ptr::from_ref(self).cast_mut().cast(),
                count: TOTAL,
            };
            // SAFETY: Tests keep the fixture and labels alive until the snapshots and mount are
            // dropped. The fixture's row storage is immutable and its counters are atomic.
            unsafe { build_virtual_window(source, desc, max_rows) }
        }
    }

    fn row(key: u64, label: &'static [u8]) -> FretVirtualRow {
        FretVirtualRow {
            key,
            label: FretBytes::of(label),
        }
    }

    fn desc() -> FretVirtualWindowDesc {
        FretVirtualWindowDesc {
            adapter_id: FretBytes::of(ID.as_bytes()),
            generation: GENERATION,
            revision: REVISION,
            first: FIRST + 1,
            visible_count: 2,
            overscan: 1,
            row_height: 20.0,
            ..Default::default()
        }
    }

    unsafe extern "C" fn pull(
        data: *mut c_void,
        first: u64,
        count: u32,
        out: *mut FretVirtualRows,
    ) -> FretStatus {
        // SAFETY: Test callback inputs point to the fixture and a writable output.
        let source = unsafe { &*data.cast::<Rows<'_>>() };
        source.pulls.fetch_add(1, Relaxed);
        let Some(offset) = first.checked_sub(FIRST) else {
            return FRET_ERR_INVALID_ARGUMENT;
        };
        let rows = source.rows.get(offset as usize..).unwrap_or_default();
        let rows = &rows[..rows.len().min(count as usize)];
        // SAFETY: The fixture slice outlives the helper's borrow. The output slot is writable.
        unsafe {
            out.write(FretVirtualRows {
                rows: rows.as_ptr(),
                count: rows.len() as u32,
                reserved: 0,
            })
        };
        FRET_OK
    }

    unsafe extern "C" fn key_at(
        data: *mut c_void,
        generation: u64,
        revision: u64,
        index: u64,
        key: *mut u64,
    ) -> FretStatus {
        // SAFETY: The fixture and output remain valid throughout the callback.
        let source = unsafe { &*data.cast::<Rows<'_>>() };
        if generation != GENERATION || revision != source.revision.load(Relaxed) {
            return FRET_ERR_STALE_HANDLE;
        }
        // SAFETY: The helper supplies a writable key slot.
        unsafe { key.write(u64::MAX - index) };
        FRET_OK
    }

    unsafe extern "C" fn index_of(
        data: *mut c_void,
        generation: u64,
        revision: u64,
        key: u64,
        index: *mut u64,
    ) -> FretStatus {
        // SAFETY: The fixture and output remain valid throughout the callback.
        let source = unsafe { &*data.cast::<Rows<'_>>() };
        if generation != GENERATION || revision != source.revision.load(Relaxed) {
            return FRET_ERR_STALE_HANDLE;
        }
        let found = u64::MAX - key;
        if found >= TOTAL {
            return FRET_ERR_NOT_FOUND;
        }
        // SAFETY: The helper supplies a writable index slot.
        unsafe { index.write(found) };
        FRET_OK
    }

    #[test]
    fn pulled_labels_mount_and_reconcile_by_stable_index_key() {
        fn adapters() -> Vec<AdapterDescriptor> {
            vec![AdapterDescriptor {
                id: ID.into(),
                viewport: "root".into(),
                topology: AdapterTopology::Fixed,
                dimensions: 1,
                capacity: 4,
                row_type: Some("String".into()),
                cell_type: None,
                writable_fields: Default::default(),
                reset: "ffi.reset".into(),
                lease: "ffi.lease".into(),
            }]
        }

        let rows = [
            row(FIRST, b"Zero"),
            row(FIRST + 1, b"One"),
            row(FIRST + 2, b"Two"),
            row(FIRST + 3, b"Three"),
        ];
        let source = Rows::new(&rows);
        let (id, snapshot) = source.build(desc(), 4).unwrap();
        let mut staged = VirtualAdapters::default();
        staged.insert(id.as_str(), snapshot).unwrap();
        let program = parse_blueprint(
            r#"@fret(1)
template Main {
    ffi_viewport @virtual(adapter: "ffi.rows") {
        key: "viewport"
        for row @virtual(adapter: "ffi.rows", capacity: 4, overscan: 1) {
            text { value: row; }
        }
    }
}"#,
        )
        .unwrap()
        .compile(&[CustomTagSpec::new("ffi_viewport", &[])
            .with_adapters(adapters)
            .with_projected_contract("ffi", 1)])
        .unwrap();
        let mut tree = UiTree::new();
        let mut store = DataStore::new();
        let mut mounted = program
            .mount(
                &mut tree,
                &mut store,
                "Main",
                MountOptions {
                    virtual_adapters: Some(staged),
                    ..Default::default()
                },
            )
            .unwrap();
        let viewport = tree.find_by_key(mounted.root(), "viewport").unwrap();
        assert_eq!(tree.children(viewport).len(), 4);
        let one = tree.children(viewport)[1];
        assert!(matches!(tree.kind(one), Some(NodeKind::Text(text)) if text == "One"));

        let (_, snapshot) = source
            .build(
                FretVirtualWindowDesc {
                    first: FIRST + 2,
                    visible_count: 1,
                    revision: REVISION + 1,
                    ..desc()
                },
                4,
            )
            .unwrap();
        mounted.set_virtual_adapter(id, snapshot).unwrap();
        mounted.flush(&mut tree, &mut store).unwrap();
        assert_eq!(tree.children(viewport).len(), 3);
        assert_eq!(tree.children(viewport)[0], one);
        assert_eq!(source.pulls.load(Relaxed), 2);
    }

    #[test]
    fn host_oracle_resolves_off_window_keys_and_rejects_a_retired_revision() {
        let rows = [row(u64::MAX - FIRST, b"Keyed")];
        let source = Rows::new(&rows);
        let request = FretVirtualWindowDesc {
            first: FIRST,
            visible_count: 1,
            overscan: 0,
            key_at_fn: Some(key_at),
            index_of_fn: Some(index_of),
            ..desc()
        };
        let (_, snapshot) = source.build(request, 1).unwrap();
        let other = TOTAL - 1;
        let key = ValueKey::U64(u64::MAX - other);
        assert!(snapshot.item(other as usize, None).is_none());
        assert_eq!(
            snapshot.key_at(VirtualAxis::Row, other as usize).unwrap(),
            Some(key.clone())
        );
        assert_eq!(
            snapshot.index_of(VirtualAxis::Row, &key).unwrap(),
            Some(other as usize)
        );
        assert_eq!(
            snapshot
                .index_of(VirtualAxis::Row, &ValueKey::U64(0))
                .unwrap(),
            None
        );
        assert_eq!(source.pulls.load(Relaxed), 1);

        source.revision.store(REVISION + 1, Relaxed);
        assert!(matches!(
            snapshot.index_of(VirtualAxis::Row, &key),
            Err(VirtualAdapterError::StaleRevision)
        ));
        assert_eq!(source.build(request, 1).unwrap_err(), FRET_ERR_STALE_HANDLE);
    }

    #[test]
    fn rejects_over_budget_partial_and_invalid_payloads() {
        let rows = [row(FIRST, b"Label")];
        let source = Rows::new(&rows);
        assert_eq!(source.build(desc(), 3).unwrap_err(), FRET_ERR_CAPACITY);
        assert_eq!(source.pulls.load(Relaxed), 0);
        let (_, empty) = source
            .build(
                FretVirtualWindowDesc {
                    first: TOTAL,
                    ..desc()
                },
                0,
            )
            .unwrap();
        assert_eq!(
            empty.axis(VirtualAxis::Row).unwrap().visible,
            TOTAL as usize..TOTAL as usize
        );
        assert_eq!(source.pulls.load(Relaxed), 0);
        assert_eq!(
            source.build(desc(), 4).unwrap_err(),
            FRET_ERR_INVALID_ARGUMENT
        );

        let first_row = FretVirtualWindowDesc {
            first: FIRST,
            visible_count: 1,
            overscan: 0,
            ..desc()
        };
        for input in [row(FIRST, b"\xff"), row(FIRST + 1, b"Wrong key")] {
            assert_eq!(
                Rows::new(&[input]).build(first_row, 1).unwrap_err(),
                FRET_ERR_INVALID_ARGUMENT
            );
        }
        assert_eq!(
            source
                .build(
                    FretVirtualWindowDesc {
                        key_at_fn: Some(key_at),
                        index_of_fn: Some(index_of),
                        ..first_row
                    },
                    1
                )
                .unwrap_err(),
            FRET_ERR_INVALID_ARGUMENT
        );
    }
}
