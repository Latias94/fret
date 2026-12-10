#![forbid(unsafe_code)]
//! Headless table projection, selection, and two-axis virtualization for Fret.
//!
//! [`Table`] computes the window. [`Tables`] follows a mount's deltas, and
//! [`MountedTable`] supplies pooled nodes and pointer capture for an external skin.

mod analytics;
mod auto_fit;
mod columns;
mod headers;
mod marquee;
mod mount;
mod row_geometry;
mod rows;

use std::{
    collections::{BTreeMap, HashMap, HashSet},
    ops::Range,
};

use fret_base::{SizeModel, VirtualAxis};
use fret_core::{
    SeatId, UiValue,
    behaviors::{
        CollectionTopology, ItemEligibility, SeatSelectionCursor, SelectionCore, SelectionDelta,
    },
    input::DropZone,
};
use thiserror::Error;

pub use fret_base::{PoolChange, ScrollAnchor};
pub use fret_core::behaviors::{RowKey, SelectionMode, SelectionOp};

pub use analytics::{Aggregation, ColumnFacets, Filter, RowPredicate};
pub use auto_fit::{AUTO_FIT_SAMPLE_LIMIT, AutoFitRequest};
pub use columns::{
    ColumnDef, ColumnOrderChange, ColumnPin, ColumnState, TableColumnMove, VisibleColumn,
};
pub use headers::{ColumnGroup, ColumnGroupChild, HeaderCell, HeaderKind, HeaderRow};
pub use marquee::{MarqueeTarget, TableMarquee};
pub use mount::{
    ColumnDropSlot, DATA_TABLE_TAG, MountedTable, RowMeasurementToken, TableNodeChange, Tables,
};
pub use rows::{GroupValue, Row, SortColumn, SortDirection, TableRow, TableRowKey};

use analytics::{PreparedFilter, aggregate};
use columns::{Columns, variable_axis};
use row_geometry::{MeasurementRevision, RowMeasurements, RowReading, row_size};
use rows::{RawRows, RowOrder, RowProjection};

pub type ColumnKey = RowKey;
pub const DEFAULT_ROW_HEIGHT: f32 = 24.0;

#[derive(Debug, Error, PartialEq, Eq)]
pub enum TableError {
    #[error("duplicate row key `{0}`")]
    DuplicateRow(RowKey),
    #[error("row `{row}` refers to missing parent `{parent}`")]
    MissingParent { row: RowKey, parent: RowKey },
    #[error("row parents form a cycle")]
    ParentCycle,
    #[error("duplicate column key `{0}`")]
    DuplicateColumn(ColumnKey),
    #[error("column `{0}` needs a finite width and positive, ordered finite bounds")]
    InvalidColumnSize(ColumnKey),
    #[error("duplicate column group key `{0}`")]
    DuplicateColumnGroup(RowKey),
    #[error("column `{0}` is already included in a group")]
    RepeatedGroupLeaf(ColumnKey),
    #[error("column group refers to missing column `{0}`")]
    UnknownGroupLeaf(ColumnKey),
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct CellKey {
    pub row: RowKey,
    pub column: ColumnKey,
}

/// A logical, sibling-relative move. Both endpoints are revalidated when applied.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TableRowMove {
    pub source: RowKey,
    pub target: RowKey,
    pub zone: DropZone,
}

/// Viewport geometry in logical pixels, in `[horizontal, vertical]` order.
#[derive(Debug, Clone, Copy, Default)]
pub struct WindowRequest<'a> {
    pub viewport: [f64; 2],
    pub scroll: [f64; 2],
    pub overscan: [usize; 2],
    pub row_anchor: ScrollAnchor,
    pub sticky_groups: bool,
    /// Projected data rows to keep resident, such as a focused row.
    pub pinned_rows: &'a [RowKey],
}

#[derive(Debug, Clone, PartialEq)]
pub struct VisibleRow {
    pub row: TableRow,
    /// Zero-based index in the full projected row order, including group headers.
    pub index: usize,
    pub y: f64,
    pub height: f64,
    pub sticky: bool,
    /// False for overscanned and offscreen pinned rows.
    pub visible: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub struct TableWindow {
    pub rows: Vec<VisibleRow>,
    pub columns: Vec<VisibleColumn>,
    /// Header rows from top to bottom, with cells in left, center, right order.
    pub header_groups: Vec<HeaderRow>,
    pub viewport: [f64; 2],
    pub content_size: [f64; 2],
    /// Resolved `[x, y]` after clamping and any keyed or end-anchor compensation.
    pub scroll: [f64; 2],
    /// Add to the requested scroll position before presenting this window.
    pub scroll_delta: [f64; 2],
    center_clip: Range<f64>,
    center_content: Range<f64>,
    direction: fret_core::layout::Direction,
    sticky_groups: bool,
    sticky_inset: f64,
    measurement_revision: Option<MeasurementRevision>,
    row_count: usize,
    column_count: usize,
}

impl TableWindow {
    /// Total projected body rows, including group rows but excluding the skin's header.
    pub fn row_count(&self) -> usize {
        self.row_count
    }

    /// Total visible columns, including columns outside the horizontal window.
    pub fn column_count(&self) -> usize {
        self.column_count
    }

    /// The horizontal viewport interval available to this pin region.
    pub fn column_clip(&self, pin: ColumnPin) -> Range<f64> {
        match pin {
            ColumnPin::Left => 0.0..self.center_clip.start,
            ColumnPin::None => self.center_clip.clone(),
            ColumnPin::Right => self.center_clip.end..self.viewport[0],
        }
    }
}

/// Application data and keyed table state. Scrolling reuses the last row projection.
#[derive(Debug)]
pub struct Table {
    raw: RawRows,
    columns: Columns,
    filters: Vec<Filter>,
    sort: Vec<SortColumn>,
    group_by: Option<ColumnKey>,
    toggled: HashSet<TableRowKey>,
    projection: Option<RowProjection>,
    order: RowOrder,
    previous_order: Option<RowOrder>,
    rows_dirty: bool,
    row_height: f32,
    row_axis: Option<VirtualAxis>,
    rebuild_axis: bool,
    row_axis_changed: bool,
    row_reading: Option<RowReading>,
    variable_rows: bool,
    row_sizes: HashMap<RowKey, f32>,
    pending_row_sizes: HashSet<TableRowKey>,
    row_measurements: RowMeasurements,
    selected_rows: SelectionCore<RowKey>,
    selected_cells: SelectionCore<CellKey>,
    row_selection_delta: SelectionDelta<RowKey>,
    cell_selection_delta: SelectionDelta<CellKey>,
    cell_selection_keys: Vec<CellKey>,
    binding_revision: u64,
    focus_revision: u64,
    geometry_revision: u64,
    direction: fret_core::layout::Direction,
}

impl Default for Table {
    fn default() -> Self {
        Self {
            raw: RawRows::default(),
            columns: Columns::default(),
            filters: Vec::new(),
            sort: Vec::new(),
            group_by: None,
            toggled: HashSet::new(),
            projection: None,
            order: RowOrder::default(),
            previous_order: None,
            rows_dirty: false,
            row_height: DEFAULT_ROW_HEIGHT,
            row_axis: None,
            rebuild_axis: true,
            row_axis_changed: false,
            row_reading: None,
            variable_rows: false,
            row_sizes: HashMap::new(),
            pending_row_sizes: HashSet::new(),
            row_measurements: RowMeasurements::default(),
            selected_rows: SelectionCore::default(),
            selected_cells: SelectionCore::default(),
            row_selection_delta: SelectionDelta::default(),
            cell_selection_delta: SelectionDelta::default(),
            cell_selection_keys: Vec::new(),
            binding_revision: 0,
            focus_revision: 0,
            geometry_revision: 0,
            direction: fret_core::layout::Direction::Ltr,
        }
    }
}

impl Table {
    pub fn new(columns: Vec<ColumnDef>) -> Result<Self, TableError> {
        Ok(Self {
            columns: Columns::new(columns)?,
            ..Self::default()
        })
    }

    /// Replaces the dataset atomically. Expansion follows application keys, and selection
    /// retains keys still present in the dataset.
    pub fn set_rows(&mut self, rows: Vec<Row>) -> Result<(), TableError> {
        let raw = RawRows::new(rows)?;
        self.prepare_rows();
        self.row_measurements.retain_unchanged_data(&self.raw, &raw);
        self.raw = raw;
        let raw = &self.raw;
        raw.retain_expansion_keys(&mut self.toggled);
        self.row_sizes.retain(|key, _| raw.get(key).is_some());
        self.binding_revision = self.binding_revision.wrapping_add(1);
        self.invalidate_focus_requests();
        self.invalidate_projection();
        self.rebuild_row_order(true);
        Ok(())
    }

    pub fn row(&self, key: &str) -> Option<&Row> {
        self.raw.get(key)
    }

    /// Requests an in-place bind refresh, for example after changing the skin palette.
    pub fn refresh_bindings(&mut self) {
        self.binding_revision = self.binding_revision.wrapping_add(1);
        self.rebuild_axis |= self.row_measurements.invalidate_content();
    }

    fn invalidate_focus_requests(&mut self) {
        self.focus_revision = self.focus_revision.wrapping_add(1);
    }

    /// Replaces columns and removes selections for deleted columns.
    pub fn set_columns(&mut self, columns: Vec<ColumnDef>) -> Result<(), TableError> {
        let mut columns = Columns::new(columns)?;
        columns.retain_groups_from(&self.columns);
        self.prepare_rows();
        let previous = std::mem::replace(&mut self.columns, columns);
        self.invalidate_row_measurements();
        self.geometry_changed(true);
        retain_selected_cells(
            &mut self.selected_cells,
            &mut self.cell_selection_delta,
            &self.raw,
            (&self.order, &previous),
            (&self.order, &self.columns),
        );
        Ok(())
    }

    pub fn columns(&self) -> &[ColumnDef] {
        self.columns.definitions()
    }

    pub fn column(&self, key: &str) -> Option<&ColumnDef> {
        self.columns.get(key)
    }

    /// Sets the header tree atomically. Columns outside the tree are top-level leaves.
    pub fn set_column_groups(&mut self, groups: Vec<ColumnGroup>) -> Result<(), TableError> {
        self.columns.set_groups(groups)?;
        self.geometry_changed(true);
        Ok(())
    }

    pub fn set_column_visible(&mut self, key: &str, visible: bool) -> bool {
        let changed = self.columns.set_visible(key, visible);
        if changed {
            self.invalidate_row_measurements();
        }
        self.geometry_changed(changed);
        changed
    }

    pub fn set_column_pin(&mut self, key: &str, pin: ColumnPin) -> bool {
        let changed = self.columns.set_pin(key, pin);
        self.geometry_changed(changed);
        changed
    }

    /// Sets an authoritative column width, clamped to its bounds. Returns whether the width changed.
    pub fn set_column_size(&mut self, key: &str, size: f64) -> bool {
        if size.is_finite() {
            self.columns.revise(key);
        }
        self.resize_column(key, size)
    }

    fn resize_column(&mut self, key: &str, size: f64) -> bool {
        let changed = self.columns.set_size(key, size);
        if changed {
            self.invalidate_row_measurements();
        }
        self.geometry_changed(changed);
        changed
    }

    /// Moves a column in author order, independent of its pinned region.
    pub fn move_column(&mut self, key: &str, index: usize) -> bool {
        let changed = self.columns.move_column(key, index);
        self.geometry_changed(changed);
        changed
    }

    /// Applies a keyed drop within a pin region and reports the committed author-order change.
    pub fn apply_column_move(&mut self, movement: &TableColumnMove) -> Option<ColumnOrderChange> {
        let (from, to) = self.columns.relative_move_indices(movement)?;
        self.move_column(&movement.source, to)
            .then(|| ColumnOrderChange {
                column: movement.source.clone(),
                from,
                to,
            })
    }

    pub fn column_state(&self) -> Vec<ColumnState> {
        self.columns()
            .iter()
            .map(|column| ColumnState {
                key: column.key.to_string(),
                size: column.size,
                visible: column.visible,
                pin: column.pin,
            })
            .collect()
    }

    /// Restores known columns atomically. Newly defined columns follow the saved order.
    pub fn restore_column_state(&mut self, state: &[ColumnState]) -> Result<(), TableError> {
        let mut restored = HashSet::with_capacity(state.len());
        let mut columns = Vec::with_capacity(self.columns().len());
        for saved in state {
            if let Some(mut column) = self.column(&saved.key).cloned() {
                if !restored.insert(saved.key.as_str()) {
                    return Err(TableError::DuplicateColumn(column.key));
                }
                column.size = saved.size;
                column.visible = saved.visible;
                column.pin = saved.pin;
                columns.push(column);
            }
        }
        columns.extend(
            self.columns()
                .iter()
                .filter(|column| !restored.contains(column.key.as_str()))
                .cloned(),
        );
        self.set_columns(columns)
    }

    pub fn row_height(&self) -> f32 {
        self.row_height
    }

    /// Sets a positive finite row height and reports whether it changed.
    pub fn set_row_height(&mut self, height: f32) -> bool {
        if !(height.is_finite() && height > 0.0) || height == self.row_height {
            return false;
        }
        self.row_height = height;
        self.geometry_changed(true);
        self.rebuild_axis = true;
        true
    }

    /// Overrides a data row's height or clears the override. Updates take effect on the next window.
    pub fn resize_row(&mut self, key: &str, height: Option<f32>) -> bool {
        let Some(row) = self.raw.get(key) else {
            return false;
        };
        if height.is_some_and(|height| !height.is_finite() || height <= 0.0)
            || self.row_sizes.get(key).copied() == height
        {
            return false;
        }
        if let Some(height) = height {
            self.row_sizes.insert(row.key.clone(), height);
        } else {
            self.row_sizes.remove(key);
        }
        self.pending_row_sizes
            .insert(TableRowKey::Data(row.key.clone()));
        self.geometry_changed(true);
        true
    }

    /// Matching descendants retain their ancestor path. Expansion still controls disclosure.
    pub fn set_filters(&mut self, filters: Vec<Filter>) {
        if self.filters != filters {
            self.filters = filters;
            self.invalidate_focus_requests();
            self.invalidate_projection();
        }
    }

    /// Counts values and measures numeric bounds after every filter except this column's own.
    /// Includes collapsed records. Missing cells contribute to the null bucket.
    pub fn column_facets(&self, column: &str) -> Option<ColumnFacets> {
        self.column(column)?;
        let filters: Vec<_> = self
            .filters
            .iter()
            .filter(|filter| filter.column().is_none_or(|key| key != column))
            .map(PreparedFilter::from)
            .collect();
        Some(ColumnFacets::collect(
            self.raw
                .iter()
                .filter(|row| filters.iter().all(|filter| filter.matches(row)))
                .map(|row| row.cell(column).unwrap_or(&UiValue::Null)),
        ))
    }

    /// Aggregates all directly matching records in this group, including collapsed descendants.
    pub fn group_aggregates(
        &mut self,
        group: &TableRowKey,
        specs: &BTreeMap<ColumnKey, Aggregation>,
    ) -> Option<BTreeMap<ColumnKey, UiValue>> {
        self.prepare_projection();
        Some(aggregate(
            self.raw.group_members(self.projection.as_ref()?, group)?,
            specs,
        ))
    }

    /// Aggregates directly matching records across the table, independent of the window.
    pub fn footer_aggregates(
        &mut self,
        specs: &BTreeMap<ColumnKey, Aggregation>,
    ) -> BTreeMap<ColumnKey, UiValue> {
        self.prepare_projection();
        let projection = self
            .projection
            .as_ref()
            .expect("initialized row projection");
        aggregate(self.raw.matching(projection), specs)
    }

    /// Sorts booleans, numbers, and strings in that type order. Missing or other values sort last.
    pub fn set_sort(&mut self, sort: Vec<SortColumn>) {
        if self.sort != sort {
            self.sort = sort;
            self.invalidate_projection();
        }
    }

    /// Sorting priority in primary-to-secondary order.
    pub fn sort_spec(&self) -> &[SortColumn] {
        &self.sort
    }

    fn toggle_sort_column(&mut self, column: &ColumnKey, append: bool) -> bool {
        if !self.column(column).is_some_and(|def| def.visible) {
            return false;
        }
        if append {
            if let Some(sort) = self.sort.iter_mut().find(|sort| sort.column == *column) {
                sort.direction = reversed_sort(sort.direction);
            } else {
                self.sort.push(SortColumn {
                    column: column.clone(),
                    direction: SortDirection::Ascending,
                });
            }
            self.invalidate_projection();
        } else {
            let direction = self
                .sort
                .first()
                .filter(|sort| sort.column == *column)
                .map_or(SortDirection::Ascending, |sort| {
                    reversed_sort(sort.direction)
                });
            self.set_sort(vec![SortColumn {
                column: column.clone(),
                direction,
            }]);
        }
        true
    }

    /// Groups sorted roots by a column. Each root keeps its own subtree in the group.
    pub fn set_group_by(&mut self, column: Option<ColumnKey>) {
        if self.group_by != column {
            self.group_by = column;
            self.invalidate_focus_requests();
            self.invalidate_projection();
        }
    }

    /// Groups start open and data branches start closed. Overrides survive reordering.
    pub fn set_expanded(&mut self, key: TableRowKey, expanded: bool) -> bool {
        let group = matches!(key, TableRowKey::Group { .. });
        let changed = if expanded == group {
            self.toggled.remove(&key)
        } else {
            self.toggled.insert(key)
        };
        self.rows_dirty |= changed;
        self.geometry_changed(changed);
        if changed && !expanded {
            self.invalidate_focus_requests();
        }
        changed
    }

    pub fn row_order(&mut self) -> &[TableRow] {
        self.prepare_rows();
        &self.order.rows
    }

    fn geometry_changed(&mut self, changed: bool) {
        if changed {
            self.geometry_revision = self.geometry_revision.wrapping_add(1);
        }
    }

    fn invalidate_projection(&mut self) {
        self.geometry_changed(true);
        self.projection = None;
        self.rows_dirty = true;
    }

    fn prepare_rows(&mut self) {
        if self.rows_dirty {
            self.rebuild_row_order(false);
        }
    }

    fn prepare_projection(&mut self) {
        self.projection.get_or_insert_with(|| {
            self.raw
                .project(&self.filters, &self.sort, self.group_by.as_ref())
        });
    }

    fn rebuild_row_order(&mut self, replaced: bool) {
        self.prepare_projection();
        let projection = self
            .projection
            .as_ref()
            .expect("initialized row projection");
        let order = self.raw.flatten(projection, &self.toggled);
        let previous = std::mem::replace(&mut self.order, order);
        if replaced {
            self.selected_rows.retain_with_topology(
                &previous.selection(&self.raw, |_| true),
                &self.order.selection(&self.raw, |_| true),
                &mut self.row_selection_delta,
                |_, _| true,
            );
            self.row_selection_delta.clear();
            retain_selected_cells(
                &mut self.selected_cells,
                &mut self.cell_selection_delta,
                &self.raw,
                (&previous, &self.columns),
                (&self.order, &self.columns),
            );
        }
        if self.row_reading.is_some() && self.previous_order.is_none() {
            self.previous_order = Some(previous);
        }
        self.row_measurements.projected_order_changed();
        self.rows_dirty = false;
        self.rebuild_axis = true;
    }

    /// Reorders projected siblings in source order. A configured sort, a cross-group move,
    /// or a move into another row is not a manual reorder.
    pub fn can_move_row(&mut self, movement: &TableRowMove) -> bool {
        self.prepare_rows();
        let (Some(source), Some(target)) = (self.row(&movement.source), self.row(&movement.target))
        else {
            return false;
        };
        self.sort.is_empty()
            && source.key != target.key
            && source.parent == target.parent
            && matches!(movement.zone, DropZone::Before | DropZone::After)
            && self.order.positions.contains_key(&source.key)
            && self.order.positions.contains_key(&target.key)
            && (source.parent.is_some()
                || self.group_by.as_ref().is_none_or(|column| {
                    GroupValue::of(source.cell(column).unwrap_or(&fret_core::UiValue::Null))
                        == GroupValue::of(target.cell(column).unwrap_or(&fret_core::UiValue::Null))
                }))
    }

    /// Applies the same rule used to prepare keyboard, gamepad, or pointer drop intents.
    pub fn apply_row_move(&mut self, movement: &TableRowMove) -> bool {
        if !self.can_move_row(movement)
            || !self.raw.move_relative(
                &movement.source,
                &movement.target,
                movement.zone == DropZone::After,
            )
        {
            return false;
        }
        self.invalidate_projection();
        true
    }

    pub fn set_selection_mode(&mut self, rows: SelectionMode, cells: SelectionMode) {
        if self.selected_rows.mode() != rows {
            self.selected_rows = SelectionCore::new(rows);
        }
        if self.selected_cells.mode() != cells {
            self.selected_cells = SelectionCore::new(cells);
        }
    }

    pub fn row_selection(&self) -> &SelectionCore<RowKey> {
        &self.selected_rows
    }

    pub fn select_all_rows(&mut self) -> bool {
        self.select_all_rows_for_seat(SeatId::PRIMARY, |_| true)
    }

    fn select_all_rows_for_seat(
        &mut self,
        seat: SeatId,
        eligible: impl Fn(&RowKey) -> bool,
    ) -> bool {
        self.prepare_rows();
        if self.selected_rows.mode() != SelectionMode::Multiple {
            return false;
        }
        let topology = self.order.selection(&self.raw, eligible);
        let Some(first) = topology
            .presentation_order()
            .find(|key| topology.eligibility(key).is_selectable())
        else {
            return false;
        };
        seed_anchor(&mut self.selected_rows, seat, first);
        self.selected_rows
            .select_all(&topology, &mut self.row_selection_delta);
        self.row_selection_delta.clear();
        true
    }

    /// Selects a projected data row, using the current presentation order for a range.
    pub fn select_row(&mut self, row: &str, extend: bool, toggle: bool) -> bool {
        self.select_projected_row(SeatId::PRIMARY, row, selection_op(extend, toggle), |_| true)
    }

    fn select_projected_row(
        &mut self,
        seat: SeatId,
        row: &str,
        op: SelectionOp,
        eligible: impl Fn(&RowKey) -> bool,
    ) -> bool {
        self.prepare_rows();
        let Some((key, _)) = self.order.positions.get_key_value(row) else {
            return false;
        };
        let topology = self.order.selection(&self.raw, eligible);
        if !topology.eligibility(key).is_selectable() {
            return false;
        }
        self.selected_rows
            .select(seat, key, op, &topology, &mut self.row_selection_delta);
        self.row_selection_delta.clear();
        true
    }

    pub fn cell_selected(&self, row: &str, column: &str) -> bool {
        let (Some(row), Some(column)) = (self.raw.get(row), self.columns.get(column)) else {
            return false;
        };
        self.selected_cells.contains(&CellKey {
            row: row.key.clone(),
            column: column.key.clone(),
        })
    }

    /// Yields selected `(row, column)` keys, including selections outside the current window.
    pub fn selected_cells(&self) -> impl Iterator<Item = (&str, &str)> {
        self.selected_cells
            .iter()
            .map(|key| (key.row.as_str(), key.column.as_str()))
    }

    /// Extending a cell selection selects a rectangle in the projected rows and visible columns.
    pub fn select_cell(&mut self, row: &str, column: &str, extend: bool, toggle: bool) -> bool {
        let (Some(row), Some(column)) = (self.raw.get(row), self.columns.get(column)) else {
            return false;
        };
        let key = CellKey {
            row: row.key.clone(),
            column: column.key.clone(),
        };
        self.select_projected_cell(SeatId::PRIMARY, &key, selection_op(extend, toggle), |_| {
            true
        })
    }

    fn select_projected_cell(
        &mut self,
        seat: SeatId,
        key: &CellKey,
        op: SelectionOp,
        eligible: impl Fn(&CellKey) -> bool,
    ) -> bool {
        self.prepare_rows();
        let (Some(&(_, row_index)), Some(column_index)) = (
            self.order.positions.get(&key.row),
            self.columns.rank(&key.column),
        ) else {
            return false;
        };
        if !eligible(key) {
            return false;
        }
        if op == SelectionOp::Extend
            && self.selected_cells.mode() == SelectionMode::Multiple
            && let Some(anchor) = self
                .selected_cells
                .cursor(seat)
                .and_then(|cursor| cursor.anchor.as_ref())
            && let Some(&(_, first_row)) = self.order.positions.get(&anchor.row)
            && let Some(first_column) = self.columns.rank(&anchor.column)
        {
            let rows = first_row.min(row_index)..=first_row.max(row_index);
            let columns = first_column.min(column_index)..first_column.max(column_index) + 1;
            let range = self.order.selectable[rows].iter().flat_map(|row| {
                self.columns
                    .keys(columns.clone())
                    .map(move |column| CellKey {
                        row: row.clone(),
                        column: column.clone(),
                    })
            });
            self.cell_selection_keys.extend(range);
        }
        let keys = if self.cell_selection_keys.is_empty() {
            std::slice::from_ref(key)
        } else {
            &self.cell_selection_keys
        };
        let topology = CellSelection {
            keys,
            eligibility: |key: &CellKey| {
                let mut flags = ItemEligibility::EXISTS | ItemEligibility::VISIBLE;
                flags.set(ItemEligibility::SELECTABLE, eligible(key));
                flags
            },
        };
        self.selected_cells
            .select(seat, key, op, &topology, &mut self.cell_selection_delta);
        self.cell_selection_keys.clear();
        self.cell_selection_delta.clear();
        true
    }

    pub fn clear_selection(&mut self) {
        self.selected_rows.clear(&mut self.row_selection_delta);
        self.selected_cells.clear(&mut self.cell_selection_delta);
        self.row_selection_delta.clear();
        self.cell_selection_delta.clear();
    }

    fn page_row(&self, index: usize, viewport: f64, forward: bool) -> Option<usize> {
        let axis = self.row_axis.as_ref()?;
        let offset = axis.prefix(index);
        let next = if forward {
            axis.lookup(offset + viewport).max(index.saturating_add(1))
        } else {
            axis.lookup((offset - viewport).max(0.0))
                .min(index.saturating_sub(1))
        };
        Some(next.min(axis.band_count().saturating_sub(1)))
    }

    fn update_row_axis(&mut self) {
        if !self.rebuild_axis && self.row_axis.is_some() && self.pending_row_sizes.is_empty() {
            return;
        }
        self.row_axis_changed = true;
        let default_height = self.row_height;
        let overrides = &self.row_sizes;
        let measurements = &self.row_measurements;
        let size = |row: &TableRow| row_size(row, default_height, overrides, measurements);
        if std::mem::take(&mut self.rebuild_axis) || self.row_axis.is_none() || !self.variable_rows
        {
            self.variable_rows = !overrides.is_empty() || measurements.has_sizes();
            self.row_axis = Some(if self.variable_rows {
                variable_axis(self.order.rows.iter().map(size).collect())
            } else {
                VirtualAxis::new(
                    self.order.rows.len(),
                    1,
                    SizeModel::Uniform(f64::from(default_height)),
                )
                .expect("positive finite row height")
            });
            self.pending_row_sizes.clear();
        }
        let axis = self.row_axis.as_mut().expect("initialized row axis");
        for key in self.pending_row_sizes.drain() {
            if let Some(index) = self.order.index(&key) {
                axis.resize(index, size(&self.order.rows[index]));
            }
        }
    }

    /// Plans both axes and computes sticky positions. Feed the resolved scroll back on the next frame.
    pub fn window(&mut self, request: WindowRequest<'_>) -> TableWindow {
        self.plan_window(request, false)
    }

    /// Plans an explicit scroll against the latest geometry, even if the requested
    /// offset equals the last resolved offset.
    pub fn window_at(&mut self, request: WindowRequest<'_>) -> TableWindow {
        self.plan_window(request, true)
    }

    fn plan_window(&mut self, request: WindowRequest<'_>, explicit_scroll: bool) -> TableWindow {
        self.prepare_rows();
        let viewport = request.viewport.map(|size| finite(size).max(0.0));
        let scroll = request.scroll.map(finite);
        self.update_measurement_width(viewport[0]);
        let count = self.order.rows.len();
        self.update_row_axis();
        let axis = self.row_axis.as_ref().expect("initialized row axis");
        let axis_changed = std::mem::take(&mut self.row_axis_changed);
        let previous_order = self.previous_order.take();
        let y = self
            .row_reading
            .take()
            .filter(|reading| !explicit_scroll && reading.matches_scroll(scroll[1]))
            .map_or(scroll[1], |reading| {
                if axis_changed {
                    reading.restore(
                        axis,
                        &self.order,
                        previous_order.as_ref(),
                        viewport[1],
                        request.row_anchor,
                        request.sticky_groups,
                    )
                } else {
                    reading.scroll
                }
            });
        let frame = axis.begin_frame(y, viewport[1], ScrollAnchor::Start);
        let pinned: Vec<_> = request
            .pinned_rows
            .iter()
            .filter_map(|key| self.order.positions.get(key).map(|&(index, _)| index))
            .collect();
        let sticky_headers = if request.sticky_groups {
            self.order.groups.as_slice()
        } else {
            &[]
        };
        let row_plan = axis.plan(&frame, request.overscan[1], sticky_headers, &pinned);
        let sticky_inset = row_plan.sticky.map_or(0.0, |header| {
            let height = axis.prefix(header.index + 1) - axis.prefix(header.index);
            (header.offset + height).clamp(0.0, viewport[1])
        });
        self.row_reading = RowReading::capture(
            axis,
            &self.order,
            row_plan.scroll_offset,
            viewport[1],
            sticky_inset,
        );
        let split_pins = row_plan
            .pinned_indices
            .partition_point(|&index| index < row_plan.window.start);
        let (before, after) = row_plan.pinned_indices.split_at(split_pins);
        let mut next_index = usize::MAX;
        let mut start = 0.0;
        let rows = before
            .iter()
            .copied()
            .chain(row_plan.window.clone())
            .chain(after.iter().copied())
            .map(|index| {
                if index != next_index {
                    start = axis.prefix(index);
                }
                let row = &self.order.rows[index];
                let height = row_size(
                    row,
                    self.row_height,
                    &self.row_sizes,
                    &self.row_measurements,
                );
                let sticky = row_plan.sticky.filter(|header| header.index == index);
                let visible = VisibleRow {
                    row: row.clone(),
                    index,
                    y: sticky.map_or(start - row_plan.scroll_offset, |header| header.offset),
                    height,
                    sticky: sticky.is_some(),
                    visible: sticky.is_some() || row_plan.visible.contains(&index),
                };
                next_index = index + 1;
                start += height;
                visible
            })
            .collect();
        let columns =
            self.columns
                .window(viewport[0], scroll[0], request.overscan[0], self.direction);
        TableWindow {
            rows,
            columns: columns.columns,
            header_groups: columns.header_groups,
            viewport,
            content_size: [columns.total, axis.total_size()],
            scroll: [columns.scroll, row_plan.scroll_offset],
            scroll_delta: [
                columns.scroll - scroll[0],
                row_plan.scroll_offset - scroll[1],
            ],
            center_clip: columns.clip,
            center_content: columns.center_content,
            direction: self.direction,
            sticky_groups: request.sticky_groups,
            sticky_inset,
            measurement_revision: self.measurement_revision(),
            row_count: count,
            column_count: columns.count,
        }
    }

    fn offscreen_row(&self, index: usize, window: &TableWindow) -> Option<VisibleRow> {
        let axis = self.row_axis.as_ref()?;
        Some(VisibleRow {
            row: self.order.rows.get(index)?.clone(),
            index,
            y: axis.prefix(index) - window.scroll[1],
            height: axis.prefix(index + 1) - axis.prefix(index),
            sticky: false,
            visible: false,
        })
    }
}

// A cell operation borrows only its rectangle or the selected reanchor candidates.
struct CellSelection<'a, F> {
    keys: &'a [CellKey],
    eligibility: F,
}

impl<F: Fn(&CellKey) -> ItemEligibility> CollectionTopology<CellKey> for CellSelection<'_, F> {
    fn eligibility(&self, key: &CellKey) -> ItemEligibility {
        (self.eligibility)(key)
    }

    fn presentation_order<'a>(&'a self) -> impl DoubleEndedIterator<Item = &'a CellKey>
    where
        CellKey: 'a,
    {
        self.keys.iter()
    }

    fn range<'a>(&'a self, anchor: &CellKey, head: &CellKey) -> impl Iterator<Item = &'a CellKey>
    where
        CellKey: Eq + 'a,
    {
        let len = if self.keys.contains(anchor) && self.keys.contains(head) {
            self.keys.len()
        } else {
            0
        };
        self.keys[..len].iter()
    }
}

// Cell ranges are materialized only for a selection operation. On replacement,
// reanchor among surviving selected cells in their previous presentation order.
fn retain_selected_cells(
    selection: &mut SelectionCore<CellKey>,
    delta: &mut SelectionDelta<CellKey>,
    raw: &RawRows,
    previous: (&RowOrder, &Columns),
    current: (&RowOrder, &Columns),
) {
    let position = |(rows, columns): (&RowOrder, &Columns), key: &CellKey| {
        let &(_, row) = rows.positions.get(&key.row)?;
        Some((row, columns.rank(&key.column)?))
    };
    let candidates = |order| {
        let mut keys: Vec<_> = selection
            .iter()
            .filter(|key| position(order, key).is_some())
            .cloned()
            .collect();
        keys.sort_unstable_by_key(|key| position(order, key));
        keys
    };
    let previous_keys = candidates(previous);
    let current_keys = candidates(current);
    let eligibility = |key: &CellKey| {
        use ItemEligibility as E;
        if position(current, key).is_some() {
            E::EXISTS | E::VISIBLE | E::SELECTABLE
        } else if raw.get(&key.row).is_some() && current.1.get(&key.column).is_some() {
            E::EXISTS
        } else {
            E::empty()
        }
    };
    let previous = CellSelection {
        keys: &previous_keys,
        eligibility,
    };
    let current = CellSelection {
        keys: &current_keys,
        eligibility,
    };
    selection.retain_with_topology(&previous, &current, delta, |_, _| true);
    delta.clear();
}

fn seed_anchor<K: Clone>(selection: &mut SelectionCore<K>, seat: SeatId, key: &K) {
    if selection.mode() == SelectionMode::Multiple
        && selection
            .cursor(seat)
            .is_none_or(|cursor| cursor.anchor.is_none())
    {
        selection.set_cursor(
            seat,
            SeatSelectionCursor {
                anchor: Some(key.clone()),
                range_head: Some(key.clone()),
            },
        );
    }
}

fn finite(value: f64) -> f64 {
    if value.is_finite() { value } else { 0.0 }
}

fn reversed_sort(direction: SortDirection) -> SortDirection {
    match direction {
        SortDirection::Ascending => SortDirection::Descending,
        SortDirection::Descending => SortDirection::Ascending,
    }
}

fn selection_op(extend: bool, toggle: bool) -> SelectionOp {
    if extend {
        SelectionOp::Extend
    } else if toggle {
        SelectionOp::Toggle
    } else {
        SelectionOp::Replace
    }
}
