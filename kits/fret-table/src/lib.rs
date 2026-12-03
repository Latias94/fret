#![forbid(unsafe_code)]
//! Headless table projection, selection, and two-axis virtualization for Fret.
//!
//! [`Table`] computes the window. [`Tables`] follows a mount's deltas, and
//! [`MountedTable`] supplies pooled nodes and pointer capture for an external skin.

mod columns;
mod mount;
mod rows;

use std::{
    collections::{HashMap, HashSet},
    ops::Range,
};

use fret_base::{ReadingAnchor, ScrollAlign, SizeModel, VirtualAxis};
use fret_core::{behaviors::SelectionModel, input::DropZone};
use thiserror::Error;

pub use fret_base::{PoolChange, ScrollAnchor};
pub use fret_core::behaviors::{RowKey, SelectionMode, SelectionOp};

pub use columns::{ColumnDef, ColumnPin, ColumnState, VisibleColumn};
pub use mount::{DATA_TABLE_TAG, MountedTable, TableNodeChange, Tables};
pub use rows::{Filter, GroupValue, Row, SortColumn, SortDirection, TableRow, TableRowKey};

use columns::{Columns, variable_axis};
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
    pub viewport: [f64; 2],
    pub content_size: [f64; 2],
    /// Resolved `[x, y]` after clamping and end-anchor compensation.
    pub scroll: [f64; 2],
    /// Add to the requested scroll position before presenting this window.
    pub scroll_delta: [f64; 2],
    center_clip: Range<f64>,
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
    row_scroll: Option<f64>,
    variable_rows: bool,
    row_sizes: HashMap<RowKey, f32>,
    pending_row_sizes: HashSet<RowKey>,
    selected_rows: SelectionModel,
    selected_cells: SelectionModel<CellKey>,
    binding_revision: u64,
    focus_revision: u64,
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
            row_scroll: None,
            variable_rows: false,
            row_sizes: HashMap::new(),
            pending_row_sizes: HashSet::new(),
            selected_rows: SelectionModel::default(),
            selected_cells: SelectionModel::default(),
            binding_revision: 0,
            focus_revision: 0,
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
        self.raw = RawRows::new(rows)?;
        let raw = &self.raw;
        raw.retain_expansion_keys(&mut self.toggled);
        self.row_sizes.retain(|key, _| raw.get(key).is_some());
        self.selected_rows.retain(|key| raw.get(key).is_some());
        self.selected_cells
            .retain(|key| raw.get(&key.row).is_some());
        self.refresh_bindings();
        self.invalidate_focus_requests();
        self.invalidate_projection();
        Ok(())
    }

    pub fn row(&self, key: &str) -> Option<&Row> {
        self.raw.get(key)
    }

    /// Requests an in-place bind refresh, for example after changing the skin palette.
    pub fn refresh_bindings(&mut self) {
        self.binding_revision = self.binding_revision.wrapping_add(1);
    }

    fn invalidate_focus_requests(&mut self) {
        self.focus_revision = self.focus_revision.wrapping_add(1);
    }

    /// Replaces columns and removes selections for deleted columns.
    pub fn set_columns(&mut self, columns: Vec<ColumnDef>) -> Result<(), TableError> {
        self.columns = Columns::new(columns)?;
        let columns = &self.columns;
        self.selected_cells
            .retain(|key| columns.get(&key.column).is_some());
        Ok(())
    }

    pub fn columns(&self) -> &[ColumnDef] {
        self.columns.definitions()
    }

    pub fn column(&self, key: &str) -> Option<&ColumnDef> {
        self.columns.get(key)
    }

    pub fn set_column_visible(&mut self, key: &str, visible: bool) -> bool {
        self.columns.set_visible(key, visible)
    }

    pub fn set_column_pin(&mut self, key: &str, pin: ColumnPin) -> bool {
        self.columns.set_pin(key, pin)
    }

    /// Clamps a finite width to the column's bounds and reports whether it changed.
    pub fn set_column_size(&mut self, key: &str, size: f64) -> bool {
        self.columns.set_size(key, size)
    }

    /// Moves a column in author order, independent of its pinned region.
    pub fn move_column(&mut self, key: &str, index: usize) -> bool {
        self.columns.move_column(key, index)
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
        self.rebuild_axis = true;
        true
    }

    /// Measures a data row or clears its override. Updates take effect on the next window.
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
        self.pending_row_sizes.insert(row.key.clone());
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

    /// Sorts booleans, numbers, and strings in that type order. Missing or other values sort last.
    pub fn set_sort(&mut self, sort: Vec<SortColumn>) {
        if self.sort != sort {
            self.sort = sort;
            self.invalidate_projection();
        }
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
        if changed && !expanded {
            self.invalidate_focus_requests();
        }
        changed
    }

    pub fn row_order(&mut self) -> &[TableRow] {
        self.prepare_rows();
        &self.order.rows
    }

    fn invalidate_projection(&mut self) {
        self.projection = None;
        self.rows_dirty = true;
    }

    fn prepare_rows(&mut self) {
        if std::mem::take(&mut self.rows_dirty) {
            let projection = self.projection.get_or_insert_with(|| {
                self.raw
                    .project(&self.filters, &self.sort, self.group_by.as_ref())
            });
            let order = self.raw.flatten(projection, &self.toggled);
            let previous = std::mem::replace(&mut self.order, order);
            if self.row_axis.is_some() && self.previous_order.is_none() {
                self.previous_order = Some(previous);
            }
            self.rebuild_axis = true;
        }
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
        if self.selected_rows.mode != rows {
            self.selected_rows = SelectionModel::new(rows);
        }
        if self.selected_cells.mode != cells {
            self.selected_cells = SelectionModel::new(cells);
        }
    }

    pub fn row_selection(&self) -> &SelectionModel {
        &self.selected_rows
    }

    pub fn select_all_rows(&mut self) -> bool {
        self.prepare_rows();
        if self.selected_rows.mode != SelectionMode::Multiple {
            return false;
        }
        let Some(first) = self.order.selectable.first() else {
            return false;
        };
        if self.selected_rows.anchor().is_none() {
            self.selected_rows
                .select(first.clone(), &[], SelectionOp::Replace);
        }
        self.selected_rows
            .extend_to(first.clone(), self.order.selectable.iter().cloned());
        true
    }

    /// Selects a projected data row, using the current presentation order for a range.
    pub fn select_row(&mut self, row: &str, extend: bool, toggle: bool) -> bool {
        self.prepare_rows();
        let Some(&(_, index)) = self.order.positions.get(row) else {
            return false;
        };
        self.selected_rows.select(
            self.order.selectable[index].clone(),
            &self.order.selectable,
            selection_op(extend, toggle),
        );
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
        self.prepare_rows();
        let (Some(&(_, row_index)), Some(column_index)) =
            (self.order.positions.get(row), self.columns.rank(column))
        else {
            return false;
        };
        let key = CellKey {
            row: self.order.selectable[row_index].clone(),
            column: self
                .columns
                .keys(column_index..column_index + 1)
                .next()
                .expect("visible column")
                .clone(),
        };
        if extend
            && self.selected_cells.mode == SelectionMode::Multiple
            && let Some(anchor) = self.selected_cells.anchor()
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
            self.selected_cells.extend_to(key, range);
        } else {
            self.selected_cells
                .select(key, &[], selection_op(false, toggle));
        }
        true
    }

    pub fn clear_selection(&mut self) {
        self.selected_rows.clear();
        self.selected_cells.clear();
    }

    fn reveal_row(&self, index: usize, offset: f64, viewport: f64) -> Option<f64> {
        self.row_axis
            .as_ref()?
            .scroll_to_index(index, ScrollAlign::Nearest, offset, viewport)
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

    /// Plans both axes and computes sticky positions. Feed the resolved scroll back on the next frame.
    pub fn window(&mut self, request: WindowRequest<'_>) -> TableWindow {
        self.prepare_rows();
        let viewport = request.viewport.map(|size| finite(size).max(0.0));
        let scroll = request.scroll.map(finite);
        let count = self.order.rows.len();
        let default_height = self.row_height;
        let size =
            |key: &str| f64::from(self.row_sizes.get(key).copied().unwrap_or(default_height));
        let previous_order = self.previous_order.take();
        let anchor = previous_order.as_ref().and_then(|previous| {
            let axis = self.row_axis.as_ref()?;
            self.row_scroll.filter(|&last| {
                (last - scroll[1]).abs() <= last.abs().max(1.0) * f64::from(f32::EPSILON)
            })?;
            let index = axis
                .lookup(scroll[1].clamp(0.0, axis.scroll_limit(viewport[1])))
                .min(previous.rows.len().checked_sub(1)?);
            Some(ReadingAnchor::capture(
                axis,
                scroll[1],
                viewport[1],
                request.row_anchor,
                index,
                previous.rows[index].key.clone(),
            ))
        });
        let old_frame = self
            .row_axis
            .as_ref()
            .filter(|_| previous_order.is_none())
            .map(|axis| axis.begin_frame(scroll[1], viewport[1], request.row_anchor));
        if std::mem::take(&mut self.rebuild_axis)
            || self.row_axis.is_none()
            || (!self.pending_row_sizes.is_empty() && !self.variable_rows)
        {
            self.variable_rows = !self.row_sizes.is_empty();
            self.row_axis = Some(if self.variable_rows {
                variable_axis(
                    self.order
                        .rows
                        .iter()
                        .map(|row| match &row.key {
                            TableRowKey::Data(key) => size(key),
                            TableRowKey::Group { .. } => f64::from(default_height),
                        })
                        .collect(),
                )
            } else {
                VirtualAxis::new(count, 1, SizeModel::Uniform(f64::from(default_height)))
                    .expect("positive finite row height")
            });
            self.pending_row_sizes.clear();
        }
        let axis = self.row_axis.as_mut().expect("initialized row axis");
        for key in self.pending_row_sizes.drain() {
            if let Some(&(index, _)) = self.order.positions.get(&key) {
                axis.resize(index, size(&key));
            }
        }
        let frame = old_frame.unwrap_or_else(|| {
            let y = anchor.as_ref().map_or(scroll[1], |anchor| {
                let previous = previous_order
                    .as_ref()
                    .expect("captured from previous order");
                let index = self.order.index(&anchor.key).or_else(|| {
                    (1..previous.rows.len()).find_map(|distance| {
                        previous
                            .rows
                            .get(anchor.index.saturating_add(distance))
                            .and_then(|row| self.order.index(&row.key))
                            .or_else(|| {
                                let index = anchor.index.checked_sub(distance)?;
                                self.order.index(&previous.rows[index].key)
                            })
                    })
                });
                anchor.restore(axis, viewport[1], index)
            });
            axis.begin_frame(y, viewport[1], request.row_anchor)
        });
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
        self.row_scroll = Some(row_plan.scroll_offset);
        let mut rows: Vec<_> = row_plan
            .indices()
            .map(|index| {
                let sticky = row_plan.sticky.filter(|header| header.index == index);
                VisibleRow {
                    row: self.order.rows[index].clone(),
                    index,
                    y: sticky
                        .map_or_else(|| axis.prefix(index) - row_plan.scroll_offset, |h| h.offset),
                    height: axis.prefix(index + 1) - axis.prefix(index),
                    sticky: sticky.is_some(),
                    visible: sticky.is_some() || row_plan.visible.contains(&index),
                }
            })
            .collect();
        if !row_plan.pinned_indices.is_empty() {
            rows.sort_unstable_by_key(|row| row.index);
        }
        let columns = self
            .columns
            .window(viewport[0], scroll[0], request.overscan[0]);
        TableWindow {
            rows,
            columns: columns.columns,
            viewport,
            content_size: [columns.total, axis.total_size()],
            scroll: [columns.scroll, row_plan.scroll_offset],
            scroll_delta: [
                columns.scroll - scroll[0],
                row_plan.scroll_offset - scroll[1],
            ],
            center_clip: columns.clip,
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

fn finite(value: f64) -> f64 {
    if value.is_finite() { value } else { 0.0 }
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
