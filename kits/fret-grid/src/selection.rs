use std::collections::BTreeMap;
use std::ops::Range;

use fret_core::{
    InputEvent, InputResponse, KeyCode, Modifiers, NavDirection, PointerButton, UiTree,
    behaviors::SelectionOp,
};

use crate::{Band, Cell, Data, Grid, GridItem, GridSection, Place, RowKey, SelectionModel};

impl Grid {
    pub fn selected(&self) -> &SelectionModel {
        &self.selected
    }

    /// The active item for keyboard navigation, independently of the range anchor.
    pub fn selection_cursor(&self) -> Option<&RowKey> {
        self.selection_cursor.as_ref()
    }

    pub fn clear_selection(&mut self) {
        self.selected.clear();
        self.selection_cursor = None;
    }

    /// Routes a click or arrow after core dispatch. Make the grid root focusable to receive
    /// arrows. Call `sync_nodes` again to publish selection and realize newly revealed items.
    pub fn handle_selection_input(
        &mut self,
        tree: &UiTree,
        event: &InputEvent,
        response: &mut InputResponse,
    ) -> bool {
        let Some(parent) = self.slot_parent_in(tree) else {
            return false;
        };
        match event {
            InputEvent::PointerUp {
                button: PointerButton::Primary,
                ..
            } => {
                let Some(key) = tree
                    .input_activation()
                    .and_then(|node| self.resident_item(tree, node))
                    .cloned()
                else {
                    return false;
                };
                if !self.select_item(&key, tree.input_modifiers()) {
                    return false;
                }
            }
            InputEvent::KeyDown { stroke, .. } if response.target == Some(parent) => {
                let KeyCode::Arrow(direction) = stroke.key else {
                    return false;
                };
                let modifiers = stroke.modifiers;
                if tree.input_control_key() != Some(parent)
                    && (response.consumed || modifiers.alt || !(modifiers.ctrl || modifiers.meta))
                {
                    return false;
                }
                self.move_selection(direction, modifiers);
            }
            _ => return false,
        }
        response.consumed = true;
        true
    }

    /// Selects an item by key. Shift extends in row-major order; Ctrl or Command toggles.
    pub fn select_item(&mut self, key: &str, modifiers: Modifiers) -> bool {
        let Some((key, &place)) = self.locations.get_key_value(key) else {
            return false;
        };
        let key = key.clone();
        if modifiers.shift
            && let Some(&anchor) = self
                .selected
                .anchor()
                .and_then(|key| self.locations.get(key))
        {
            let range = self.data.selection_range(anchor, place);
            self.selected.extend_to(key.clone(), range);
        } else {
            let op = if !modifiers.shift && (modifiers.ctrl || modifiers.meta) {
                SelectionOp::Toggle
            } else {
                SelectionOp::Replace
            };
            self.selected.select(key.clone(), &[], op);
        }
        self.selection_cursor = Some(key);
        true
    }

    /// Moves to an occupied item in the given direction and scrolls it into view.
    /// Shift extends from the anchor; Ctrl or Command alone moves only the cursor.
    pub fn move_selection(
        &mut self,
        direction: NavDirection,
        modifiers: Modifiers,
    ) -> Option<&RowKey> {
        let next = match self.selection_cursor.as_ref() {
            Some(current) => match (&self.data, *self.locations.get(current)?) {
                (Data::Flow { sections, .. }, Place::Flow { section, index }) => {
                    flow_neighbor(sections, self.lanes(), section, index, direction)
                }
                (Data::Matrix(cells), Place::Matrix(cell)) => {
                    matrix_neighbor(cells, cell, direction)
                }
                _ => None,
            },
            None => match &self.data {
                Data::Flow { sections, .. } => {
                    sections.iter().find_map(|section| section.items.first())
                }
                Data::Matrix(cells) => cells.first_key_value().map(|(_, item)| item),
            },
        }?;
        let key = next.key.clone();
        let cell = self.cell_of(&key)?;
        if !modifiers.shift && (modifiers.ctrl || modifiers.meta) {
            self.selection_cursor = Some(key);
        } else {
            if modifiers.shift
                && self.selected.anchor().is_none()
                && let Some(current) = &self.selection_cursor
            {
                self.selected
                    .select(current.clone(), &[], SelectionOp::Replace);
            }
            self.select_item(&key, modifiers);
        }

        let [width, height] = self.viewport;
        let inset = self
            .geometry
            .flow()
            .filter(|rows| {
                self.options.sticky_headers
                    && rows.header_height < height
                    && rows.has_header_before(cell.row)
            })
            .map_or(0.0, |rows| rows.header_height);
        let [columns, rows] = &self.geometry.axes;
        let left = columns.reveal(cell.column, self.scroll[0], width)?;
        let top = rows.reveal(cell.row, self.scroll[1] + inset, height - inset)? - inset;
        self.scroll_to([left, top]);
        self.selection_cursor()
    }

    /// Selects items intersecting the rectangle between two content-space points.
    /// Add `scroll_offset()` to viewport-local pointer coordinates to include scrolling.
    pub fn select_marquee(&mut self, start: [f64; 2], end: [f64; 2], additive: bool) {
        if !start.into_iter().chain(end).all(f64::is_finite) {
            return;
        }
        let [columns, rows] = std::array::from_fn(|axis| {
            self.geometry.axes[axis]
                .overlapping(start[axis].min(end[axis]), start[axis].max(end[axis]))
        });
        if !additive {
            self.clear_selection();
        }
        if rows.is_empty() || columns.is_empty() {
            return;
        }
        let mut last = None;
        let mut add = |item: &GridItem| {
            if add_selected(&mut self.selected, &item.key) {
                last = Some(item.key.clone());
            }
        };
        match &self.data {
            Data::Flow { sections, .. } => {
                for row in rows {
                    if let Some(Band::Items(items)) = self.geometry.band(sections, row) {
                        let range = clipped_columns(&columns, items.len());
                        items[range].iter().for_each(&mut add);
                    }
                }
            }
            Data::Matrix(cells) => cells
                .range(Cell::new(rows.start, 0)..Cell::new(rows.end, 0))
                .filter(|(cell, _)| columns.contains(&cell.column))
                .for_each(|(_, item)| add(item)),
        }
        if let Some(key) = last {
            self.selection_cursor = Some(key);
        }
    }

    pub(super) fn prune_selection(&mut self) {
        self.selected.retain(|key| self.locations.contains_key(key));
        if self
            .selection_cursor
            .as_ref()
            .is_some_and(|key| !self.locations.contains_key(key))
        {
            self.selection_cursor = None;
        }
    }
}

pub(super) fn add_selected(selection: &mut SelectionModel, key: &RowKey) -> bool {
    if selection.contains(key) {
        return false;
    }
    selection.select(key.clone(), &[], SelectionOp::Toggle);
    true
}

impl Data {
    fn selection_range(&self, anchor: Place, target: Place) -> Vec<RowKey> {
        match (self, anchor, target) {
            (
                Self::Flow { sections, .. },
                Place::Flow {
                    section: left_section,
                    index: left_item,
                },
                Place::Flow {
                    section: right_section,
                    index: right_item,
                },
            ) => {
                let first = (left_section, left_item).min((right_section, right_item));
                let last = (left_section, left_item).max((right_section, right_item));
                (first.0..=last.0)
                    .flat_map(|section| {
                        let items = &sections[section].items;
                        let start = if section == first.0 { first.1 } else { 0 };
                        let end = if section == last.0 {
                            last.1 + 1
                        } else {
                            items.len()
                        };
                        &items[start..end]
                    })
                    .map(|item| item.key.clone())
                    .collect()
            }
            (Self::Matrix(cells), Place::Matrix(left), Place::Matrix(right)) => cells
                .range(left.min(right)..=left.max(right))
                .map(|(_, item)| item.key.clone())
                .collect(),
            _ => Vec::new(),
        }
    }
}

fn clipped_columns(columns: &Range<usize>, len: usize) -> Range<usize> {
    columns.start.min(len)..columns.end.min(len)
}

fn flow_neighbor(
    sections: &[GridSection],
    lanes: usize,
    section: usize,
    index: usize,
    direction: NavDirection,
) -> Option<&GridItem> {
    let items = &sections[section].items;
    let column = index % lanes;
    let row_start = index - column;
    match direction {
        NavDirection::Left => (column > 0).then(|| &items[index - 1]),
        NavDirection::Right => (column + 1 < lanes).then(|| items.get(index + 1)).flatten(),
        NavDirection::Up if row_start >= lanes => items.get(index - lanes),
        NavDirection::Up => {
            let items = sections[..section]
                .iter()
                .rev()
                .find(|section| !section.items.is_empty())?
                .items
                .as_slice();
            let start = (items.len() - 1) / lanes * lanes;
            items.get(start + column.min(items.len() - start - 1))
        }
        NavDirection::Down => {
            let next = row_start.saturating_add(lanes);
            if next < items.len() {
                return items.get(next + column.min(items.len() - next - 1));
            }
            let items = &sections[section + 1..]
                .iter()
                .find(|section| !section.items.is_empty())?
                .items;
            items.get(column.min(items.len() - 1))
        }
        _ => None,
    }
}

fn matrix_neighbor(
    cells: &BTreeMap<Cell, GridItem>,
    cell: Cell,
    direction: NavDirection,
) -> Option<&GridItem> {
    let start = Cell::new(cell.row, 0);
    let end = Cell::new(cell.row + 1, 0);
    let row = match direction {
        NavDirection::Left => return cells.range(start..cell).next_back().map(|(_, item)| item),
        NavDirection::Right => {
            use std::ops::Bound::{Excluded, Unbounded};
            return cells
                .range((Excluded(cell), Unbounded))
                .next()
                .filter(|(next, _)| next.row == cell.row)
                .map(|(_, item)| item);
        }
        NavDirection::Up => cells.range(..start).next_back()?.0.row,
        NavDirection::Down => cells.range(end..).next()?.0.row,
        _ => return None,
    };
    let start = Cell::new(row, 0);
    let middle = Cell::new(row, cell.column);
    let end = Cell::new(row + 1, 0);
    cells
        .range(start..middle)
        .next_back()
        .into_iter()
        .chain(cells.range(middle..end).next())
        .min_by_key(|(candidate, _)| candidate.column.abs_diff(cell.column))
        .map(|(_, item)| item)
}
