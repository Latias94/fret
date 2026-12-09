#![forbid(unsafe_code)]
//! Headless grid geometry, keyed inventory, and retained nodes for `.fret` skins.

mod axis;
mod interaction;
mod marquee;
mod mount;
mod selection;

use std::{
    collections::{BTreeMap, HashMap, HashSet},
    ops::Range,
};

use fret_base::{ReadingAnchor, Typeahead};
use fret_core::{SeatId, SeatStamp, UiValue};
use thiserror::Error;

use crate::{
    axis::{Axis, FlowRows},
    interaction::Slots,
    selection::{GridSelection, Items},
};

pub use fret_base::{PoolChange, RowKey, ScrollAnchor};
pub use fret_core::SelectionCore;
pub use interaction::GRID_ITEM_DRAG;
pub use mount::{DATA_GRID_TAG, GridMounts};

#[derive(Debug, Error)]
pub enum GridError {
    #[error("grid bands require positive finite sizes and a finite total extent")]
    InvalidSize,
    #[error("viewport dimensions must be finite and nonnegative")]
    InvalidViewport,
    #[error("grid band or cell is out of bounds")]
    OutOfBounds,
    #[error("the operation is incompatible with the current grid layout or its items")]
    LayoutMismatch,
    #[error("the matrix cell is already occupied")]
    OccupiedCell,
    #[error("duplicate grid item key {0:?}")]
    DuplicateItem(RowKey),
    #[error("duplicate category key {0:?}")]
    DuplicateCategory(RowKey),
    #[error("invalid or missing data_grid property `{0}`")]
    InvalidProp(&'static str),
    #[error(transparent)]
    Tree(#[from] fret_core::TreeError),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Cell {
    pub row: usize,
    pub column: usize,
}

impl Cell {
    pub const fn new(row: usize, column: usize) -> Self {
        Self { row, column }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct GridItem {
    pub key: RowKey,
    pub value: UiValue,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GridCategory {
    pub key: RowKey,
    pub label: String,
}

/// A row-major run of responsive tiles, optionally preceded by a full-width header.
#[derive(Debug, Default, Clone, PartialEq)]
pub struct GridSection {
    pub category: Option<GridCategory>,
    pub items: Vec<GridItem>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum GridLayout {
    Responsive {
        tile_width: f64,
        tile_height: f64,
        header_height: f64,
    },
    Matrix {
        row_heights: Vec<f64>,
        column_widths: Vec<f64>,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GridOptions {
    /// Number of extra bands at each end of each visible range.
    pub overscan: usize,
    pub sticky_headers: bool,
    /// Scroll anchoring for `[columns, rows]`.
    pub anchors: [ScrollAnchor; 2],
}

impl Default for GridOptions {
    fn default() -> Self {
        Self {
            overscan: 1,
            sticky_headers: true,
            anchors: [ScrollAnchor::Start; 2],
        }
    }
}

/// Retained slot identity, independent of the viewport and the item's current cell.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum GridSlot {
    Item(RowKey),
    Empty(Cell),
    Header(RowKey),
}

/// Viewport-relative logical pixels. Geometry stays in f64 until written to a `UiTree`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct GridRect {
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
}

#[derive(Debug, Clone, PartialEq)]
pub struct GridTile {
    pub slot: GridSlot,
    pub cell: Cell,
    pub rect: GridRect,
}

#[derive(Debug, PartialEq)]
pub struct GridPlan {
    pub visible_rows: Range<usize>,
    pub visible_columns: Range<usize>,
    pub rows: Range<usize>,
    pub columns: Range<usize>,
    pub content_size: [f64; 2],
    pub scroll_offset: [f64; 2],
    /// The sticky header is the last tile, above grid cells but below skin overlays.
    pub sticky: Option<RowKey>,
    pub tiles: Vec<GridTile>,
}

#[derive(Debug)]
pub struct Grid {
    geometry: Geometry,
    data: Data,
    locations: HashMap<RowKey, ItemLocation>,
    item_generation: u64,
    selection: GridSelection,
    marquee_drag: Option<marquee::MarqueeDrag>,
    typeahead: HashMap<SeatId, (SeatStamp, Typeahead)>,
    content_revision: u64,
    options: GridOptions,
    viewport: [f64; 2],
    scroll: [f64; 2],
    slots: Slots,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Place {
    Flow { section: usize, index: usize },
    Matrix(Cell),
}

#[derive(Debug, Clone, Copy)]
struct ItemLocation {
    place: Place,
    /// A model incarnation survives moves and virtual scrolling, but not removal.
    generation: u64,
}

#[derive(Debug)]
enum Data {
    Flow {
        sections: Vec<GridSection>,
        categories: HashMap<RowKey, usize>,
    },
    Matrix(BTreeMap<Cell, GridItem>),
}

impl Data {
    fn empty(responsive: bool) -> Self {
        if responsive {
            Self::Flow {
                sections: vec![GridSection::default()],
                categories: HashMap::new(),
            }
        } else {
            Self::Matrix(BTreeMap::new())
        }
    }

    fn sections(&self) -> Option<&[GridSection]> {
        match self {
            Self::Flow { sections, .. } => Some(sections),
            Self::Matrix(_) => None,
        }
    }
}

impl Grid {
    pub fn new(layout: GridLayout) -> Result<Self, GridError> {
        let data = Data::empty(matches!(layout, GridLayout::Responsive { .. }));
        let geometry = Geometry::new(layout, 0.0, data.sections().unwrap_or_default())?;
        Ok(Self {
            geometry,
            data,
            locations: HashMap::new(),
            item_generation: 0,
            selection: GridSelection::default(),
            marquee_drag: None,
            typeahead: HashMap::new(),
            content_revision: 0,
            options: GridOptions::default(),
            viewport: [0.0; 2],
            scroll: [0.0; 2],
            slots: Slots::default(),
        })
    }

    /// Reshapes a populated grid in place. Switching modes is available for empty grids.
    pub fn set_layout(&mut self, layout: GridLayout) -> Result<(), GridError> {
        let responsive = matches!(layout, GridLayout::Responsive { .. });
        let switching = responsive != self.geometry.flow().is_some();
        if switching && !self.locations.is_empty() {
            return Err(GridError::LayoutMismatch);
        }
        let data = switching.then(|| Data::empty(responsive));
        let geometry = Geometry::new(
            layout,
            self.viewport[0],
            data.as_ref()
                .unwrap_or(&self.data)
                .sections()
                .unwrap_or_default(),
        )?;
        if let Data::Matrix(cells) = &self.data
            && cells.keys().any(|&cell| !geometry.contains(cell))
        {
            return Err(GridError::OutOfBounds);
        }
        if let Some(data) = data {
            self.change_drop_occupancies(|_| true);
            self.data = data;
        } else if !responsive {
            self.change_drop_occupancies(
                |slot| matches!(slot, Some(GridSlot::Empty(cell)) if !geometry.contains(*cell)),
            );
        }
        self.replace_geometry(geometry);
        Ok(())
    }

    fn update_authored_layout(
        &mut self,
        previous: &GridLayout,
        layout: &GridLayout,
    ) -> Result<(), GridError> {
        if previous == layout {
            return Ok(());
        }
        let (
            GridLayout::Matrix {
                row_heights: old_rows,
                column_widths: old_columns,
            },
            GridLayout::Matrix {
                row_heights,
                column_widths,
            },
            Data::Matrix(cells),
        ) = (previous, layout, &self.data)
        else {
            return self.set_layout(layout.clone());
        };
        let changed_axis = |before: &[f64], after: &[f64]| {
            (before != after)
                .then(|| Axis::variable(after.to_vec()))
                .transpose()
        };
        let changed = [
            changed_axis(old_columns, column_widths)?,
            changed_axis(old_rows, row_heights)?,
        ];
        let [columns, rows] =
            std::array::from_fn(|i| changed[i].as_ref().unwrap_or(&self.geometry.axes[i]).len());
        if (columns < self.lanes() || rows < self.row_count())
            && cells
                .keys()
                .any(|cell| cell.column >= columns || cell.row >= rows)
        {
            return Err(GridError::OutOfBounds);
        }
        self.change_drop_occupancies(|slot| matches!(slot, Some(GridSlot::Empty(cell)) if cell.column >= columns || cell.row >= rows));
        let previous_limits = self.scroll_limits();
        for (axis, replacement) in self.geometry.axes.iter_mut().zip(changed) {
            if let Some(replacement) = replacement {
                *axis = replacement;
            }
        }
        self.restore_scroll(previous_limits);
        Ok(())
    }

    pub fn set_options(&mut self, options: GridOptions) {
        self.options = options;
    }

    pub fn options(&self) -> GridOptions {
        self.options
    }

    /// Refreshes skin content for resident slots at the next synchronization without rebinding.
    pub fn invalidate_content(&mut self) {
        self.content_revision = self.content_revision.wrapping_add(1);
    }

    /// Fits whole tiles across the viewport in responsive mode, with at least one column.
    pub fn lanes(&self) -> usize {
        self.geometry.axes[0].len()
    }

    pub fn row_count(&self) -> usize {
        self.geometry.axes[1].len()
    }

    pub fn sections(&self) -> Option<&[GridSection]> {
        self.data.sections()
    }

    pub fn category(&self, key: &RowKey) -> Option<&GridCategory> {
        let Data::Flow {
            sections,
            categories,
        } = &self.data
        else {
            return None;
        };
        sections[*categories.get(key)?].category.as_ref()
    }

    /// Replaces responsive sections while retaining selection for surviving item keys.
    pub fn set_sections(&mut self, mut sections: Vec<GridSection>) -> Result<(), GridError> {
        let flow = self.geometry.flow().ok_or(GridError::LayoutMismatch)?;
        if sections.is_empty() {
            sections.push(GridSection::default());
        }
        let mut locations = HashMap::new();
        let mut categories = HashMap::new();
        let generation = self.item_generation + 1;
        for (section, contents) in sections.iter().enumerate() {
            if let Some(category) = &contents.category
                && categories.insert(category.key.clone(), section).is_some()
            {
                return Err(GridError::DuplicateCategory(category.key.clone()));
            }
            for (index, item) in contents.items.iter().enumerate() {
                let location = ItemLocation {
                    place: Place::Flow { section, index },
                    generation: self
                        .locations
                        .get(&item.key)
                        .map_or(generation, |old| old.generation),
                };
                if locations.insert(item.key.clone(), location).is_some() {
                    return Err(GridError::DuplicateItem(item.key.clone()));
                }
            }
        }
        let geometry = Geometry::new_flow(
            flow.tile,
            flow.header_height,
            self.viewport[0],
            section_sizes(&sections),
        )?;
        let reading = self.capture_reading_anchor(|slot| match slot {
            GridSlot::Item(key) => locations.contains_key(key),
            GridSlot::Header(key) => categories.contains_key(key),
            GridSlot::Empty(_) => false,
        });
        let empty_changed = self.locations.is_empty() != locations.is_empty();
        self.change_drop_occupancies(|slot| match slot {
            None => empty_changed,
            Some(GridSlot::Item(key)) => !locations.contains_key(key),
            Some(GridSlot::Header(key)) => !categories.contains_key(key),
            Some(GridSlot::Empty(_)) => false,
        });
        let data = Data::Flow {
            sections,
            categories,
        };
        self.selection.retain(
            &Items::new(&self.data, &self.locations, &self.geometry),
            &Items::new(&data, &locations, &geometry),
        );
        self.locations = locations;
        self.data = data;
        self.item_generation = generation;
        self.prune_focus();
        self.replace_geometry(geometry);
        self.restore_reading_anchor(reading);
        self.invalidate_content();
        Ok(())
    }

    /// Inserts an item into an unused cell of a sparse matrix.
    pub fn insert_cell(&mut self, cell: Cell, item: GridItem) -> Result<(), GridError> {
        let Data::Matrix(cells) = &mut self.data else {
            return Err(GridError::LayoutMismatch);
        };
        if !self.geometry.contains(cell) {
            return Err(GridError::OutOfBounds);
        }
        if cells.contains_key(&cell) {
            return Err(GridError::OccupiedCell);
        }
        if self.locations.contains_key(&item.key) {
            return Err(GridError::DuplicateItem(item.key));
        }
        self.item_generation += 1;
        self.locations.insert(
            item.key.clone(),
            ItemLocation {
                place: Place::Matrix(cell),
                generation: self.item_generation,
            },
        );
        cells.insert(cell, item);
        self.change_drop_occupancies(
            |slot| matches!(slot, Some(GridSlot::Empty(target)) if *target == cell),
        );
        Ok(())
    }

    /// Removes a matrix item and its selection. Empty cells and responsive grids return `None`.
    pub fn remove_cell(&mut self, cell: Cell) -> Option<GridItem> {
        let Data::Matrix(cells) = &self.data else {
            return None;
        };
        let key = cells.get(&cell)?.key.clone();
        self.prepare_selection_removal(|candidate| candidate == &key);
        let (item, _) = self.take_item(Place::Matrix(cell))?;
        self.prune_focus();
        Some(item)
    }

    pub fn item(&self, key: &RowKey) -> Option<&GridItem> {
        match (&self.data, self.locations.get(key)?.place) {
            (Data::Flow { sections, .. }, Place::Flow { section, index }) => {
                sections[section].items.get(index)
            }
            (Data::Matrix(cells), Place::Matrix(cell)) => cells.get(&cell),
            _ => None,
        }
    }

    pub fn item_at(&self, cell: Cell) -> Option<&GridItem> {
        match &self.data {
            Data::Flow { sections, .. } => match self.geometry.band(sections, cell.row)? {
                Band::Header(_) => None,
                Band::Items(items) => items.get(cell.column),
            },
            Data::Matrix(cells) => cells.get(&cell),
        }
    }

    pub fn cell_of(&self, key: &RowKey) -> Option<Cell> {
        self.geometry
            .cell_of(&self.data, self.locations.get(key)?.place)
    }

    /// Updates `[width, height]` and clamps the offset after responsive reflow.
    pub fn set_viewport(&mut self, viewport: [f64; 2]) -> Result<(), GridError> {
        if !viewport
            .into_iter()
            .all(|size| size.is_finite() && size >= 0.0)
        {
            return Err(GridError::InvalidViewport);
        }
        let previous = self.scroll_limits();
        let mut reading = None;
        if let Some(flow) = self.geometry.flow()
            && lanes(viewport[0], flow.tile[0]) != self.lanes()
        {
            reading = self.capture_reading_anchor(|_| true);
            self.geometry = Geometry::new_flow(
                flow.tile,
                flow.header_height,
                viewport[0],
                section_sizes(self.sections().unwrap_or_default()),
            )?;
        }
        self.viewport = viewport;
        self.restore_scroll(previous);
        self.restore_reading_anchor(reading);
        Ok(())
    }

    pub fn content_size(&self) -> [f64; 2] {
        self.geometry.axes.each_ref().map(Axis::total)
    }

    pub fn scroll_to(&mut self, offset: [f64; 2]) {
        let limits = self.scroll_limits();
        self.scroll = std::array::from_fn(|i| offset[i].max(0.0).min(limits[i]));
    }

    pub fn scroll_offset(&self) -> [f64; 2] {
        self.scroll
    }

    /// Updates one matrix row and returns the scroll compensation in logical pixels.
    pub fn resize_row(&mut self, row: usize, height: f64) -> Result<f64, GridError> {
        self.resize_band(1, row, height)
    }

    /// Updates one matrix column and returns the scroll compensation in logical pixels.
    pub fn resize_column(&mut self, column: usize, width: f64) -> Result<f64, GridError> {
        self.resize_band(0, column, width)
    }

    fn resize_band(&mut self, axis: usize, band: usize, size: f64) -> Result<f64, GridError> {
        if self.geometry.flow().is_some() {
            return Err(GridError::LayoutMismatch);
        }
        let before = self.scroll[axis];
        let after = self.geometry.axes[axis].resize(
            band,
            size,
            before,
            self.viewport[axis],
            self.options.anchors[axis],
        )?;
        self.scroll[axis] = after;
        Ok(after - before)
    }

    fn scroll_limits(&self) -> [f64; 2] {
        let size = self.content_size();
        std::array::from_fn(|i| (size[i] - self.viewport[i]).max(0.0))
    }

    fn restore_scroll(&mut self, previous: [f64; 2]) {
        let limits = self.scroll_limits();
        self.scroll = std::array::from_fn(|i| {
            if self.options.anchors[i] == ScrollAnchor::End && previous[i] - self.scroll[i] <= 1e-3
            {
                limits[i]
            } else {
                self.scroll[i].min(limits[i])
            }
        });
    }

    fn replace_geometry(&mut self, geometry: Geometry) {
        let previous = self.scroll_limits();
        self.geometry = geometry;
        self.restore_scroll(previous);
    }

    fn capture_reading_anchor(
        &self,
        survives: impl Fn(&GridSlot) -> bool,
    ) -> Option<ReadingAnchor<GridSlot>> {
        let rows = &self.geometry.axes[1];
        let original = rows.lookup(self.scroll[1]).min(rows.len().checked_sub(1)?);
        let sections = self.sections()?;
        let resolve = |index| match self.geometry.band(sections, index)? {
            Band::Header(category) => {
                let slot = GridSlot::Header(category.key.clone());
                survives(&slot).then_some(slot)
            }
            Band::Items(items) => items.iter().find_map(|item| {
                let slot = GridSlot::Item(item.key.clone());
                survives(&slot).then_some(slot)
            }),
        };
        let key = resolve(original).or_else(|| {
            (1..rows.len()).find_map(|distance| {
                original
                    .checked_add(distance)
                    .and_then(resolve)
                    .or_else(|| original.checked_sub(distance).and_then(resolve))
            })
        })?;
        Some(rows.capture(
            self.scroll[1],
            self.viewport[1],
            self.options.anchors[1],
            original,
            key,
        ))
    }

    fn restore_reading_anchor(&mut self, anchor: Option<ReadingAnchor<GridSlot>>) {
        let Some(anchor) = anchor else {
            return;
        };
        let band = match &anchor.key {
            GridSlot::Item(key) => self.cell_of(key).map(|cell| cell.row),
            GridSlot::Header(key) => match &self.data {
                Data::Flow { categories, .. } => categories.get(key).and_then(|&section| {
                    self.geometry
                        .flow()?
                        .starts
                        .get(section)
                        .map(|start| start.row)
                }),
                Data::Matrix(_) => None,
            },
            GridSlot::Empty(cell) => Some(cell.row),
        };
        self.scroll[1] = self.geometry.axes[1].restore(&anchor, self.viewport[1], band);
    }

    /// Computes the product of the visible band windows plus explicit pinned cells.
    /// Pins retain individual cells at their natural position even outside both windows.
    pub fn plan(&self, pins: &[Cell]) -> GridPlan {
        self.plan_cells(pins.iter().copied())
    }

    fn plan_cells(&self, pins: impl IntoIterator<Item = Cell>) -> GridPlan {
        let [columns, rows] = std::array::from_fn(|i| {
            self.geometry.axes[i].plan(
                self.scroll[i],
                self.viewport[i],
                self.options.overscan,
                i == 1 && self.options.sticky_headers,
            )
        });
        let mut tiles = Vec::new();
        let sticky = rows.sticky;
        for row in rows.overscanned.clone() {
            if sticky.is_some_and(|header| row == header.index) {
                continue;
            }
            if let Data::Flow { sections, .. } = &self.data {
                match self.geometry.band(sections, row) {
                    Some(Band::Header(category)) => {
                        tiles.push(self.tile(
                            Cell::new(row, 0),
                            GridSlot::Header(category.key.clone()),
                            None,
                        ));
                    }
                    Some(Band::Items(items)) => {
                        tiles.extend(
                            columns
                                .overscanned
                                .clone()
                                .zip(items.iter().skip(columns.overscanned.start))
                                .map(|(column, item)| {
                                    self.tile(
                                        Cell::new(row, column),
                                        GridSlot::Item(item.key.clone()),
                                        None,
                                    )
                                }),
                        );
                    }
                    None => {}
                }
            } else {
                tiles.extend(columns.overscanned.clone().map(|column| {
                    let cell = Cell::new(row, column);
                    self.tile(cell, self.cell_slot(cell), None)
                }));
            }
        }

        let mut retained = HashSet::new();
        for cell in pins {
            if (!rows.overscanned.contains(&cell.row)
                || !columns.overscanned.contains(&cell.column))
                && self.geometry.contains(cell)
                && retained.insert(cell)
                && let Some(slot) = self.pinned_slot(cell)
            {
                tiles.push(self.tile(cell, slot, None));
            }
        }
        let sticky = sticky.and_then(|header| {
            let Band::Header(category) = self.geometry.band(self.sections()?, header.index)? else {
                return None;
            };
            let cell = Cell::new(header.index, 0);
            tiles.push(self.tile(
                cell,
                GridSlot::Header(category.key.clone()),
                Some(header.offset),
            ));
            Some(category.key.clone())
        });
        GridPlan {
            visible_rows: rows.visible,
            visible_columns: columns.visible,
            rows: rows.overscanned,
            columns: columns.overscanned,
            content_size: self.content_size(),
            scroll_offset: self.scroll,
            sticky,
            tiles,
        }
    }

    fn pinned_slot(&self, cell: Cell) -> Option<GridSlot> {
        match &self.data {
            Data::Matrix(_) => Some(self.cell_slot(cell)),
            Data::Flow { .. } => Some(GridSlot::Item(self.item_at(cell)?.key.clone())),
        }
    }

    fn cell_slot(&self, cell: Cell) -> GridSlot {
        self.item_at(cell).map_or(GridSlot::Empty(cell), |item| {
            GridSlot::Item(item.key.clone())
        })
    }

    fn tile(&self, cell: Cell, slot: GridSlot, sticky_y: Option<f64>) -> GridTile {
        let [columns, rows] = &self.geometry.axes;
        let y = rows.prefix(cell.row);
        let (x, width) = if matches!(slot, GridSlot::Header(_)) {
            (0.0, self.viewport[0])
        } else {
            let start = columns.prefix(cell.column);
            (
                start - self.scroll[0],
                columns.prefix(cell.column + 1) - start,
            )
        };
        GridTile {
            slot,
            cell,
            rect: GridRect {
                x,
                y: sticky_y.unwrap_or(y - self.scroll[1]),
                width,
                height: rows.prefix(cell.row + 1) - y,
            },
        }
    }

    fn geometry_after_edits(
        &self,
        edits: &[(Place, isize)],
    ) -> Result<Option<Geometry>, GridError> {
        let Some(flow) = self.geometry.flow() else {
            return Ok(None);
        };
        let sections = self.sections().ok_or(GridError::LayoutMismatch)?;
        let mut sizes: Vec<_> = section_sizes(sections).collect();
        for &(place, change) in edits {
            if let Place::Flow { section, .. } = place {
                sizes[section].0 = sizes[section]
                    .0
                    .checked_add_signed(change)
                    .ok_or(GridError::InvalidSize)?;
            }
        }
        Geometry::new_flow(
            flow.tile,
            flow.header_height,
            self.viewport[0],
            sizes.into_iter(),
        )
        .map(Some)
    }
}

#[derive(Debug)]
struct Geometry {
    axes: [Axis; 2],
}

#[derive(Debug)]
enum Band<'a> {
    Header(&'a GridCategory),
    Items(&'a [GridItem]),
}

impl Geometry {
    fn cell_of(&self, data: &Data, place: Place) -> Option<Cell> {
        match place {
            Place::Matrix(cell) => Some(cell),
            Place::Flow { section, index } => {
                let flow = self.flow()?;
                let heading = usize::from(data.sections()?[section].category.is_some());
                let lanes = self.axes[0].len();
                Some(Cell::new(
                    flow.starts[section].row + heading + index / lanes,
                    index % lanes,
                ))
            }
        }
    }

    fn new(layout: GridLayout, width: f64, sections: &[GridSection]) -> Result<Self, GridError> {
        match layout {
            GridLayout::Responsive {
                tile_width,
                tile_height,
                header_height,
            } => Self::new_flow(
                [tile_width, tile_height],
                header_height,
                width,
                section_sizes(sections),
            ),
            GridLayout::Matrix {
                row_heights,
                column_widths,
            } => Ok(Self {
                axes: [Axis::variable(column_widths)?, Axis::variable(row_heights)?],
            }),
        }
    }

    fn new_flow(
        tile: [f64; 2],
        header_height: f64,
        width: f64,
        sections: impl ExactSizeIterator<Item = (usize, bool)>,
    ) -> Result<Self, GridError> {
        if !tile
            .into_iter()
            .chain([header_height])
            .all(|size| size > 0.0 && size.is_finite())
        {
            return Err(GridError::InvalidSize);
        }
        let lanes = lanes(width, tile[0]);
        Ok(Self {
            axes: [
                Axis::uniform(lanes, tile[0])?,
                Axis::Sectioned(FlowRows::new(tile, header_height, lanes, sections)?),
            ],
        })
    }

    fn flow(&self) -> Option<&FlowRows> {
        match &self.axes[1] {
            Axis::Sectioned(rows) => Some(rows),
            Axis::Direct(_) => None,
        }
    }

    fn contains(&self, cell: Cell) -> bool {
        cell.column < self.axes[0].len() && cell.row < self.axes[1].len()
    }

    fn band<'a>(&self, sections: &'a [GridSection], row: usize) -> Option<Band<'a>> {
        let flow = self.flow()?;
        let index = flow.section_at(row)?;
        let row = row - flow.starts[index].row;
        let section = &sections[index];
        if row == 0
            && let Some(category) = &section.category
        {
            return Some(Band::Header(category));
        }
        let lanes = self.axes[0].len();
        let start = (row - usize::from(section.category.is_some())) * lanes;
        let end = start.saturating_add(lanes).min(section.items.len());
        Some(Band::Items(&section.items[start..end]))
    }
}

fn lanes(width: f64, tile_width: f64) -> usize {
    // Keep column indices within exact f64 integer precision and below usize saturation.
    let upper = (1_u64 << 53).min(usize::MAX as u64 - 1) as usize;
    ((width / tile_width).floor() as usize).clamp(1, upper)
}

fn section_sizes(sections: &[GridSection]) -> impl ExactSizeIterator<Item = (usize, bool)> + '_ {
    sections
        .iter()
        .map(|section| (section.items.len(), section.category.is_some()))
}
