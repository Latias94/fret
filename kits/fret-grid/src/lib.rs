//! Headless grid geometry, keyed inventory, and retained nodes for `.fret` skins.

mod axis;
mod interaction;
mod mount;

use std::{
    collections::{BTreeMap, BTreeSet, HashMap, HashSet},
    ops::Range,
};

use fret_core::UiValue;
use thiserror::Error;

use crate::{axis::Axis, interaction::Slots};

pub use fret_widgets::virtual_list::{PoolChange, ScrollAnchor};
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
    #[error("duplicate grid item key {0}")]
    DuplicateItem(u32),
    #[error("duplicate category key {0}")]
    DuplicateCategory(u32),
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
    pub key: u32,
    pub value: UiValue,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GridCategory {
    pub key: u32,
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
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum GridSlot {
    Item(u32),
    Empty(Cell),
    Header(u32),
}

/// Viewport-relative logical pixels. Geometry stays in f64 until written to a `UiTree`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct GridRect {
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
}

#[derive(Debug, Clone, Copy, PartialEq)]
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
    /// The sticky header, if present, is the last tile so it paints over ordinary cells.
    pub sticky: Option<u32>,
    pub tiles: Vec<GridTile>,
}

#[derive(Debug)]
pub struct Grid {
    geometry: Geometry,
    data: Data,
    locations: HashMap<u32, Place>,
    selected: BTreeSet<u32>,
    options: GridOptions,
    viewport: [f64; 2],
    scroll: [f64; 2],
    slots: Slots,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Place {
    Flow { section: usize, index: usize },
    Matrix(Cell),
}

#[derive(Debug)]
enum Data {
    Flow {
        sections: Vec<GridSection>,
        categories: HashMap<u32, usize>,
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
            selected: BTreeSet::new(),
            options: GridOptions::default(),
            viewport: [0.0; 2],
            scroll: [0.0; 2],
            slots: Slots::default(),
        })
    }

    /// Reshapes a populated grid in place. Switching modes is available for empty grids.
    pub fn set_layout(&mut self, layout: GridLayout) -> Result<(), GridError> {
        let responsive = matches!(layout, GridLayout::Responsive { .. });
        let switching = responsive != self.geometry.flow.is_some();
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
            self.data = data;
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
                .then(|| Axis::variable(after.to_vec(), true))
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

    pub fn category(&self, key: u32) -> Option<&GridCategory> {
        let Data::Flow {
            sections,
            categories,
        } = &self.data
        else {
            return None;
        };
        sections[*categories.get(&key)?].category.as_ref()
    }

    /// Replaces responsive sections while retaining selection for surviving item keys.
    pub fn set_sections(&mut self, mut sections: Vec<GridSection>) -> Result<(), GridError> {
        let flow = self
            .geometry
            .flow
            .as_ref()
            .ok_or(GridError::LayoutMismatch)?;
        if sections.is_empty() {
            sections.push(GridSection::default());
        }
        let mut locations = HashMap::new();
        let mut categories = HashMap::new();
        for (section, contents) in sections.iter().enumerate() {
            if let Some(category) = &contents.category
                && categories.insert(category.key, section).is_some()
            {
                return Err(GridError::DuplicateCategory(category.key));
            }
            for (index, item) in contents.items.iter().enumerate() {
                if locations
                    .insert(item.key, Place::Flow { section, index })
                    .is_some()
                {
                    return Err(GridError::DuplicateItem(item.key));
                }
            }
        }
        let geometry = Geometry::flow(
            flow.tile,
            flow.header_height,
            self.viewport[0],
            section_sizes(&sections),
        )?;
        self.selected.retain(|key| locations.contains_key(key));
        self.locations = locations;
        self.data = Data::Flow {
            sections,
            categories,
        };
        self.replace_geometry(geometry);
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
        self.locations.insert(item.key, Place::Matrix(cell));
        cells.insert(cell, item);
        Ok(())
    }

    /// Removes a matrix item and its selection. Empty cells and responsive grids return `None`.
    pub fn remove_cell(&mut self, cell: Cell) -> Option<GridItem> {
        let item = self.take_item(Place::Matrix(cell))?;
        self.selected.remove(&item.key);
        Some(item)
    }

    pub fn item(&self, key: u32) -> Option<&GridItem> {
        match (&self.data, *self.locations.get(&key)?) {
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

    pub fn cell_of(&self, key: u32) -> Option<Cell> {
        match *self.locations.get(&key)? {
            Place::Matrix(cell) => Some(cell),
            Place::Flow { section, index } => {
                let flow = self.geometry.flow.as_ref()?;
                let heading = usize::from(self.sections()?[section].category.is_some());
                Some(Cell::new(
                    flow.starts[section].row + heading + index / self.lanes(),
                    index % self.lanes(),
                ))
            }
        }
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
        if let Some(flow) = &self.geometry.flow
            && lanes(viewport[0], flow.tile[0]) != self.lanes()
        {
            self.geometry = Geometry::flow(
                flow.tile,
                flow.header_height,
                viewport[0],
                section_sizes(self.sections().unwrap_or_default()),
            )?;
        }
        self.viewport = viewport;
        self.restore_scroll(previous);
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
        if self.geometry.flow.is_some() {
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

    pub fn selected(&self) -> &BTreeSet<u32> {
        &self.selected
    }

    pub fn clear_selection(&mut self) {
        self.selected.clear();
    }

    /// Selects items intersecting the rectangle between two content-space points.
    /// Add `scroll_offset()` to viewport-local pointer coordinates to make the rectangle scrollable.
    pub fn select_marquee(&mut self, start: [f64; 2], end: [f64; 2], additive: bool) {
        if !start.into_iter().chain(end).all(f64::is_finite) {
            return;
        }
        let [columns, rows] = std::array::from_fn(|i| {
            self.geometry.axes[i].overlapping(start[i].min(end[i]), start[i].max(end[i]))
        });
        if !additive {
            self.selected.clear();
        }
        match &self.data {
            Data::Flow { sections, .. } => {
                for row in rows {
                    if let Some(Band::Items(items)) = self.geometry.band(sections, row) {
                        let start = columns.start.min(items.len());
                        let end = columns.end.min(items.len());
                        self.selected
                            .extend(items[start..end].iter().map(|item| item.key));
                    }
                }
            }
            Data::Matrix(cells) => {
                self.selected.extend(
                    cells
                        .range(Cell::new(rows.start, 0)..Cell::new(rows.end, 0))
                        .filter(|(cell, _)| columns.contains(&cell.column))
                        .map(|(_, item)| item.key),
                );
            }
        }
    }

    /// Computes the product of the visible band windows plus explicit pinned cells.
    /// Pins retain individual cells at their natural position even outside both windows.
    pub fn plan(&self, pins: &[Cell]) -> GridPlan {
        let headers = self
            .geometry
            .flow
            .as_ref()
            .filter(|_| self.options.sticky_headers)
            .map_or(&[][..], |flow| flow.headers.as_slice());
        let column_pins: Vec<_> = pins.iter().map(|cell| cell.column).collect();
        let row_pins: Vec<_> = pins.iter().map(|cell| cell.row).collect();
        let [columns, rows] = std::array::from_fn(|i| {
            self.geometry.axes[i].plan(
                self.scroll[i],
                self.viewport[i],
                self.options.anchors[i],
                self.options.overscan,
                if i == 1 { headers } else { &[] },
                if i == 1 { &row_pins } else { &column_pins },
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
                            GridSlot::Header(category.key),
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
                                        GridSlot::Item(item.key),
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
        for &cell in pins {
            if (rows.extras.binary_search(&cell.row).is_ok()
                || columns.extras.binary_search(&cell.column).is_ok())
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
            tiles.push(self.tile(cell, GridSlot::Header(category.key), Some(header.offset)));
            Some(category.key)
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
            Data::Flow { .. } => Some(GridSlot::Item(self.item_at(cell)?.key)),
        }
    }

    fn cell_slot(&self, cell: Cell) -> GridSlot {
        self.item_at(cell)
            .map_or(GridSlot::Empty(cell), |item| GridSlot::Item(item.key))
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
        let Some(flow) = &self.geometry.flow else {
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
        Geometry::flow(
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
    flow: Option<FlowRows>,
}

#[derive(Debug)]
struct FlowRows {
    tile: [f64; 2],
    header_height: f64,
    starts: Vec<SectionStart>,
    headers: Vec<usize>,
}

#[derive(Debug)]
struct SectionStart {
    row: usize,
    item: usize,
}

#[derive(Debug)]
enum Band<'a> {
    Header(&'a GridCategory),
    Items(&'a [GridItem]),
}

impl Geometry {
    fn new(layout: GridLayout, width: f64, sections: &[GridSection]) -> Result<Self, GridError> {
        match layout {
            GridLayout::Responsive {
                tile_width,
                tile_height,
                header_height,
            } => Self::flow(
                [tile_width, tile_height],
                header_height,
                width,
                section_sizes(sections),
            ),
            GridLayout::Matrix {
                row_heights,
                column_widths,
            } => Ok(Self {
                axes: [
                    Axis::variable(column_widths, true)?,
                    Axis::variable(row_heights, true)?,
                ],
                flow: None,
            }),
        }
    }

    fn flow(
        tile: [f64; 2],
        header_height: f64,
        width: f64,
        mut sections: impl ExactSizeIterator<Item = (usize, bool)>,
    ) -> Result<Self, GridError> {
        if !tile
            .into_iter()
            .chain([header_height])
            .all(|size| size > 0.0 && size.is_finite())
        {
            return Err(GridError::InvalidSize);
        }
        let lanes = lanes(width, tile[0]);
        let columns = Axis::uniform(lanes, 1, tile[0])?;
        let mut starts = Vec::with_capacity(sections.len());
        let mut headers = Vec::new();
        let first = sections.next();
        let rows = if let Some((items, false)) = first
            && sections.len() == 0
        {
            starts.push(SectionStart { row: 0, item: 0 });
            Axis::uniform(items, lanes, tile[1])?
        } else {
            let mut count = 0usize;
            let mut item_count = 0usize;
            for (items, header) in first.into_iter().chain(sections) {
                starts.push(SectionStart {
                    row: count,
                    item: item_count,
                });
                item_count = item_count
                    .checked_add(items)
                    .ok_or(GridError::InvalidSize)?;
                if header {
                    headers.push(count);
                    count = count.checked_add(1).ok_or(GridError::InvalidSize)?;
                }
                count = count
                    .checked_add(items.div_ceil(lanes))
                    .ok_or(GridError::InvalidSize)?;
            }
            // Each category starts a full band even when the preceding tile row is partial.
            if headers.is_empty() || header_height == tile[1] {
                Axis::uniform(count, 1, tile[1])?
            } else {
                let mut sizes = vec![tile[1]; count];
                for &header in &headers {
                    sizes[header] = header_height;
                }
                Axis::variable(sizes, false)?
            }
        };
        Ok(Self {
            axes: [columns, rows],
            flow: Some(FlowRows {
                tile,
                header_height,
                starts,
                headers,
            }),
        })
    }

    fn contains(&self, cell: Cell) -> bool {
        cell.column < self.axes[0].len() && cell.row < self.axes[1].len()
    }

    fn band<'a>(&self, sections: &'a [GridSection], row: usize) -> Option<Band<'a>> {
        let flow = self.flow.as_ref()?;
        if row >= self.axes[1].len() {
            return None;
        }
        let index = flow
            .starts
            .partition_point(|start| start.row <= row)
            .checked_sub(1)?;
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
