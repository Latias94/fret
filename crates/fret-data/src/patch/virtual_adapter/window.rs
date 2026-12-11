use std::{collections::hash_map::Entry, ops::Range, sync::Arc};

use rustc_hash::{FxHashMap, FxHashSet};

use super::geometry::{GridGeometry, GridPlacement};
use super::{
    SnapshotData, VirtualAdapterError, VirtualAdapterSnapshot, VirtualKeyLease, stable_key,
};
use crate::{UiValue, ValueKey};

/// The provider lifetime and the immutable data/window revision within that lifetime.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct VirtualRevision {
    /// Provider lifetime owning this snapshot.
    pub generation: u64,
    /// Data revision within the provider lifetime.
    pub revision: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
/// An axis of a windowed collection.
pub enum VirtualAxis {
    /// The logical row axis.
    Row,
    /// The logical column axis.
    Column,
}

/// A retained reading position in one axis, expressed in logical pixels.
#[derive(Debug, Clone, PartialEq)]
pub struct VirtualReadingAnchor {
    /// Stable identity of the anchor item.
    pub key: ValueKey,
    /// Logical offset from the start of the item on this axis.
    pub within_item_offset: f32,
}

/// A revisioned key index maintained by the provider. The provider verifies global key uniqueness
/// at ingestion or mutation. Queries use that index and must serve the requested revision or fail.
/// The mount verifies both directions for admitted occupants and explicit lookups.
pub trait VirtualKeyOracle: std::fmt::Debug + Send + Sync {
    /// Returns the generation and data revision served by the index oracle.
    fn revision(&self) -> VirtualRevision;

    /// Returns the stable identity at the requested logical index and revision.
    fn key_at(
        &self,
        revision: VirtualRevision,
        axis: VirtualAxis,
        index: usize,
    ) -> Result<Option<ValueKey>, VirtualAdapterError>;

    /// Resolves a stable identity to a logical index at the requested revision.
    fn index_of(
        &self,
        revision: VirtualRevision,
        axis: VirtualAxis,
        key: &ValueKey,
    ) -> Result<Option<usize>, VirtualAdapterError>;
}

/// A constant extent or a default with sparse measurements, in logical pixels.
#[derive(Debug, Clone)]
pub enum VirtualAxisSize {
    /// Uses the same logical size for every item.
    Fixed(f32),
    /// Uses a default estimate with measured sizes for selected indices.
    Estimated {
        /// Logical size used until an item is measured.
        estimate: f32,
        /// Individual sizes indexed by logical position.
        measured: FxHashMap<usize, f32>,
    },
}

/// The provider's requested bands on one axis. Sticky and pinned indices are in ascending source
/// order. The admitted window includes each required index once, even when bands overlap.
#[derive(Debug, Clone)]
pub struct VirtualAxisWindow {
    /// Total number of items along this axis.
    pub count: usize,
    /// Contiguous range intersecting the viewport.
    pub visible: Range<usize>,
    /// Indices held at a sticky edge while scrolling.
    pub sticky: Vec<usize>,
    /// Indices kept available outside the visible range.
    pub pinned: Vec<usize>,
    /// Logical size model for the axis.
    pub sizes: VirtualAxisSize,
}

impl VirtualAxisWindow {
    fn validate(&self) -> Result<(), VirtualAdapterError> {
        let valid = |extent: f32| extent.is_finite() && extent > 0.0;
        let valid_band = |band: &[usize]| {
            band.last().is_none_or(|&index| index < self.count)
                && band.windows(2).all(|pair| pair[0] < pair[1])
        };
        let sizes = match &self.sizes {
            VirtualAxisSize::Fixed(size) => valid(*size),
            VirtualAxisSize::Estimated { estimate, measured } => {
                valid(*estimate)
                    && measured
                        .iter()
                        .all(|(&index, &size)| index < self.count && valid(size))
            }
        };
        if self.visible.start > self.visible.end
            || self.visible.end > self.count
            || !valid_band(&self.sticky)
            || !valid_band(&self.pinned)
            || !sizes
            || i64::try_from(self.count).is_err()
        {
            return Err(VirtualAdapterError::InvalidWindow);
        }
        Ok(())
    }

    /// Returns the measured or estimated size of a valid logical index.
    pub fn size_at(&self, index: usize) -> Option<f32> {
        (index < self.count).then(|| match &self.sizes {
            VirtualAxisSize::Fixed(size) => *size,
            VirtualAxisSize::Estimated { estimate, measured } => {
                measured.get(&index).copied().unwrap_or(*estimate)
            }
        })
    }

    fn select(
        &self,
        capacity: usize,
        frozen: usize,
        overscan: usize,
        persisted: &[usize],
    ) -> Result<Vec<usize>, VirtualAdapterError> {
        select_axis(
            self.count,
            &self.visible,
            [self.sticky.as_slice(), self.pinned.as_slice(), persisted],
            capacity,
            frozen,
            overscan,
        )
    }
}

fn select_axis(
    count: usize,
    visible: &Range<usize>,
    required: [&[usize]; 3],
    capacity: usize,
    frozen: usize,
    overscan: usize,
) -> Result<Vec<usize>, VirtualAdapterError> {
    // Merge a constant number of sorted bands, stopping at the first excess occupant.
    let mut bands = [
        (0..frozen.min(count)).peekable(),
        visible.clone().peekable(),
    ];
    let mut extra = required.map(|indices| indices.iter().peekable());
    let mut mandatory = Vec::new();
    while let Some(index) = bands
        .iter_mut()
        .filter_map(|band| band.peek().copied())
        .chain(extra.iter_mut().filter_map(|band| band.peek().map(|&&i| i)))
        .min()
    {
        if mandatory.len() == capacity {
            return Err(VirtualAdapterError::Capacity);
        }
        mandatory.push(index);
        for band in &mut bands {
            band.next_if_eq(&index);
        }
        for band in &mut extra {
            band.next_if_eq(&&index);
        }
    }
    if overscan == 0 || visible.is_empty() || mandatory.len() == capacity {
        return Ok(mandatory);
    }
    let present: FxHashSet<_> = mandatory.iter().copied().collect();
    let mut before = (visible.start.saturating_sub(overscan)..visible.start).rev();
    let mut after = visible.end..visible.end.saturating_add(overscan).min(count);
    let mut left = Vec::new();
    let mut right = Vec::new();
    let mut remaining = capacity - mandatory.len();
    while remaining > 0 {
        let preceding = before.find(|index| !present.contains(index));
        if let Some(index) = preceding {
            left.push(index);
            remaining -= 1;
        }
        if remaining == 0 {
            break;
        }
        let following = after.find(|index| !present.contains(index));
        if let Some(index) = following {
            right.push(index);
            remaining -= 1;
        } else if preceding.is_none() {
            break;
        }
    }
    let mut overscan = left.into_iter().rev().chain(right).peekable();
    let mut selected = Vec::with_capacity(capacity - remaining);
    for index in mandatory {
        while let Some(earlier) = overscan.next_if(|&earlier| earlier < index) {
            selected.push(earlier);
        }
        selected.push(index);
    }
    selected.extend(overscan);
    Ok(selected)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
/// Region occupied by an item in a windowed grid.
pub enum VirtualRegion {
    /// Intersection of the row-header and column-header bands.
    Corner,
    /// Header band for columns.
    ColumnHeader,
    /// Header band for rows.
    RowHeader,
    /// Scrollable data region.
    Body,
}

impl VirtualRegion {
    pub(crate) fn for_axes(row_frozen: bool, column_frozen: bool) -> Self {
        match (row_frozen, column_frozen) {
            (true, true) => Self::Corner,
            (true, false) => Self::ColumnHeader,
            (false, true) => Self::RowHeader,
            (false, false) => Self::Body,
        }
    }

    /// Returns the region name used by authored projections.
    pub fn name(self) -> &'static str {
        match self {
            Self::Corner => "Corner",
            Self::ColumnHeader => "ColumnHeader",
            Self::RowHeader => "RowHeader",
            Self::Body => "Body",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
/// Stable identity of a row or a two-dimensional cell.
pub enum VirtualItemKey {
    /// A row identified by its application key.
    Row(ValueKey),
    /// A cell identified independently on both axes.
    Cell {
        /// Application key of the row.
        row: ValueKey,
        /// Application key of the column.
        column: ValueKey,
    },
}

/// The item binding for a two-dimensional window.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VirtualCell<T> {
    /// Stable row identity.
    pub row_key: ValueKey,
    /// Stable column identity.
    pub col_key: ValueKey,
    /// Logical row index in the adapter.
    pub row_index: i64,
    /// Logical column index in the adapter.
    pub col_index: i64,
    /// Window region occupied by the cell.
    pub region: VirtualRegion,
    /// Application data associated with the cell.
    pub value: T,
}

/// Sparse row or cell values for a revision. Supply values for every required intersection and
/// any requested overscan. A row has no column coordinate.
#[derive(Debug, Clone)]
pub struct VirtualWindowItem {
    /// Logical row index of the supplied item.
    pub row: usize,
    /// Logical column index for a two-dimensional item.
    pub column: Option<usize>,
    /// Runtime value of the supplied item.
    pub value: UiValue,
    /// Writable field sources supplied by the adapter.
    pub fields: Vec<super::VirtualFieldSource>,
}

#[derive(Debug)]
struct WindowData {
    rows: VirtualAxisWindow,
    columns: Option<VirtualAxisWindow>,
    row_offsets: AxisOffsets,
    column_offsets: Option<AxisOffsets>,
    items: FxHashMap<(usize, Option<usize>), VirtualWindowItem>,
}

/// A window-sized immutable data snapshot. Global dimensions are metadata. Off-window keys are
/// resolved lazily by the provider's oracle and off-window values are unavailable.
#[derive(Debug, Clone)]
pub struct VirtualWindowSnapshot {
    revision: VirtualRevision,
    oracle: Arc<dyn VirtualKeyOracle>,
    data: Arc<WindowData>,
    geometry: Option<Arc<GridGeometry>>,
    persisted: Option<Arc<PersistedKeys>>,
}

#[derive(Debug)]
struct PersistedKeys {
    keys: Vec<VirtualKeyLease>,
    rows: Vec<usize>,
    columns: Vec<usize>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) struct WindowBudget {
    pub(crate) rows: usize,
    pub(crate) columns: Option<usize>,
    pub(crate) cells: usize,
    pub(crate) frozen_rows: usize,
    pub(crate) frozen_columns: usize,
    pub(crate) overscan: usize,
}

pub(crate) struct AdmittedWindow {
    pub(crate) rows: Vec<(usize, ValueKey)>,
    pub(crate) columns: Option<Vec<(usize, ValueKey)>>,
}

impl AdmittedWindow {
    pub(crate) fn item_count(&self) -> usize {
        self.rows.len() * self.columns.as_ref().map_or(1, Vec::len)
    }

    pub(crate) fn address(&self, ordinal: usize) -> Option<(usize, Option<usize>, VirtualItemKey)> {
        if let Some(columns) = &self.columns {
            let width = columns.len();
            let (row, row_key) = self.rows.get(ordinal.checked_div(width)?)?;
            let (column, column_key) = columns.get(ordinal % width)?;
            Some((
                *row,
                Some(*column),
                VirtualItemKey::Cell {
                    row: row_key.clone(),
                    column: column_key.clone(),
                },
            ))
        } else {
            let (row, key) = self.rows.get(ordinal)?;
            Some((*row, None, VirtualItemKey::Row(key.clone())))
        }
    }

    pub(crate) fn ordinal(&self, row: usize, column: Option<usize>) -> Option<usize> {
        let row = self
            .rows
            .binary_search_by_key(&row, |(index, _)| *index)
            .ok()?;
        match (&self.columns, column) {
            (Some(columns), Some(column)) => {
                let column = columns
                    .binary_search_by_key(&column, |(index, _)| *index)
                    .ok()?;
                Some(row * columns.len() + column)
            }
            (None, None) => Some(row),
            _ => None,
        }
    }
}

/// An immutable prefix of deviations from the estimated size. Construction depends on the
/// supplied measurements, while a logical offset query never walks the provider's row count.
#[derive(Debug)]
struct AxisOffsets {
    estimate: f64,
    adjustments: Vec<(usize, f64)>,
}

impl AxisOffsets {
    fn new(axis: &VirtualAxisWindow) -> Result<Self, VirtualAdapterError> {
        let (estimate, mut adjustments) = match &axis.sizes {
            VirtualAxisSize::Fixed(size) => (f64::from(*size), Vec::new()),
            VirtualAxisSize::Estimated { estimate, measured } => {
                let estimate = f64::from(*estimate);
                (
                    estimate,
                    measured
                        .iter()
                        .map(|(&index, &size)| (index, f64::from(size) - estimate))
                        .collect(),
                )
            }
        };
        adjustments.sort_unstable_by_key(|&(index, _)| index);
        let mut sum = 0.0;
        for (_, adjustment) in &mut adjustments {
            sum += *adjustment;
            *adjustment = sum;
        }
        let offsets = Self {
            estimate,
            adjustments,
        };
        offsets
            .at(axis.count, true)
            .ok_or(VirtualAdapterError::InvalidGeometry)?;
        Ok(offsets)
    }

    fn at(&self, index: usize, measured: bool) -> Option<f32> {
        self.with_estimate(index, measured, None)
    }

    fn with_estimate(&self, index: usize, measured: bool, estimate: Option<f32>) -> Option<f32> {
        let count = self
            .adjustments
            .partition_point(|&(measured, _)| measured < index);
        let estimate = estimate.map_or(self.estimate, f64::from);
        let offset = if measured && count != 0 {
            estimate * (index - count) as f64
                + self.estimate * count as f64
                + self.adjustments[count - 1].1
        } else {
            estimate * index as f64
        } as f32;
        (offset.is_finite() && offset >= 0.0).then_some(offset)
    }
}

impl VirtualAdapterSnapshot {
    pub(crate) fn payload(&self, row: usize, column: Option<usize>) -> Option<&UiValue> {
        match &self.data {
            SnapshotData::Eager(_) if column.is_none() => self.row_at(row),
            SnapshotData::Eager(_) => None,
            SnapshotData::Window(window) => Some(&window.item(row, column)?.value),
        }
    }

    pub(crate) fn index_of_key(
        &self,
        key: &VirtualItemKey,
    ) -> Result<Option<(usize, Option<usize>)>, VirtualAdapterError> {
        self.item_indices(key)
    }

    pub(crate) fn axis_offset(
        &self,
        axis: VirtualAxis,
        index: usize,
        measured: bool,
        estimate: Option<f32>,
    ) -> Option<f32> {
        match &self.data {
            SnapshotData::Window(window) => {
                window.offset_with_estimate(axis, index, measured, estimate)
            }
            SnapshotData::Eager(data) if axis == VirtualAxis::Row && index <= data.rows.len() => {
                let offset = match &data.sizes {
                    super::VirtualRowSize::Fixed(size) => estimate.unwrap_or(*size) * index as f32,
                    super::VirtualRowSize::Measured(sizes) => sizes[..index].iter().copied().sum(),
                };
                offset.is_finite().then_some(offset)
            }
            SnapshotData::Eager(_) => None,
        }
    }

    pub(crate) fn axis_size(
        &self,
        axis: VirtualAxis,
        index: usize,
        measured: bool,
        estimate: Option<f32>,
    ) -> Option<f32> {
        match &self.data {
            SnapshotData::Window(window) => {
                let axis = window.axis(axis)?;
                if index >= axis.count {
                    return None;
                }
                Some(match &axis.sizes {
                    VirtualAxisSize::Fixed(size) => estimate.unwrap_or(*size),
                    VirtualAxisSize::Estimated {
                        estimate: fallback,
                        measured: sizes,
                    } => {
                        let fallback = estimate.unwrap_or(*fallback);
                        sizes
                            .get(&index)
                            .copied()
                            .filter(|_| measured)
                            .unwrap_or(fallback)
                    }
                })
            }
            SnapshotData::Eager(data) if axis == VirtualAxis::Row => {
                let size = self.row_size(index)?;
                Some(if matches!(data.sizes, super::VirtualRowSize::Fixed(_)) {
                    estimate.unwrap_or(size)
                } else {
                    size
                })
            }
            SnapshotData::Eager(_) => None,
        }
    }
}

type VerifiedKeys = FxHashMap<(VirtualAxis, usize), ValueKey>;

#[derive(Default)]
struct SnapshotAdmission {
    windows: FxHashMap<WindowBudget, Arc<AdmittedWindow>>,
    keys: VerifiedKeys,
}

/// Admission results for the staged adapters in one candidate pass.
#[derive(Default)]
pub(crate) struct VirtualAdmission<'a> {
    snapshots: FxHashMap<(&'a str, VirtualRevision), SnapshotAdmission>,
}

impl<'a> VirtualAdmission<'a> {
    pub(crate) fn admit(
        &mut self,
        adapter: &'a str,
        snapshot: &VirtualAdapterSnapshot,
        budget: WindowBudget,
    ) -> Result<Arc<AdmittedWindow>, VirtualAdapterError> {
        if let Some(window) = snapshot.as_window() {
            window.check_revision()?;
        }
        // The staged adapter revision identifies its immutable bands, including resolved pins.
        let revision = VirtualRevision {
            generation: snapshot.generation(),
            revision: snapshot.revision(),
        };
        let cache = self.snapshots.entry((adapter, revision)).or_default();
        let entry = match cache.windows.entry(budget) {
            Entry::Occupied(entry) => return Ok(Arc::clone(entry.get())),
            Entry::Vacant(entry) => entry,
        };
        let admitted = match &snapshot.data {
            SnapshotData::Eager(data) => {
                if budget.columns.is_some() {
                    return Err(VirtualAdapterError::Dimensions);
                }
                let indices = select_axis(
                    data.rows.len(),
                    &data.visible,
                    [&[]; 3],
                    budget.rows.min(budget.cells),
                    budget.frozen_rows,
                    budget.overscan,
                )?;
                AdmittedWindow {
                    rows: indices
                        .into_iter()
                        .map(|index| (index, data.rows[index].0.clone()))
                        .collect(),
                    columns: None,
                }
            }
            SnapshotData::Window(window) => window.admit(budget, &mut cache.keys)?,
        };
        Ok(Arc::clone(entry.insert(Arc::new(admitted))))
    }
}

impl VirtualWindowSnapshot {
    pub(super) fn same_admitted_window(&self, other: &Self) -> bool {
        self.revision == other.revision
            && Arc::ptr_eq(&self.oracle, &other.oracle)
            && Arc::ptr_eq(&self.data, &other.data)
            && self.geometry.as_ref().map(Arc::as_ptr) == other.geometry.as_ref().map(Arc::as_ptr)
            && self.persisted.as_ref().map(Arc::as_ptr) == other.persisted.as_ref().map(Arc::as_ptr)
            && self.check_revision().is_ok()
    }

    /// Validates axis bounds, identities, and supplied items for a windowed snapshot.
    pub fn new(
        revision: VirtualRevision,
        oracle: Arc<dyn VirtualKeyOracle>,
        rows: VirtualAxisWindow,
        columns: Option<VirtualAxisWindow>,
        items: impl IntoIterator<Item = VirtualWindowItem>,
    ) -> Result<Self, VirtualAdapterError> {
        if revision.generation == 0 || oracle.revision() != revision {
            return Err(VirtualAdapterError::StaleRevision);
        }
        rows.validate()?;
        if let Some(columns) = &columns {
            columns.validate()?;
        }
        let row_offsets = AxisOffsets::new(&rows)?;
        let column_offsets = columns.as_ref().map(AxisOffsets::new).transpose()?;
        let mut values = FxHashMap::default();
        let mut targets = super::VirtualWriteTargets::default();
        for mut item in items {
            let coord = (item.row, item.column);
            if item.row >= rows.count
                || match (&columns, item.column) {
                    (None, None) => false,
                    (Some(axis), Some(index)) => index >= axis.count,
                    _ => true,
                }
            {
                return Err(VirtualAdapterError::InvalidWindow);
            }
            targets.admit(&item)?;
            item.fields.sort_unstable_by(|a, b| a.field.cmp(&b.field));
            if values.insert(coord, item).is_some() {
                return Err(VirtualAdapterError::InvalidWindow);
            }
        }
        Ok(Self {
            revision,
            oracle,
            data: Arc::new(WindowData {
                rows,
                columns,
                row_offsets,
                column_offsets,
                items: values,
            }),
            geometry: None,
            persisted: None,
        })
    }

    /// Pins live business keys in addition to the requested visible, sticky and pinned bands.
    /// Supply item payloads and, for positioned grids, offsets for the selected tracks.
    /// Each key is resolved against this revision when the adapter input is staged.
    pub fn with_persisted_keys(mut self, keys: impl IntoIterator<Item = VirtualKeyLease>) -> Self {
        let keys: Vec<_> = keys.into_iter().collect();
        self.persisted = (!keys.is_empty()).then(|| {
            Arc::new(PersistedKeys {
                keys,
                rows: Vec::new(),
                columns: Vec::new(),
            })
        });
        self
    }

    /// Adds persisted keys while retaining the caller's existing requests.
    pub fn pin_keys(self, keys: impl IntoIterator<Item = VirtualKeyLease>) -> Self {
        let pins: Vec<_> = self
            .persisted
            .iter()
            .flat_map(|pins| pins.keys.iter().cloned())
            .chain(keys)
            .collect();
        self.with_persisted_keys(pins)
    }

    /// Returns the persisted keys carried by the snapshot. Published snapshots contain the
    /// admitted set after expired requests and duplicates have been discarded.
    pub fn persisted_keys(&self) -> impl Iterator<Item = &VirtualItemKey> {
        self.persisted
            .iter()
            .flat_map(|pins| pins.keys.iter().map(VirtualKeyLease::key))
    }

    pub(super) fn resolve_persisted_keys(
        &mut self,
        mut resolve: impl FnMut(&VirtualKeyLease) -> Option<(usize, Option<usize>)>,
    ) {
        let Some(pins) = &self.persisted else { return };
        let mut keys = Vec::new();
        let mut rows = Vec::new();
        let mut columns = Vec::new();
        let mut seen = FxHashSet::default();
        for lease in &pins.keys {
            if let Some((row, column)) = resolve(lease)
                && seen.insert(lease.key())
            {
                keys.push(lease.clone());
                rows.push(row);
                columns.extend(column);
            }
        }
        for axis in [&mut rows, &mut columns] {
            axis.sort_unstable();
            axis.dedup();
        }
        self.persisted = (!keys.is_empty()).then(|| {
            Arc::new(PersistedKeys {
                keys,
                rows,
                columns,
            })
        });
    }

    /// Enables provider-positioned layout and clipping for a two-dimensional viewport.
    /// `size` is the viewport's logical `[width, height]`. Provide each admitted non-frozen
    /// track's start relative to the scrolling body's leading edge. Starts may be negative.
    /// Frozen tracks start at the viewport's top and left and use this revision's axis sizes.
    ///
    /// Use one direct virtual loop in a matching, non-scrolling viewport. The adapter owns
    /// root placement, size and clipping. Put independent transforms or clips on descendants.
    /// Publish a new revision when scrolling, adjusting measurements, or resizing the viewport.
    pub fn with_grid_geometry(
        mut self,
        size: [f32; 2],
        row_offsets: impl IntoIterator<Item = (usize, f32)>,
        column_offsets: impl IntoIterator<Item = (usize, f32)>,
    ) -> Result<Self, VirtualAdapterError> {
        let columns = self
            .data
            .columns
            .as_ref()
            .ok_or(VirtualAdapterError::Dimensions)?;
        self.geometry = Some(Arc::new(GridGeometry::new(
            [&self.data.rows, columns],
            size,
            row_offsets,
            column_offsets,
        )?));
        Ok(self)
    }

    pub(crate) fn grid_placement(
        &self,
        admitted: &AdmittedWindow,
        budget: WindowBudget,
    ) -> Result<Option<GridPlacement>, VirtualAdapterError> {
        self.geometry
            .as_ref()
            .zip(self.data.columns.as_ref())
            .map(|(geometry, columns)| {
                geometry.resolve([&self.data.rows, columns], admitted, budget)
            })
            .transpose()
    }

    /// Returns the generation and revision pinned by the window.
    pub fn revision(&self) -> VirtualRevision {
        self.revision
    }

    /// Returns the requested axis if present in the snapshot.
    pub fn axis(&self, axis: VirtualAxis) -> Option<&VirtualAxisWindow> {
        match axis {
            VirtualAxis::Row => Some(&self.data.rows),
            VirtualAxis::Column => self.data.columns.as_ref(),
        }
    }

    /// Returns the logical start of an item, or total content extent at `count`.
    /// Pass `false` when measurements from this snapshot were made with stale constraints.
    pub fn axis_offset(&self, axis: VirtualAxis, index: usize, measured: bool) -> Option<f32> {
        self.offset_with_estimate(axis, index, measured, None)
    }

    fn offset_with_estimate(
        &self,
        axis: VirtualAxis,
        index: usize,
        measured: bool,
        estimate: Option<f32>,
    ) -> Option<f32> {
        let offsets = match axis {
            VirtualAxis::Row => &self.data.row_offsets,
            VirtualAxis::Column => self.data.column_offsets.as_ref()?,
        };
        (index <= self.axis(axis)?.count)
            .then(|| offsets.with_estimate(index, measured, estimate))
            .flatten()
    }

    /// Returns a supplied row or cell by its logical indices.
    pub fn item(&self, row: usize, column: Option<usize>) -> Option<&VirtualWindowItem> {
        self.data.items.get(&(row, column))
    }

    /// Finds the stable key at a logical index using the snapshot or its oracle.
    pub fn key_at(
        &self,
        axis: VirtualAxis,
        index: usize,
    ) -> Result<Option<ValueKey>, VirtualAdapterError> {
        self.check_revision()?;
        if self.axis(axis).is_none_or(|data| index >= data.count) {
            return Ok(None);
        }
        let key = self.oracle.key_at(self.revision, axis, index)?;
        self.check_revision()?;
        let key = key
            .filter(stable_key)
            .ok_or(VirtualAdapterError::InvalidKey)?;
        let reverse = self.oracle.index_of(self.revision, axis, &key)?;
        self.check_revision()?;
        if reverse != Some(index) {
            return Err(VirtualAdapterError::InvalidKey);
        }
        Ok(Some(key))
    }

    /// Finds the logical index for a stable key using the snapshot or its oracle.
    pub fn index_of(
        &self,
        axis: VirtualAxis,
        key: &ValueKey,
    ) -> Result<Option<usize>, VirtualAdapterError> {
        self.check_revision()?;
        if self.axis(axis).is_none() {
            return Ok(None);
        }
        if !stable_key(key) {
            return Err(VirtualAdapterError::InvalidKey);
        }
        let index = self.oracle.index_of(self.revision, axis, key)?;
        self.check_revision()?;
        if let Some(index) = index
            && self.key_at(axis, index)?.as_ref() != Some(key)
        {
            return Err(VirtualAdapterError::InvalidKey);
        }
        Ok(index)
    }

    /// Resolves a business key to `(row, column)` in this revision, including off-window items.
    /// A row key belongs to a one-dimensional snapshot and resolves without a column.
    pub fn item_indices(
        &self,
        key: &VirtualItemKey,
    ) -> Result<Option<(usize, Option<usize>)>, VirtualAdapterError> {
        let (row_key, column_key) = match key {
            VirtualItemKey::Row(row) => (row, None),
            VirtualItemKey::Cell { row, column } => (row, Some(column)),
        };
        if column_key.is_some() != self.data.columns.is_some() {
            return Err(VirtualAdapterError::Dimensions);
        }
        let Some(row) = self.index_of(VirtualAxis::Row, row_key)? else {
            return Ok(None);
        };
        let column = if let Some(key) = column_key {
            let Some(column) = self.index_of(VirtualAxis::Column, key)? else {
                return Ok(None);
            };
            Some(column)
        } else {
            None
        };
        Ok(Some((row, column)))
    }

    /// Restores an anchor using only the keys captured by the caller in the prior window.
    /// Supply following neighbors nearest first, then preceding neighbors nearest first.
    /// A surviving neighbor uses its leading edge as the new anchor.
    pub fn resolve_reading_anchor(
        &self,
        axis: VirtualAxis,
        anchor: &VirtualReadingAnchor,
        neighbors: &[ValueKey],
    ) -> Result<Option<(usize, VirtualReadingAnchor)>, VirtualAdapterError> {
        if !anchor.within_item_offset.is_finite() || anchor.within_item_offset < 0.0 {
            return Err(VirtualAdapterError::InvalidWindow);
        }
        for (key, offset) in std::iter::once((&anchor.key, anchor.within_item_offset))
            .chain(neighbors.iter().map(|key| (key, 0.0)))
        {
            if let Some(index) = self.index_of(axis, key)? {
                let extent = self.axis(axis).and_then(|axis| axis.size_at(index));
                let extent = extent.ok_or(VirtualAdapterError::InvalidWindow)?;
                return Ok(Some((
                    index,
                    VirtualReadingAnchor {
                        key: key.clone(),
                        within_item_offset: offset.min(extent),
                    },
                )));
            }
        }
        Ok(None)
    }

    pub(in crate::patch) fn check_revision(&self) -> Result<(), VirtualAdapterError> {
        if self.oracle.revision() == self.revision {
            Ok(())
        } else {
            Err(VirtualAdapterError::StaleRevision)
        }
    }

    fn admit(
        &self,
        budget: WindowBudget,
        verified: &mut VerifiedKeys,
    ) -> Result<AdmittedWindow, VirtualAdapterError> {
        let rows = self.data.rows.select(
            budget.rows,
            budget.frozen_rows,
            budget.overscan,
            self.persisted
                .as_ref()
                .map_or(&[], |pins| pins.rows.as_slice()),
        )?;
        let columns = match (&self.data.columns, budget.columns) {
            (None, None) => None,
            (Some(axis), Some(capacity)) => Some(
                axis.select(
                    capacity,
                    budget.frozen_columns,
                    budget.overscan,
                    self.persisted
                        .as_ref()
                        .map_or(&[], |pins| pins.columns.as_slice()),
                )?,
            ),
            _ => return Err(VirtualAdapterError::Dimensions),
        };
        let count = rows.len().checked_mul(columns.as_ref().map_or(1, Vec::len));
        if count.is_none_or(|count| count > budget.cells) {
            return Err(VirtualAdapterError::Capacity);
        }
        let mut keys = |axis, indices: Vec<usize>| {
            let mut seen = FxHashSet::default();
            indices
                .into_iter()
                .map(|index| {
                    let key = match verified.entry((axis, index)) {
                        Entry::Occupied(entry) => entry.get().clone(),
                        Entry::Vacant(entry) => {
                            let key = self
                                .key_at(axis, index)?
                                .ok_or(VirtualAdapterError::InvalidKey)?;
                            entry.insert(key.clone());
                            key
                        }
                    };
                    if !seen.insert(key.clone()) {
                        return Err(VirtualAdapterError::InvalidKey);
                    }
                    Ok((index, key))
                })
                .collect::<Result<_, _>>()
        };
        let rows: Vec<_> = keys(VirtualAxis::Row, rows)?;
        let columns = columns
            .map(|indices| keys(VirtualAxis::Column, indices))
            .transpose()?;
        for &(row, _) in &rows {
            match &columns {
                None if self.item(row, None).is_none() => {
                    return Err(VirtualAdapterError::MissingItem);
                }
                Some(columns)
                    if columns
                        .iter()
                        .any(|&(column, _)| self.item(row, Some(column)).is_none()) =>
                {
                    return Err(VirtualAdapterError::MissingItem);
                }
                _ => {}
            }
        }
        self.check_revision()?;
        Ok(AdmittedWindow { rows, columns })
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering::Relaxed};

    use super::*;

    #[derive(Debug)]
    struct FormulaOracle {
        revision: AtomicU64,
        calls: AtomicUsize,
    }

    impl VirtualKeyOracle for FormulaOracle {
        fn revision(&self) -> VirtualRevision {
            VirtualRevision {
                generation: 1,
                revision: self.revision.load(Relaxed),
            }
        }

        fn key_at(
            &self,
            _: VirtualRevision,
            _: VirtualAxis,
            index: usize,
        ) -> Result<Option<ValueKey>, VirtualAdapterError> {
            self.calls.fetch_add(1, Relaxed);
            Ok(Some(ValueKey::U64(index as u64)))
        }

        fn index_of(
            &self,
            _: VirtualRevision,
            _: VirtualAxis,
            key: &ValueKey,
        ) -> Result<Option<usize>, VirtualAdapterError> {
            self.calls.fetch_add(1, Relaxed);
            Ok(match key {
                ValueKey::U64(index) if *index < 100_000_000 => usize::try_from(*index).ok(),
                _ => None,
            })
        }
    }

    #[test]
    fn admission_and_reveal_query_only_the_requested_keys() {
        let oracle = Arc::new(FormulaOracle {
            revision: 7.into(),
            calls: 0.into(),
        });
        let axis = VirtualAxisWindow {
            count: 100_000_000,
            visible: 60..62,
            sticky: vec![0, 60],
            pinned: vec![500],
            sizes: VirtualAxisSize::Estimated {
                estimate: 18.0,
                measured: [(60, 24.0)].into_iter().collect(),
            },
        };
        let snapshot = VirtualWindowSnapshot::new(
            oracle.revision(),
            oracle.clone(),
            axis,
            None,
            [0, 59, 60, 61, 500].map(|row| VirtualWindowItem {
                row,
                column: None,
                value: UiValue::Null,
                fields: vec![],
            }),
        )
        .unwrap();
        let budget = WindowBudget {
            rows: 5,
            columns: None,
            cells: 5,
            frozen_rows: 0,
            frozen_columns: 0,
            overscan: 20,
        };
        let input = VirtualAdapterSnapshot::from(snapshot.clone());
        let mut admission = VirtualAdmission::default();
        assert_eq!(oracle.calls.load(Relaxed), 0);
        assert!(matches!(
            admission.admit("rows", &input, WindowBudget { rows: 3, ..budget }),
            Err(VirtualAdapterError::Capacity)
        ));
        assert_eq!(oracle.calls.load(Relaxed), 0);
        let window = admission.admit("rows", &input, budget).unwrap();
        assert_eq!(
            window
                .rows
                .iter()
                .map(|&(index, _)| index)
                .collect::<Vec<_>>(),
            [0, 59, 60, 61, 500]
        );
        assert!(Arc::ptr_eq(
            &window,
            &admission.admit("rows", &input, budget).unwrap(),
        ));
        assert_eq!(oracle.calls.load(Relaxed), 10);
        assert_eq!(
            snapshot.axis(VirtualAxis::Row).unwrap().size_at(60),
            Some(24.0)
        );
        assert_eq!(
            snapshot.axis(VirtualAxis::Row).unwrap().size_at(999),
            Some(18.0)
        );
        assert_eq!(
            snapshot
                .item_indices(&VirtualItemKey::Row(ValueKey::U64(90_000_000)))
                .unwrap(),
            Some((90_000_000, None))
        );
        assert_eq!(oracle.calls.load(Relaxed), 13);
        let anchor = VirtualReadingAnchor {
            key: ValueKey::U64(60),
            within_item_offset: 21.0,
        };
        assert_eq!(
            snapshot
                .resolve_reading_anchor(VirtualAxis::Row, &anchor, &[])
                .unwrap(),
            Some((60, anchor.clone())),
        );
        let missing = VirtualReadingAnchor {
            key: ValueKey::U64(100_000_000),
            ..anchor
        };
        assert_eq!(
            snapshot
                .resolve_reading_anchor(
                    VirtualAxis::Row,
                    &missing,
                    &[ValueKey::U64(61), ValueKey::U64(59)]
                )
                .unwrap(),
            Some((
                61,
                VirtualReadingAnchor {
                    key: ValueKey::U64(61),
                    within_item_offset: 0.0
                }
            )),
        );
        let calls = oracle.calls.load(Relaxed);
        oracle.revision.store(8, Relaxed);
        assert!(matches!(
            snapshot.key_at(VirtualAxis::Row, 60),
            Err(VirtualAdapterError::StaleRevision)
        ));
        assert!(matches!(
            admission.admit("rows", &input, budget),
            Err(VirtualAdapterError::StaleRevision)
        ));
        assert_eq!(oracle.calls.load(Relaxed), calls);
    }
}
