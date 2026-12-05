use std::collections::BTreeMap;
use std::ops::Range;

use fret_core::{
    InputEvent, InputResponse, KeyCode, Modifiers, NavDirection, PointerButton, SeatId, UiTree,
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
        self.seat_cursors.clear();
        self.desired_columns.clear();
    }

    /// Routes selection and navigation after core dispatch. Make the grid root focusable
    /// for keyboard input and call `sync_nodes` again to publish the updated active item.
    pub fn handle_selection_input(
        &mut self,
        tree: &UiTree,
        event: &InputEvent,
        response: &mut InputResponse,
    ) -> bool {
        let Some(parent) = self.slot_parent_in(tree) else {
            return false;
        };
        if response.suppressed || response.ime_owned {
            return false;
        }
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
                self.cancel_focus(SeatId::PRIMARY);
            }
            InputEvent::KeyDown { stroke, .. }
                if stroke.key == KeyCode::Tab
                    && !stroke.modifiers.shortcut()
                    && response.target == Some(parent)
                    && self.selection_cursor.is_none() =>
            {
                let Some(item) = self.first_item() else {
                    return false;
                };
                let key = item.key.clone();
                if let Some(cell) = self.cell_of(&key) {
                    self.reveal_cell(cell);
                }
                self.set_cursor_for_seat(SeatId::PRIMARY, key);
            }
            InputEvent::KeyDown { stroke, .. }
                if !response.consumed
                    && matches!(stroke.key, KeyCode::GamepadL1 | KeyCode::GamepadR1)
                    && tree.focused_for_seat(SeatId::PRIMARY).is_some_and(|node| {
                        node == parent || self.resident_item(tree, node).is_some()
                    }) =>
            {
                let direction = if stroke.key == KeyCode::GamepadL1 {
                    NavDirection::Up
                } else {
                    NavDirection::Down
                };
                self.cancel_focus(SeatId::PRIMARY);
                let _ = self.reorder_selection(SeatId::PRIMARY, direction);
            }
            InputEvent::KeyDown { stroke, repeat }
                if tree.input_control_key() == Some(parent)
                    || (!response.consumed
                        && !stroke.modifiers.alt
                        && (stroke.modifiers.ctrl || stroke.modifiers.meta)
                        && response.target.is_some_and(|node| {
                            node == parent || self.resident_item(tree, node).is_some()
                        })) =>
            {
                let seat = SeatId::PRIMARY;
                self.cancel_focus(seat);
                match stroke.key {
                    KeyCode::Arrow(direction) if stroke.modifiers.alt => {
                        let _ = self.reorder_selection(seat, direction);
                    }
                    KeyCode::Arrow(direction) => {
                        self.move_for_seat(seat, direction, stroke.modifiers);
                    }
                    KeyCode::Home | KeyCode::End => {
                        let end = stroke.key == KeyCode::End;
                        let whole_grid = stroke.modifiers.ctrl || stroke.modifiers.meta;
                        let target = if whole_grid {
                            self.grid_edge(end)
                        } else {
                            self.cursor_for_seat(seat)
                                .or_else(|| self.first_item().map(|item| &item.key))
                                .and_then(|key| self.row_edge(key, end))
                        };
                        if let Some(key) = target.map(|item| item.key.clone()) {
                            self.move_to_item(seat, key, stroke.modifiers, None);
                        }
                    }
                    KeyCode::PageUp | KeyCode::PageDown => {
                        let desired = self.desired_columns.get(&seat).copied();
                        let target = match self.cursor_for_seat(seat) {
                            Some(key) => {
                                self.page_item(key, stroke.key == KeyCode::PageDown, desired)
                            }
                            None => self.first_item(),
                        };
                        if let Some(key) = target.map(|item| item.key.clone()) {
                            self.move_to_item(seat, key, stroke.modifiers, desired);
                        }
                    }
                    KeyCode::Space => {
                        if !repeat {
                            if !stroke.modifiers.shortcut()
                                && !stroke.modifiers.shift
                                && self.handle_typeahead(tree, event, response, parent)
                            {
                                return true;
                            }
                            let key = self
                                .cursor_for_seat(seat)
                                .or_else(|| self.first_item().map(|item| &item.key))
                                .cloned();
                            if let Some(key) = key {
                                let desired = self.desired_columns.get(&seat).copied();
                                self.select_for_seat(seat, &key, stroke.modifiers);
                                if let Some(column) = desired {
                                    self.desired_columns.insert(seat, column);
                                }
                                if let Some(cell) = self.cell_of(&key) {
                                    self.reveal_cell(cell);
                                }
                            }
                        }
                    }
                    _ if stroke.primary_letter_for(tree.shortcut_platform(), b'a') => {
                        let cursor = self
                            .selection_cursor
                            .clone()
                            .or_else(|| self.first_item().map(|item| item.key.clone()));
                        if let Some(cursor) = cursor {
                            self.selected
                                .select(cursor.clone(), &[], SelectionOp::Replace);
                            self.selected
                                .extend_to(cursor, self.locations.keys().cloned());
                        }
                    }
                    _ => return self.handle_typeahead(tree, event, response, parent),
                }
            }
            InputEvent::Navigate {
                direction, seat, ..
            } if tree.input_control_key() == Some(parent) => {
                self.cancel_focus(*seat);
                self.move_for_seat(*seat, *direction, Default::default());
            }
            InputEvent::TextCommit(_) => {
                return self.handle_typeahead(tree, event, response, parent);
            }
            _ => return false,
        }
        response.consumed = true;
        true
    }

    /// Selects an item by key. Shift extends in row-major order; Ctrl or Command toggles.
    pub fn select_item(&mut self, key: &str, modifiers: Modifiers) -> bool {
        self.select_for_seat(SeatId::PRIMARY, key, modifiers)
    }

    fn select_for_seat(&mut self, seat: SeatId, key: &str, modifiers: Modifiers) -> bool {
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
        self.set_cursor_for_seat(seat, key);
        true
    }

    pub(super) fn set_cursor_for_seat(&mut self, seat: SeatId, key: RowKey) {
        if let Some(cell) = self.cell_of(&key) {
            self.desired_columns.insert(seat, cell.column);
        }
        if seat == SeatId::PRIMARY {
            self.selection_cursor = Some(key);
        } else {
            self.seat_cursors.insert(seat, key);
        }
    }

    pub(super) fn cursor_for_seat(&self, seat: SeatId) -> Option<&RowKey> {
        if seat == SeatId::PRIMARY {
            self.selection_cursor()
        } else {
            self.seat_cursors.get(&seat)
        }
    }

    /// Moves to an occupied item in the given direction and scrolls it into view.
    /// Shift extends from the anchor; Ctrl or Command alone moves only the cursor.
    pub fn move_selection(
        &mut self,
        direction: NavDirection,
        modifiers: Modifiers,
    ) -> Option<&RowKey> {
        self.move_for_seat(SeatId::PRIMARY, direction, modifiers)
    }

    fn move_for_seat(
        &mut self,
        seat: SeatId,
        direction: NavDirection,
        modifiers: Modifiers,
    ) -> Option<&RowKey> {
        let desired = self.desired_columns.get(&seat).copied();
        let next = match self.cursor_for_seat(seat) {
            Some(current) => match self.neighbor(current, direction, desired) {
                Some(next) => Some(next),
                None => {
                    if let Some(cell) = self.cell_of(current) {
                        self.reveal_cell(cell);
                    }
                    return None;
                }
            },
            None => self.first_item(),
        }?;
        let key = next.key.clone();
        let desired =
            desired.filter(|_| matches!(direction, NavDirection::Up | NavDirection::Down));
        self.move_to_item(seat, key, modifiers, desired)
    }

    fn move_to_item(
        &mut self,
        seat: SeatId,
        key: RowKey,
        modifiers: Modifiers,
        desired: Option<usize>,
    ) -> Option<&RowKey> {
        let cell = self.cell_of(&key)?;
        if !modifiers.shift && (modifiers.ctrl || modifiers.meta) {
            self.set_cursor_for_seat(seat, key);
        } else {
            if modifiers.shift
                && self.selected.anchor().is_none()
                && let Some(current) = self.cursor_for_seat(seat).cloned()
            {
                self.selected.select(current, &[], SelectionOp::Replace);
            }
            self.select_for_seat(seat, &key, modifiers);
        }
        if let Some(column) = desired {
            self.desired_columns.insert(seat, column);
        }
        self.reveal_cell(cell);
        self.cursor_for_seat(seat)
    }

    fn first_item(&self) -> Option<&GridItem> {
        self.grid_edge(false)
    }

    fn grid_edge(&self, end: bool) -> Option<&GridItem> {
        match &self.data {
            Data::Flow { sections, .. } if end => sections
                .iter()
                .rev()
                .find_map(|section| section.items.last()),
            Data::Flow { sections, .. } => {
                sections.iter().find_map(|section| section.items.first())
            }
            Data::Matrix(cells) if end => cells.last_key_value().map(|(_, item)| item),
            Data::Matrix(cells) => cells.first_key_value().map(|(_, item)| item),
        }
    }

    fn row_edge(&self, key: &RowKey, end: bool) -> Option<&GridItem> {
        let cell = self.cell_of(key)?;
        match &self.data {
            Data::Flow { sections, .. } => {
                let Band::Items(items) = self.geometry.band(sections, cell.row)? else {
                    return None;
                };
                if end { items.last() } else { items.first() }
            }
            Data::Matrix(cells) => {
                let mut row = cells.range(Cell::new(cell.row, 0)..Cell::new(cell.row + 1, 0));
                if end { row.next_back() } else { row.next() }.map(|(_, item)| item)
            }
        }
    }

    fn page_item(&self, key: &RowKey, down: bool, desired: Option<usize>) -> Option<&GridItem> {
        let cell = self.cell_of(key)?;
        let rows = &self.geometry.axes[1];
        let page = self.viewport[1] - self.sticky_inset(cell.row);
        let start = rows.prefix(cell.row);
        let target = if down {
            rows.lookup(start + page).max(cell.row + 1)
        } else {
            rows.lookup((start - page).max(0.0))
                .min(cell.row.checked_sub(1)?)
        };
        let column = desired.unwrap_or(cell.column);
        match &self.data {
            Data::Flow { sections, .. } => {
                let item_at_row = |row| match self.geometry.band(sections, row)? {
                    Band::Items(items) => items.get(column.min(items.len().checked_sub(1)?)),
                    Band::Header(_) => None,
                };
                if down {
                    (target..rows.len())
                        .chain((cell.row + 1..target).rev())
                        .find_map(item_at_row)
                } else {
                    (0..=target)
                        .rev()
                        .chain(target + 1..cell.row)
                        .find_map(item_at_row)
                }
            }
            Data::Matrix(cells) => {
                let row = if down {
                    cells.range(Cell::new(target, 0)..).next().or_else(|| {
                        cells
                            .range(Cell::new(cell.row + 1, 0)..Cell::new(target, 0))
                            .next_back()
                    })
                } else {
                    cells
                        .range(..Cell::new(target + 1, 0))
                        .next_back()
                        .or_else(|| {
                            cells
                                .range(Cell::new(target + 1, 0)..Cell::new(cell.row, 0))
                                .next()
                        })
                }?
                .0
                .row;
                matrix_item_in_column(cells, row, column)
            }
        }
    }

    pub(super) fn neighbor(
        &self,
        key: &RowKey,
        direction: NavDirection,
        desired: Option<usize>,
    ) -> Option<&GridItem> {
        match (&self.data, *self.locations.get(key)?) {
            (Data::Flow { sections, .. }, Place::Flow { section, index }) => {
                flow_neighbor(sections, self.lanes(), section, index, direction, desired)
            }
            (Data::Matrix(cells), Place::Matrix(cell)) => {
                matrix_neighbor(cells, cell, direction, desired)
            }
            _ => None,
        }
    }

    pub(super) fn reveal_cell(&mut self, cell: Cell) {
        let [width, height] = self.viewport;
        let inset = self.sticky_inset(cell.row);
        let [columns, rows] = &self.geometry.axes;
        if let (Some(left), Some(top)) = (
            columns.reveal(cell.column, self.scroll[0], width),
            rows.reveal(cell.row, self.scroll[1] + inset, height - inset),
        ) {
            self.scroll_to([left, top - inset]);
        }
    }

    fn sticky_inset(&self, row: usize) -> f64 {
        self.geometry
            .flow()
            .filter(|rows| {
                self.options.sticky_headers
                    && rows.header_height < self.viewport[1]
                    && rows.has_header_before(row)
            })
            .map_or(0.0, |rows| rows.header_height)
    }

    fn handle_typeahead(
        &mut self,
        tree: &UiTree,
        event: &InputEvent,
        response: &mut InputResponse,
        parent: fret_core::NodeId,
    ) -> bool {
        if tree.input_control_key() != Some(parent)
            && (response.target != Some(parent) || response.consumed)
        {
            return false;
        }
        let Some(text) = fret_base::Typeahead::input_text(event, false) else {
            return false;
        };
        let now = std::time::Duration::try_from_secs_f64(tree.input_time())
            .unwrap_or(std::time::Duration::MAX);
        if !self.typeahead.push(now, text) {
            return false;
        }
        let mut ordered: Vec<_> = self.locations.iter().collect();
        ordered.sort_unstable_by_key(|(_, place)| **place);
        let current = ordered
            .iter()
            .position(|(key, _)| Some(*key) == self.selection_cursor());
        let next = self
            .typeahead
            .find(ordered.len(), current, |index| {
                let key = ordered[index].0;
                if self
                    .node(&crate::GridSlot::Item(key.clone()))
                    .is_some_and(|node| {
                        tree.semantic_flags(node).intersects(
                            fret_core::semantics::SemanticsFlags::DISABLED
                                | fret_core::semantics::SemanticsFlags::HIDDEN,
                        )
                    })
                {
                    return None;
                }
                Some(
                    self.item(key)
                        .and_then(|item| item.value.as_str())
                        .unwrap_or(key.as_str()),
                )
            })
            .map(|index| ordered[index].0.clone());
        if let Some(key) = next
            && let Some(cell) = self.cell_of(&key)
        {
            self.cancel_focus(SeatId::PRIMARY);
            self.select_item(&key, Default::default());
            self.reveal_cell(cell);
        }
        response.consumed = true;
        true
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
            self.set_cursor_for_seat(SeatId::PRIMARY, key);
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
            self.desired_columns.remove(&SeatId::PRIMARY);
        }
        self.seat_cursors.retain(|seat, key| {
            let exists = self.locations.contains_key(key);
            if !exists {
                self.desired_columns.remove(seat);
            }
            exists
        });
        self.prune_focus();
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
    desired: Option<usize>,
) -> Option<&GridItem> {
    let items = &sections[section].items;
    let column = index % lanes;
    let row_start = index - column;
    let desired = desired.unwrap_or(column).min(lanes - 1);
    match direction {
        NavDirection::Left => (column > 0).then(|| &items[index - 1]),
        NavDirection::Right => (column + 1 < lanes).then(|| items.get(index + 1)).flatten(),
        NavDirection::Up if row_start >= lanes => items.get(row_start - lanes + desired),
        NavDirection::Up => {
            let items = sections[..section]
                .iter()
                .rev()
                .find(|section| !section.items.is_empty())?
                .items
                .as_slice();
            let start = (items.len() - 1) / lanes * lanes;
            items.get(start + desired.min(items.len() - start - 1))
        }
        NavDirection::Down => {
            let next = row_start.saturating_add(lanes);
            if next < items.len() {
                return items.get(next + desired.min(items.len() - next - 1));
            }
            let items = &sections[section + 1..]
                .iter()
                .find(|section| !section.items.is_empty())?
                .items;
            items.get(desired.min(items.len().min(lanes) - 1))
        }
        _ => None,
    }
}

fn matrix_neighbor(
    cells: &BTreeMap<Cell, GridItem>,
    cell: Cell,
    direction: NavDirection,
    desired: Option<usize>,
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
    matrix_item_in_column(cells, row, desired.unwrap_or(cell.column))
}

fn matrix_item_in_column(
    cells: &BTreeMap<Cell, GridItem>,
    row: usize,
    column: usize,
) -> Option<&GridItem> {
    let start = Cell::new(row, 0);
    let middle = Cell::new(row, column);
    let end = Cell::new(row + 1, 0);
    cells
        .range(start..middle)
        .next_back()
        .into_iter()
        .chain(cells.range(middle..end).next())
        .min_by_key(|(candidate, _)| candidate.column.abs_diff(column))
        .map(|(_, item)| item)
}
