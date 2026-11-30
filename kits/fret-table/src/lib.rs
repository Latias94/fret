//! Headless table projection, selection, and two-axis virtualization for Fret.
//!
//! [`Table`] computes the window. [`Tables`] follows a mount's deltas, and
//! [`MountedTable`] supplies pooled nodes and pointer capture for an external skin.

mod columns;
mod mount;
mod rows;

use std::{collections::HashSet, ops::Range};

use fret_core::behaviors::SelectionModel;
use fret_widgets::virtual_list::{SizeModel, VirtualAxis};
use thiserror::Error;

pub use fret_core::behaviors::{RowKey, SelectionMode, SelectionOp};
pub use fret_widgets::virtual_list::{PoolChange, ScrollAnchor};

pub use columns::{ColumnDef, ColumnPin, VisibleColumn};
pub use mount::{DATA_TABLE_TAG, MountedTable, TableNodeChange, Tables};
pub use rows::{Filter, GroupValue, Row, SortColumn, SortDirection, TableRow, TableRowKey};

use columns::Columns;
use rows::{RawRows, RowOrder};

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

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct CellKey {
    pub row: RowKey,
    pub column: ColumnKey,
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
    order: RowOrder,
    rows_dirty: bool,
    row_height: f32,
    row_axis: Option<(usize, f32, VirtualAxis)>,
    selected_rows: SelectionModel,
    selected_cells: SelectionModel,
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
            order: RowOrder::default(),
            rows_dirty: false,
            row_height: DEFAULT_ROW_HEIGHT,
            row_axis: None,
            selected_rows: SelectionModel::default(),
            selected_cells: SelectionModel::default(),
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
        retain_selection(&mut self.selected_rows, |key| raw.get(key).is_some());
        retain_selection(&mut self.selected_cells, |key| {
            split_selection_key(key).is_some_and(|(row, _)| raw.get(row).is_some())
        });
        self.rows_dirty = true;
        Ok(())
    }

    pub fn row(&self, key: &str) -> Option<&Row> {
        self.raw.get(key)
    }

    /// Replaces columns and removes selections for deleted columns.
    pub fn set_columns(&mut self, columns: Vec<ColumnDef>) -> Result<(), TableError> {
        self.columns = Columns::new(columns)?;
        let columns = &self.columns;
        retain_selection(&mut self.selected_cells, |key| {
            split_selection_key(key).is_some_and(|(_, column)| columns.get(column).is_some())
        });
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

    pub fn row_height(&self) -> f32 {
        self.row_height
    }

    /// Sets a positive finite row height and reports whether it changed.
    pub fn set_row_height(&mut self, height: f32) -> bool {
        if !(height.is_finite() && height > 0.0) || height == self.row_height {
            return false;
        }
        self.row_height = height;
        true
    }

    /// Matching descendants retain their ancestor path. Expansion still controls disclosure.
    pub fn set_filters(&mut self, filters: Vec<Filter>) {
        if self.filters != filters {
            self.filters = filters;
            self.rows_dirty = true;
        }
    }

    /// Sorts booleans, numbers, and strings in that type order. Missing or other values sort last.
    pub fn set_sort(&mut self, sort: Vec<SortColumn>) {
        if self.sort != sort {
            self.sort = sort;
            self.rows_dirty = true;
        }
    }

    /// Groups sorted roots by a column. Each root keeps its own subtree in the group.
    pub fn set_group_by(&mut self, column: Option<ColumnKey>) {
        if self.group_by != column {
            self.group_by = column;
            self.rows_dirty = true;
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
        changed
    }

    pub fn row_order(&mut self) -> &[TableRow] {
        self.prepare_rows();
        &self.order.rows
    }

    fn prepare_rows(&mut self) {
        if std::mem::take(&mut self.rows_dirty) {
            self.order = self.raw.project(
                &self.filters,
                &self.sort,
                self.group_by.as_ref(),
                &self.toggled,
            );
        }
    }

    pub fn set_selection_mode(&mut self, rows: SelectionMode, cells: SelectionMode) {
        for (selection, mode) in [
            (&mut self.selected_rows, rows),
            (&mut self.selected_cells, cells),
        ] {
            if selection.mode != mode {
                *selection = SelectionModel::new(mode);
            }
        }
    }

    pub fn row_selection(&self) -> &SelectionModel {
        &self.selected_rows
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
        self.selected_cells.contains(&selection_key(row, column))
    }

    /// Yields selected `(row, column)` keys, including selections outside the current window.
    pub fn selected_cells(&self) -> impl Iterator<Item = (&str, &str)> {
        self.selected_cells
            .iter()
            .filter_map(|key| split_selection_key(key))
    }

    /// Extending a cell selection selects a rectangle in the projected rows and visible columns.
    pub fn select_cell(&mut self, row: &str, column: &str, extend: bool, toggle: bool) -> bool {
        self.prepare_rows();
        let (Some(&(_, row_index)), Some(column_index)) =
            (self.order.positions.get(row), self.columns.rank(column))
        else {
            return false;
        };
        let key = selection_key(row, column);
        let mut range = Vec::new();
        if extend
            && self.selected_cells.mode == SelectionMode::Multiple
            && let Some(anchor) = self.selected_cells.anchor()
            && let Some((anchor_row, anchor_column)) = split_selection_key(anchor)
            && let Some(&(_, first_row)) = self.order.positions.get(anchor_row)
            && let Some(first_column) = self.columns.rank(anchor_column)
        {
            range.push(anchor.clone());
            if key != *anchor {
                let rows = first_row.min(row_index)..=first_row.max(row_index);
                let columns = first_column.min(column_index)..first_column.max(column_index) + 1;
                // Present the opposite corners as the endpoints for SelectionModel's range.
                for row in &self.order.selectable[rows] {
                    for column in self.columns.keys(columns.clone()) {
                        let cell = selection_key(row, column);
                        if cell != *anchor && cell != key {
                            range.push(cell);
                        }
                    }
                }
                range.push(key.clone());
            }
        }
        self.selected_cells
            .select(key, &range, selection_op(extend, toggle));
        true
    }

    pub fn clear_selection(&mut self) {
        self.selected_rows.clear();
        self.selected_cells.clear();
    }

    /// Plans both axes and computes sticky positions. Feed the resolved scroll back on the next frame.
    pub fn window(&mut self, request: WindowRequest<'_>) -> TableWindow {
        self.prepare_rows();
        let viewport = request.viewport.map(|size| finite(size).max(0.0));
        let scroll = request.scroll.map(finite);
        let count = self.order.rows.len();
        let row_height = self.row_height;
        let height = f64::from(row_height);
        let end_frame = self.row_axis.as_ref().and_then(|(_, _, axis)| {
            (request.row_anchor == ScrollAnchor::End)
                .then(|| axis.begin_frame(scroll[1], viewport[1], ScrollAnchor::End))
        });
        if self
            .row_axis
            .as_ref()
            .is_none_or(|&(old_count, old_height, _)| {
                (old_count, old_height) != (count, row_height)
            })
        {
            // A table has one row per band. The width of each band is planned independently.
            let axis = VirtualAxis::new(count, 1, SizeModel::Uniform(height))
                .expect("positive finite row height");
            self.row_axis = Some((count, row_height, axis));
        }
        let (_, _, axis) = self.row_axis.as_ref().expect("initialized row axis");
        let frame = end_frame
            .unwrap_or_else(|| axis.begin_frame(scroll[1], viewport[1], request.row_anchor));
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
        let rows = row_plan
            .indices()
            .map(|index| {
                let sticky = row_plan.sticky.filter(|header| header.index == index);
                VisibleRow {
                    row: self.order.rows[index].clone(),
                    index,
                    y: sticky
                        .map_or_else(|| axis.prefix(index) - row_plan.scroll_offset, |h| h.offset),
                    height,
                    sticky: sticky.is_some(),
                    visible: sticky.is_some() || row_plan.visible.contains(&index),
                }
            })
            .collect();
        let columns = self
            .columns
            .window(viewport[0], scroll[0], request.overscan[0]);
        TableWindow {
            rows,
            columns: columns.columns,
            viewport,
            content_size: [columns.total, axis.total_size()],
            scroll: [columns.scroll, row_plan.scroll_offset],
            scroll_delta: [columns.scroll - scroll[0], row_plan.scroll_delta],
            center_clip: columns.clip,
            row_count: count,
            column_count: columns.count,
        }
    }
}

fn retain_selection(selection: &mut SelectionModel, keep: impl Fn(&str) -> bool) {
    let anchor = selection.anchor().filter(|key| keep(key));
    if anchor == selection.anchor() && selection.iter().all(|key| keep(key)) {
        return;
    }

    let kept = || selection.iter().filter(|key| keep(key));
    let anchor = anchor.or_else(|| kept().min());
    let mut next = SelectionModel::new(selection.mode);
    for key in kept().filter(|&key| Some(key) != anchor) {
        next.select(key.clone(), &[], SelectionOp::Toggle);
    }
    if let Some(key) = anchor {
        next.select(key.clone(), &[], SelectionOp::Toggle);
        if !selection.contains(key) {
            // A toggle can leave an unselected key as the range anchor.
            next.select(key.clone(), &[], SelectionOp::Toggle);
        }
    }
    *selection = next;
}

fn selection_key(row: &str, column: &str) -> RowKey {
    format!("{}:{row}{column}", row.len()).into()
}

fn split_selection_key(key: &str) -> Option<(&str, &str)> {
    let (row_len, rest) = key.split_once(':')?;
    rest.split_at_checked(row_len.parse().ok()?)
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
