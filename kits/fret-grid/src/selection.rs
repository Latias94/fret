use std::collections::{HashMap, HashSet};
use std::ops::Range;

use fret_core::{
    ActiveInputDevice, CollectionTopology, InputDeviceId, InputEvent, InputResponse,
    ItemEligibility, KeyCode, Modifiers, NavDirection, NodeEligibility, NodeId, OccupantId,
    PointerButton, PointerId, SeatId, SeatSelectionCursor, SelectionCore, SelectionDelta, UiTree,
    UiValue,
    behaviors::{
        Interaction, SelectionMode, SelectionOp,
        selection::{GridCell, GridNavDelegate, GridTopology},
    },
    semantics::{SemanticActionRequest, SemanticsActions, SemanticsFlags},
};

use crate::{
    Band, Cell, Data, Geometry, Grid, GridItem, ItemLocation, Place, RowKey, interaction::Slots,
};

#[derive(Debug)]
pub(super) struct GridSelection {
    core: SelectionCore<RowKey>,
    delta: SelectionDelta<RowKey>,
    active: HashMap<SeatId, ActiveItem>,
    marquees: HashSet<SeatId>,
    device_presses: HashMap<(InputDeviceId, PointerId), OccupantId>,
    intended: bool,
    bound: bool,
    mounted: bool,
}

#[derive(Debug)]
struct ActiveItem {
    key: RowKey,
    column: usize,
}

impl Default for GridSelection {
    fn default() -> Self {
        Self {
            core: SelectionCore::new(SelectionMode::Multiple),
            delta: SelectionDelta::default(),
            active: HashMap::new(),
            marquees: HashSet::new(),
            device_presses: HashMap::new(),
            intended: false,
            bound: false,
            mounted: false,
        }
    }
}

impl GridSelection {
    pub(super) fn retain(&mut self, previous: &Items<'_>, current: &Items<'_>) {
        if !self.bound {
            self.core
                .retain_with_topology(previous, current, &mut self.delta, |_, _| true);
        }
        self.active.retain(|_, active| {
            current
                .eligibility(&active.key)
                .contains(ItemEligibility::EXISTS)
        });
    }
}

#[derive(Clone, Copy)]
pub(super) struct Items<'a> {
    data: &'a Data,
    locations: &'a HashMap<RowKey, ItemLocation>,
    geometry: &'a Geometry,
    live: Option<LiveItems<'a>>,
    removed: Option<&'a dyn Fn(&RowKey) -> bool>,
    selectable_endpoints: bool,
    row: Option<usize>,
}

#[derive(Clone, Copy)]
struct LiveItems<'a> {
    tree: &'a UiTree,
    slots: &'a Slots,
    seat: SeatId,
    surface: Option<NodeId>,
}

impl<'a> Items<'a> {
    pub(super) fn new(
        data: &'a Data,
        locations: &'a HashMap<RowKey, ItemLocation>,
        geometry: &'a Geometry,
    ) -> Self {
        Self {
            data,
            locations,
            geometry,
            live: None,
            removed: None,
            selectable_endpoints: false,
            row: None,
        }
    }

    fn live(self, tree: Option<&'a UiTree>, slots: &'a Slots, seat: SeatId) -> Self {
        Self {
            live: tree.map(|tree| LiveItems {
                tree,
                slots,
                seat,
                surface: tree.focus_surface(seat),
            }),
            ..self
        }
    }

    fn in_row(self, row: usize) -> Self {
        Self {
            row: Some(row),
            ..self
        }
    }

    fn edge(&self, end: bool) -> Option<&RowKey> {
        let mut keys = self.presentation_order();
        let eligible = |key: &&RowKey| self.eligibility(key).is_focusable();
        if end {
            keys.rfind(eligible)
        } else {
            keys.find(eligible)
        }
    }

    fn row_neighbor(
        &self,
        row: usize,
        from: &RowKey,
        direction: NavDirection,
        desired: &mut Option<usize>,
    ) -> Option<RowKey> {
        GridNavDelegate::default()
            .navigate_with_column(&self.in_row(row), Some(from), direction, desired)
            .cloned()
    }

    fn occupied_row(&self, row: usize, down: bool) -> Option<usize> {
        match self.data {
            Data::Flow { .. } => (row < self.geometry.axes[1].len()).then_some(row),
            Data::Matrix(cells) if down => cells
                .range(Cell::new(row, 0)..)
                .next()
                .map(|(cell, _)| cell.row),
            Data::Matrix(cells) => cells
                .range(..Cell::new(row + 1, 0))
                .next_back()
                .map(|(cell, _)| cell.row),
        }
    }

    fn rows_from(&self, row: Option<usize>, down: bool) -> impl Iterator<Item = usize> + '_ {
        std::iter::successors(
            row.and_then(|row| self.occupied_row(row, down)),
            move |&row| {
                let next = if down {
                    row.checked_add(1)
                } else {
                    row.checked_sub(1)
                }?;
                self.occupied_row(next, down)
            },
        )
    }

    fn neighbor(
        &self,
        from: &RowKey,
        direction: NavDirection,
        desired: &mut Option<usize>,
    ) -> Option<RowKey> {
        let row = self.cell(from)?.row;
        match direction {
            NavDirection::Left | NavDirection::Right => {
                self.row_neighbor(row, from, direction, desired)
            }
            NavDirection::Down | NavDirection::DownLeft | NavDirection::DownRight => self
                .rows_from(row.checked_add(1), true)
                .find_map(|row| self.row_neighbor(row, from, direction, desired)),
            _ => self
                .rows_from(row.checked_sub(1), false)
                .find_map(|row| self.row_neighbor(row, from, direction, desired)),
        }
    }

    fn page(
        &self,
        from: &RowKey,
        down: bool,
        height: f64,
        desired: &mut Option<usize>,
    ) -> Option<RowKey> {
        let cell = self.cell(from)?;
        let rows = &self.geometry.axes[1];
        let start = rows.prefix(cell.row);
        let (target, fallback, direction) = if down {
            let target = rows.lookup(start + height).max(cell.row + 1);
            (target, target.checked_sub(1), NavDirection::Down)
        } else {
            let target = rows
                .lookup((start - height).max(0.0))
                .min(cell.row.checked_sub(1)?);
            (target, target.checked_add(1), NavDirection::Up)
        };
        self.rows_from(Some(target), down)
            .chain(
                self.rows_from(fallback, !down)
                    .take_while(|&row| if down { row > cell.row } else { row < cell.row }),
            )
            .find_map(|row| self.row_neighbor(row, from, direction, desired))
    }

    fn row_items(&self, row: usize) -> impl DoubleEndedIterator<Item = &GridItem> {
        let (items, matrix) = match self.data {
            Data::Flow { sections, .. } => {
                let items = match self.geometry.band(sections, row) {
                    Some(Band::Items(items)) => items,
                    _ => &[],
                };
                (items, None)
            }
            Data::Matrix(cells) => (
                &[][..],
                Some(cells.range(Cell::new(row, 0)..Cell::new(row + 1, 0))),
            ),
        };
        items
            .iter()
            .chain(matrix.into_iter().flat_map(|row| row.map(|(_, item)| item)))
    }

    fn marquee(&self, [columns, rows]: [Range<usize>; 2]) -> impl Iterator<Item = &RowKey> {
        let (flow, matrix) = match self.data {
            Data::Flow { sections, .. } => (Some(sections), None),
            Data::Matrix(cells) => (
                None,
                Some(cells.range(Cell::new(rows.start, 0)..Cell::new(rows.end, 0))),
            ),
        };
        let flow = flow.into_iter().flat_map(move |sections| {
            rows.clone()
                .filter_map(move |row| match self.geometry.band(sections, row) {
                    Some(Band::Items(items)) => Some(items),
                    _ => None,
                })
        });
        let flow_columns = columns.clone();
        flow.flat_map(move |items| {
            &items[flow_columns.start.min(items.len())..flow_columns.end.min(items.len())]
        })
        .chain(
            matrix
                .into_iter()
                .flatten()
                .filter_map(move |(cell, item)| columns.contains(&cell.column).then_some(item)),
        )
        .map(|item| &item.key)
    }
}

impl CollectionTopology<RowKey> for Items<'_> {
    fn eligibility(&self, key: &RowKey) -> ItemEligibility {
        let Some(location) = self.locations.get(key) else {
            return ItemEligibility::empty();
        };
        if self.removed.is_some_and(|removed| removed(key)) {
            return ItemEligibility::empty();
        }
        let mut flags = ItemEligibility::all();
        if let Some(LiveItems {
            tree,
            slots,
            seat,
            surface,
        }) = self.live
        {
            if let Some(occupant) = slots.item_occupant(tree, key, location.place) {
                let node = occupant.node;
                let semantics = tree.semantic_flags(node);
                flags.set(
                    ItemEligibility::VISIBLE,
                    NodeEligibility::projects_semantics(semantics),
                );
                let surface = surface.unwrap_or_else(|| tree.interaction_root(node));
                let enabled = !semantics.contains(SemanticsFlags::DISABLED)
                    && tree.can_interact_for_seat(surface, seat, node, Interaction::Activate);
                flags.set(
                    ItemEligibility::FOCUSABLE | ItemEligibility::SELECTABLE,
                    enabled,
                );
            } else if let Some(&(generation, cached, _)) = slots.cached_eligibility.get(key)
                && generation == location.generation
            {
                flags = cached;
            }
        }
        if self.selectable_endpoints && !flags.is_selectable() {
            flags.remove(ItemEligibility::EXISTS);
        }
        flags
    }

    fn presentation_order<'a>(&'a self) -> impl DoubleEndedIterator<Item = &'a RowKey>
    where
        RowKey: 'a,
    {
        let row = self.row.map(|row| self.row_items(row));
        let all = self.row.is_none().then(|| self.data.ordered_items(None));
        row.into_iter()
            .flatten()
            .chain(all.into_iter().flatten())
            .map(|item| &item.key)
    }

    fn range<'a>(&'a self, anchor: &RowKey, head: &RowKey) -> impl Iterator<Item = &'a RowKey>
    where
        RowKey: 'a,
    {
        self.locations
            .get(anchor)
            .zip(self.locations.get(head))
            .into_iter()
            .flat_map(|(anchor, head)| {
                let (anchor, head) = (anchor.place, head.place);
                self.data
                    .ordered_items(Some((anchor.min(head), anchor.max(head))))
            })
            .map(|item| &item.key)
    }
}

impl GridTopology<RowKey> for Items<'_> {
    fn cell(&self, key: &RowKey) -> Option<GridCell> {
        let cell = self
            .geometry
            .cell_of(self.data, self.locations.get(key)?.place)?;
        Some(GridCell {
            row: cell.row,
            column: cell.column,
        })
    }
}

impl Data {
    fn ordered_items(
        &self,
        bounds: Option<(Place, Place)>,
    ) -> impl DoubleEndedIterator<Item = &GridItem> {
        let (sections, first, last, matrix) = match self {
            Self::Flow { sections, .. } => match bounds {
                Some((
                    Place::Flow {
                        section: start,
                        index: first,
                    },
                    Place::Flow {
                        section: end,
                        index: last,
                    },
                )) => (&sections[start..=end], first, last + 1, None),
                _ => (sections.as_slice(), 0, usize::MAX, None),
            },
            Self::Matrix(cells) => {
                let range = match bounds {
                    Some((Place::Matrix(first), Place::Matrix(last))) => cells.range(first..=last),
                    _ => cells.range(..),
                };
                (&[][..], 0, 0, Some(range))
            }
        };
        sections
            .iter()
            .enumerate()
            .flat_map(move |(index, section)| {
                let start = if index == 0 { first } else { 0 };
                let end = if index + 1 == sections.len() {
                    last.min(section.items.len())
                } else {
                    section.items.len()
                };
                &section.items[start..end]
            })
            .chain(
                matrix
                    .into_iter()
                    .flat_map(|range| range.map(|(_, item)| item)),
            )
    }
}

impl Grid {
    pub(super) fn configure_selection(&mut self, multiple: bool, bound: bool) {
        let mode = if multiple {
            SelectionMode::Multiple
        } else {
            SelectionMode::Single
        };
        if self.selection.core.mode() != mode {
            let local = (!bound && !self.selection.bound).then(|| self.selection_value());
            self.selection.core = SelectionCore::new(mode);
            self.selection.marquees.clear();
            if let Some(value) = local {
                self.read_selection(&value);
            }
        }
        self.selection.bound = bound;
        self.selection.mounted = true;
    }

    pub(super) fn read_selection(&mut self, value: &UiValue) {
        let keys: Vec<_> = selection_keys(value).collect();
        self.selection
            .core
            .select_all(&SelectionKeys(&keys), &mut self.selection.delta);
    }

    pub(super) fn settle_selection_cursor(
        &mut self,
        tree: &UiTree,
        seat: SeatId,
        cursor: SeatSelectionCursor<RowKey>,
        proposal: &UiValue,
    ) {
        self.set_selection_anchor(seat, cursor);
        if self.selection_matches(proposal) {
            return;
        }

        let selected = self.selected();
        let removed = |key: &RowKey| !selected.contains(key);
        let previous = self.items(Some(tree), seat);
        let canonical = Items {
            removed: Some(&removed),
            selectable_endpoints: true,
            ..previous
        };
        if let Some(cursor) = selected.reanchor_with_topology(seat, &previous, &canonical) {
            self.set_selection_anchor(seat, cursor);
        }
    }

    pub(super) fn selection_matches(&self, proposal: &UiValue) -> bool {
        // Proposals contain each selected key once and use the presentation order.
        selection_keys(proposal).try_fold(0, |count, key| {
            self.selected().contains(&key).then_some(count + 1)
        }) == Some(self.selected().len())
    }

    pub(super) fn valid_selection_value(&self, value: &UiValue, list_port: bool) -> bool {
        let is_key =
            |value: &UiValue| matches!(value, UiValue::I64(_) | UiValue::U64(_) | UiValue::Str(_));
        match (list_port, value) {
            (_, UiValue::Null) => true,
            (false, key) => is_key(key),
            (true, UiValue::List(keys)) => {
                (keys.len() <= 1 || self.selected().mode() == SelectionMode::Multiple)
                    && keys.iter().all(is_key)
            }
            _ => false,
        }
    }

    pub(super) fn selection_value(&self) -> UiValue {
        if self.selected().mode() == SelectionMode::Single {
            return self
                .selected()
                .iter()
                .next()
                .map_or(UiValue::Null, RowKey::to_value);
        }
        let mut items: Vec<_> = self
            .selected()
            .iter()
            .filter_map(|key| Some((self.locations.get(key)?.place, key)))
            .collect();
        items.sort_unstable_by_key(|(place, _)| *place);
        UiValue::List(items.into_iter().map(|(_, key)| key.to_value()).collect())
    }

    pub(super) fn set_selection_anchor(
        &mut self,
        seat: SeatId,
        cursor: SeatSelectionCursor<RowKey>,
    ) {
        self.selection.core.set_cursor(seat, cursor);
    }

    pub(super) fn reset_selection_intent(&mut self) {
        self.selection.delta.clear();
        self.selection.intended = false;
    }

    pub(super) fn selection_intended(&self) -> bool {
        self.selection.intended
    }

    pub(super) fn selection_changed(&self) -> bool {
        !self.selection.delta.is_empty()
    }

    pub fn selected(&self) -> &SelectionCore<RowKey> {
        &self.selection.core
    }

    /// The primary seat's active item for navigation, independently of its range anchor.
    pub fn selection_cursor(&self) -> Option<&RowKey> {
        self.selection_cursor_for_seat(SeatId::PRIMARY)
    }

    pub fn selection_cursor_for_seat(&self, seat: SeatId) -> Option<&RowKey> {
        Some(&self.selection.active.get(&seat)?.key)
    }

    pub fn clear_selection(&mut self) {
        if self.selection.bound {
            return;
        }
        self.selection.core.clear(&mut self.selection.delta);
        self.selection.active.clear();
        self.selection.marquees.clear();
    }

    pub(super) fn prepare_selection_removal(&mut self, removed: impl Fn(&RowKey) -> bool) {
        let previous = Items::new(&self.data, &self.locations, &self.geometry);
        let current = Items {
            removed: Some(&removed),
            ..previous
        };
        self.selection.retain(&previous, &current);
    }

    pub(super) fn add_selection(&mut self, key: &RowKey) {
        if self.selection.bound {
            return;
        }
        let items = Items::new(&self.data, &self.locations, &self.geometry);
        self.selection
            .core
            .add(key, &items, &mut self.selection.delta);
    }

    fn items<'a>(&'a self, tree: Option<&'a UiTree>, seat: SeatId) -> Items<'a> {
        Items::new(&self.data, &self.locations, &self.geometry).live(tree, &self.slots, seat)
    }

    pub(super) fn item_eligible(
        &self,
        tree: &UiTree,
        seat: SeatId,
        surface: Option<NodeId>,
        key: &RowKey,
    ) -> bool {
        let mut items = self.items(Some(tree), seat);
        if let Some(live) = &mut items.live {
            live.surface = surface.or(live.surface);
        }
        items.eligibility(key).is_focusable()
    }

    /// Routes selection and navigation after core dispatch. Forward pointer presses as well as
    /// releases so selection can validate the pressed occupant. Sync to publish the active item.
    pub fn handle_selection_input(
        &mut self,
        tree: &mut UiTree,
        event: &InputEvent,
        response: &mut InputResponse,
    ) -> bool {
        let handled = !self.selection.bound && self.route_selection_input(tree, event, response);
        if handled && let Some(parent) = self.slot_parent_in(tree) {
            self.publish_selection(tree, parent);
        }
        handled
    }

    /// Routes an advertised action on a live local grid item. Mounted bindings use
    /// [`crate::GridMounts::handle_selection_action`] to settle host receipts.
    pub fn handle_selection_action(
        &mut self,
        tree: &mut UiTree,
        surface: NodeId,
        request: SemanticActionRequest,
    ) -> bool {
        if self.selection.bound || !self.route_selection_action(tree, surface, request) {
            return false;
        }
        if let Some(parent) = self.slot_parent_in(tree) {
            self.publish_selection(tree, parent);
        }
        true
    }

    pub(super) fn route_selection_action(
        &mut self,
        tree: &UiTree,
        surface: NodeId,
        request: SemanticActionRequest,
    ) -> bool {
        if request.action != SemanticsActions::ACTIVATE
            || tree.semantics_id(request.target) != request.semantics_id
            || !tree.semantic_action_allowed(surface, request.target, request.action)
        {
            return false;
        }
        let Some(key) = self.resident_item(tree, request.target).cloned() else {
            return false;
        };
        let seat = SeatId::PRIMARY;
        if !self.select_for_seat(
            Some(tree),
            seat,
            &key,
            self.activation_op(Modifiers::default()),
            None,
        ) {
            return false;
        }
        self.cancel_focus(seat);
        true
    }

    pub(super) fn route_selection_input(
        &mut self,
        tree: &mut UiTree,
        event: &InputEvent,
        response: &mut InputResponse,
    ) -> bool {
        let Some(parent) = self.slot_parent_in(tree) else {
            return false;
        };
        let seat = response.seat;
        let device = response.pointer_device;
        if let Some(handled) = self.route_marquee(tree, parent, event, response) {
            return handled;
        }
        if let InputEvent::PointerUp {
            id,
            button: PointerButton::Primary,
            ..
        } = event
        {
            if response.suppressed || response.ime_owned {
                return false;
            }
            let captured = self.take_selection_press(device, *id);
            let Some(node) = tree.input_activation() else {
                return false;
            };
            let Some(pressed) =
                captured.filter(|pressed| pressed.node == node && pressed.is_live_in(tree))
            else {
                return false;
            };
            let Some(key) = self.resident_item(tree, pressed.node).cloned() else {
                return false;
            };
            let op = self.activation_op(tree.input_modifiers());
            if !self.select_for_seat(Some(tree), seat, &key, op, None) {
                return false;
            }
            self.cancel_focus(seat);
            response.consumed = true;
            return true;
        }
        if response.suppressed || response.ime_owned {
            return false;
        }
        match event {
            InputEvent::PointerDown {
                id,
                button: PointerButton::Primary,
                ..
            } => {
                self.take_selection_press(device, *id);
                if let Some(occupant) = response
                    .target
                    .and_then(|node| self.item_at_node(tree, parent, node))
                {
                    if device == InputDeviceId::DEFAULT {
                        self.slots.selection_presses.insert(*id, occupant);
                    } else {
                        self.selection
                            .device_presses
                            .insert((device, *id), occupant);
                    }
                }
                return false;
            }
            InputEvent::PointerCancel { id } => {
                self.take_selection_press(device, *id);
                return false;
            }
            InputEvent::WindowFocus(false) => {
                self.slots.selection_presses.clear();
                self.cancel_marquees();
                return false;
            }
            InputEvent::Cancel { .. } if self.selection.marquees.contains(&seat) => {
                self.cancel_marquee(seat);
            }
            InputEvent::KeyDown { stroke, .. }
                if stroke.key == KeyCode::Tab
                    && !stroke.modifiers.shortcut()
                    && response.target == Some(parent)
                    && self.selection_cursor_for_seat(seat).is_none() =>
            {
                let Some(key) = self.items(Some(tree), seat).edge(false).cloned() else {
                    return false;
                };
                if let Some(cell) = self.cell_of(&key) {
                    self.reveal_cell(cell);
                }
                self.set_cursor_for_seat(seat, key);
            }
            InputEvent::KeyDown { stroke, .. }
                if !response.consumed
                    && matches!(stroke.key, KeyCode::GamepadL1 | KeyCode::GamepadR1)
                    && tree.focused_for_seat(seat).is_some_and(|node| {
                        node == parent || self.resident_item(tree, node).is_some()
                    }) =>
            {
                let direction = if stroke.key == KeyCode::GamepadL1 {
                    NavDirection::Up
                } else {
                    NavDirection::Down
                };
                self.cancel_focus(seat);
                if !self
                    .reorder_selection_in(Some((tree, parent)), seat, direction)
                    .unwrap_or(false)
                {
                    return false;
                }
            }
            InputEvent::Confirm { .. }
            | InputEvent::KeyDown {
                stroke:
                    fret_core::KeyStroke {
                        key: KeyCode::GamepadSouth,
                        ..
                    },
                repeat: false,
            } => {
                let Some(target) = tree.input_activation().or(response.target) else {
                    return false;
                };
                let key = if target == parent {
                    self.selection_cursor_for_seat(seat)
                        .cloned()
                        .or_else(|| self.items(Some(tree), seat).edge(false).cloned())
                } else {
                    self.resident_item(tree, target).cloned()
                };
                let Some(key) = key else {
                    return false;
                };
                self.cancel_focus(seat);
                if !self.activate_item(tree, seat, &key, Modifiers::default()) {
                    return false;
                }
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
                self.cancel_focus(seat);
                let modifiers = stroke.modifiers;
                match stroke.key {
                    KeyCode::Arrow(direction) if modifiers.alt => {
                        if !self
                            .reorder_selection_in(Some((tree, parent)), seat, direction)
                            .unwrap_or(false)
                        {
                            return false;
                        }
                    }
                    KeyCode::Arrow(direction) => {
                        self.move_for_seat(Some(tree), seat, direction, modifiers);
                    }
                    KeyCode::Home | KeyCode::End => {
                        let end = stroke.key == KeyCode::End;
                        let items = self.items(Some(tree), seat);
                        let target = if modifiers.ctrl || modifiers.meta {
                            items.edge(end).cloned()
                        } else {
                            self.selection_cursor_for_seat(seat)
                                .or_else(|| items.edge(false))
                                .and_then(|key| items.cell(key))
                                .and_then(|cell| items.in_row(cell.row).edge(end).cloned())
                        };
                        if let Some(key) = target {
                            self.move_to_item(Some(tree), seat, key, modifiers, None);
                        }
                    }
                    KeyCode::PageUp | KeyCode::PageDown => {
                        self.move_page(tree, seat, stroke.key == KeyCode::PageDown, modifiers);
                    }
                    KeyCode::Space if !repeat => {
                        if !modifiers.shortcut()
                            && !modifiers.shift
                            && self.handle_typeahead(tree, event, response, parent)
                        {
                            return true;
                        }
                        let items = self.items(Some(tree), seat);
                        let key = self
                            .selection_cursor_for_seat(seat)
                            .or_else(|| items.edge(false))
                            .cloned();
                        if let Some(key) = key {
                            self.activate_item(tree, seat, &key, modifiers);
                        }
                    }
                    KeyCode::Space => {}
                    _ if self.selected().mode() == SelectionMode::Multiple
                        && stroke.primary_letter_for(tree.shortcut_platform(), b'a') =>
                    {
                        let items = Items::new(&self.data, &self.locations, &self.geometry).live(
                            Some(tree),
                            &self.slots,
                            seat,
                        );
                        let key = self
                            .selection_cursor_for_seat(seat)
                            .filter(|key| items.eligibility(key).is_selectable())
                            .or_else(|| items.edge(false))
                            .cloned();
                        self.selection
                            .core
                            .select_all(&items, &mut self.selection.delta);
                        self.selection.intended = true;
                        self.selection.core.set_cursor(
                            seat,
                            SeatSelectionCursor {
                                anchor: key.clone(),
                                range_head: key,
                            },
                        );
                    }
                    _ => return self.handle_typeahead(tree, event, response, parent),
                }
            }
            InputEvent::Navigate {
                direction, device, ..
            } if tree.input_control_key() == Some(parent) => {
                self.cancel_focus(seat);
                let modifiers = if *device == ActiveInputDevice::Keyboard {
                    tree.input_modifiers()
                } else {
                    Modifiers::default()
                };
                response.consumed = self.navigate_grid(tree, parent, seat, *direction, modifiers);
                return response.consumed;
            }
            InputEvent::TextCommit(_) => {
                return self.handle_typeahead(tree, event, response, parent);
            }
            _ => return false,
        }
        response.consumed = true;
        true
    }

    /// Selects a model item by key without consulting any skin. Shift extends in row-major
    /// order; Ctrl or Command toggles. Use `handle_selection_input` for live input eligibility.
    pub fn select_item(&mut self, key: &RowKey, modifiers: Modifiers) -> bool {
        !self.selection.bound
            && self.select_for_seat(None, SeatId::PRIMARY, key, selection_op(modifiers), None)
    }

    fn mounted_listbox(&self) -> bool {
        self.selection.mounted && self.geometry.flow().is_some()
    }

    fn activation_op(&self, modifiers: Modifiers) -> SelectionOp {
        if self.mounted_listbox() && !modifiers.shift {
            SelectionOp::Toggle
        } else {
            selection_op(modifiers)
        }
    }

    fn activate_item(
        &mut self,
        tree: &UiTree,
        seat: SeatId,
        key: &RowKey,
        modifiers: Modifiers,
    ) -> bool {
        let column = self.desired_column(seat);
        let op = self.activation_op(modifiers);
        if self.select_for_seat(Some(tree), seat, key, op, column)
            && let Some(cell) = self.cell_of(key)
        {
            self.reveal_cell(cell);
            return true;
        }
        false
    }

    fn select_for_seat(
        &mut self,
        tree: Option<&UiTree>,
        seat: SeatId,
        key: &RowKey,
        op: SelectionOp,
        column: Option<usize>,
    ) -> bool {
        let items =
            Items::new(&self.data, &self.locations, &self.geometry).live(tree, &self.slots, seat);
        if !items.eligibility(key).is_selectable() {
            return false;
        }
        let selection = &mut self.selection;
        if op == SelectionOp::Extend {
            let endpoints = Items {
                selectable_endpoints: true,
                ..items
            };
            if let Some(cursor) = selection
                .core
                .reanchor_with_topology(seat, &items, &endpoints)
            {
                selection.core.set_cursor(seat, cursor);
            }
            if selection
                .core
                .cursor(seat)
                .and_then(|cursor| cursor.anchor.as_ref())
                .is_none()
                && let Some(active) = selection.active.get(&seat)
                && items.eligibility(&active.key).is_selectable()
            {
                selection.core.set_cursor(
                    seat,
                    SeatSelectionCursor {
                        anchor: Some(active.key.clone()),
                        range_head: None,
                    },
                );
            }
        }
        selection
            .core
            .select(seat, key, op, &items, &mut selection.delta);
        selection.intended = true;
        self.set_active(seat, key.clone(), column);
        true
    }

    pub(super) fn set_cursor_for_seat(&mut self, seat: SeatId, key: RowKey) {
        self.set_active(seat, key, None);
    }

    fn set_active(&mut self, seat: SeatId, key: RowKey, desired: Option<usize>) {
        if let Some(cell) = self.cell_of(&key) {
            self.selection.active.insert(
                seat,
                ActiveItem {
                    key,
                    column: desired.unwrap_or(cell.column),
                },
            );
        }
    }

    fn desired_column(&self, seat: SeatId) -> Option<usize> {
        self.selection.active.get(&seat).map(|active| active.column)
    }

    /// Moves to an occupied item in the given direction and scrolls it into view.
    /// Shift extends from the anchor; Ctrl or Command alone moves only the cursor.
    pub fn move_selection(
        &mut self,
        direction: NavDirection,
        modifiers: Modifiers,
    ) -> Option<&RowKey> {
        if self.selection.bound {
            return None;
        }
        self.move_for_seat(None, SeatId::PRIMARY, direction, modifiers)
    }

    fn move_for_seat(
        &mut self,
        tree: Option<&UiTree>,
        seat: SeatId,
        direction: NavDirection,
        modifiers: Modifiers,
    ) -> Option<&RowKey> {
        let mut desired = self.desired_column(seat);
        let items = self.items(tree, seat);
        let current = self
            .selection_cursor_for_seat(seat)
            .or_else(|| self.selected().cursor(seat)?.range_head.as_ref())
            .filter(|key| self.locations.contains_key(*key));
        let key = match current {
            Some(current) => match items.neighbor(current, direction, &mut desired) {
                Some(next) => next,
                None => {
                    if items.eligibility(current).is_focusable()
                        && let Some(cell) = self.cell_of(current)
                    {
                        self.reveal_cell(cell);
                    }
                    return None;
                }
            },
            None => items.edge(false)?.clone(),
        };
        self.move_to_item(tree, seat, key, modifiers, desired)
    }

    fn navigate_grid(
        &mut self,
        tree: &mut UiTree,
        parent: NodeId,
        seat: SeatId,
        direction: NavDirection,
        modifiers: Modifiers,
    ) -> bool {
        let surface = tree.interaction_root(parent);
        let focused_item = tree
            .focused_for_seat(seat)
            .and_then(|node| self.item_at_node(tree, parent, node))
            .and_then(|occupant| self.resident_item(tree, occupant.node))
            .filter(|key| self.selection_cursor_for_seat(seat) != Some(key))
            .cloned();
        if let Some(key) = focused_item {
            self.set_cursor_for_seat(seat, key);
        }
        let before = self.scroll;
        let moved = self
            .move_for_seat(Some(tree), seat, direction, modifiers)
            .is_some();
        if moved || before != self.scroll {
            // The grid owns directional focus. Its visible active descendant follows the
            // cursor once sync realizes the target, even when focus started in a cell.
            if tree.focused_for_seat(seat) != Some(parent) {
                let _ = tree.navigate_focus_for_seat(surface, seat, parent);
            }
            tree.request_anim_frame(surface);
            return true;
        }
        tree.continue_nav_at_boundary(surface, seat, parent, direction)
    }

    fn move_page(&mut self, tree: &UiTree, seat: SeatId, down: bool, modifiers: Modifiers) {
        let mut desired = self.desired_column(seat);
        let items = self.items(Some(tree), seat);
        let target = if let Some(key) = self.selection_cursor_for_seat(seat) {
            let page = self.viewport[1]
                - self
                    .cell_of(key)
                    .map_or(0.0, |cell| self.sticky_inset(cell.row));
            items.page(key, down, page, &mut desired)
        } else {
            items.edge(false).cloned()
        };
        if let Some(key) = target {
            self.move_to_item(Some(tree), seat, key, modifiers, desired);
        }
    }

    fn move_to_item(
        &mut self,
        tree: Option<&UiTree>,
        seat: SeatId,
        key: RowKey,
        modifiers: Modifiers,
        desired: Option<usize>,
    ) -> Option<&RowKey> {
        let cell = self.cell_of(&key)?;
        let focus_only = if tree.is_some() && self.mounted_listbox() {
            !modifiers.shift || self.selected().mode() == SelectionMode::Single
        } else {
            !modifiers.shift && (modifiers.ctrl || modifiers.meta)
        };
        if focus_only {
            self.set_active(seat, key, desired);
        } else if !self.select_for_seat(tree, seat, &key, selection_op(modifiers), desired) {
            return None;
        }
        self.reveal_cell(cell);
        self.selection_cursor_for_seat(seat)
    }

    pub(super) fn neighbor(&self, key: &RowKey, direction: NavDirection) -> Option<RowKey> {
        self.items(None, SeatId::PRIMARY)
            .neighbor(key, direction, &mut None)
    }

    fn handle_typeahead(
        &mut self,
        tree: &UiTree,
        event: &InputEvent,
        response: &mut InputResponse,
        parent: NodeId,
    ) -> bool {
        if tree.input_control_key() != Some(parent)
            && (response.target != Some(parent) || response.consumed)
        {
            return false;
        }
        let Some(text) = fret_base::Typeahead::input_text(event, false) else {
            return false;
        };
        let Some(owner) = tree.occupant_id(parent) else {
            return false;
        };
        let seat = response.seat;
        let current_stamp = tree.seat_stamp(seat);
        let (stamp, matcher) = self.typeahead.entry(seat).or_default();
        if *stamp != current_stamp {
            matcher.clear();
            *stamp = current_stamp;
        }
        let now = std::time::Duration::try_from_secs_f64(tree.input_time())
            .unwrap_or(std::time::Duration::MAX);
        if !matcher.push_for(tree, owner, now, text) {
            return false;
        }
        let items = self.items(Some(tree), seat);
        let key = self.typeahead[&seat]
            .1
            .find_key(tree, &items, self.selection_cursor_for_seat(seat), |key| {
                self.item(key)
                    .and_then(|item| item.value.as_str().or_else(|| item.key.as_str()))
            })
            .cloned();
        if let Some(key) = key {
            self.cancel_focus(seat);
            self.move_to_item(Some(tree), seat, key, Modifiers::default(), None);
        }
        response.consumed = true;
        true
    }

    /// Commits a standalone content-space marquee. Mounted selection ports use
    /// [`crate::GridMounts::select_marquee`]. Returns whether the rectangle was handled.
    pub fn select_marquee(&mut self, start: [f64; 2], end: [f64; 2], additive: bool) -> bool {
        !self.selection.bound && self.commit_marquee(None, SeatId::PRIMARY, start, end, additive)
    }

    pub(super) fn commit_marquee(
        &mut self,
        tree: Option<&UiTree>,
        seat: SeatId,
        start: [f64; 2],
        end: [f64; 2],
        additive: bool,
    ) -> bool {
        let Some(bands) = self.marquee_bands(start, end) else {
            return false;
        };
        let items = self.items(tree, seat);
        let limit = if self.selected().mode() == SelectionMode::Single {
            1
        } else {
            usize::MAX
        };
        let mut keys: Vec<_> = items
            .marquee(bands)
            .filter(|key| items.eligibility(key).is_selectable())
            .take(limit)
            .cloned()
            .collect();
        let endpoint = keys.last().cloned();
        if additive {
            if limit == 1 && !self.selected().is_empty() {
                return true;
            }
            keys.extend(self.selected().iter().cloned());
        }
        self.selection.marquees.clear();
        self.selection
            .core
            .select_all(&SelectionKeys(&keys), &mut self.selection.delta);
        self.selection.intended = true;
        self.set_selection_anchor(
            seat,
            SeatSelectionCursor {
                anchor: endpoint.clone(),
                range_head: endpoint.clone(),
            },
        );
        if let Some(key) = endpoint {
            self.set_cursor_for_seat(seat, key);
        } else if !additive {
            self.selection.active.remove(&seat);
        }
        true
    }

    /// Previews an additive marquee for `seat`. An empty rectangle retracts the preview.
    pub fn preview_marquee(&mut self, tree: &UiTree, seat: SeatId, start: [f64; 2], end: [f64; 2]) {
        if !self.selection.bound
            && let Some(bands) = self.marquee_bands(start, end)
        {
            self.selection.marquees.insert(seat);
            self.apply_marquee(Some(tree), seat, bands);
        }
    }

    /// Commits this seat's current marquee preview.
    pub fn finish_marquee(&mut self, seat: SeatId) {
        self.selection.marquees.remove(&seat);
        self.selection.core.finish_range_contribution(seat);
    }

    /// Retracts this seat's preview without changing its selection anchor or cursor.
    pub fn cancel_marquee(&mut self, seat: SeatId) {
        if !self.selection.marquees.remove(&seat) {
            return;
        }
        let items = Items::new(&self.data, &self.locations, &self.geometry);
        self.selection
            .core
            .apply_range_contribution(seat, [], &items, &mut self.selection.delta);
    }

    fn apply_marquee(&mut self, tree: Option<&UiTree>, seat: SeatId, bands: [Range<usize>; 2]) {
        let items =
            Items::new(&self.data, &self.locations, &self.geometry).live(tree, &self.slots, seat);
        self.selection.core.apply_range_contribution(
            seat,
            items.marquee(bands),
            &items,
            &mut self.selection.delta,
        );
    }

    pub(super) fn single_marquee_key(
        &self,
        tree: &UiTree,
        seat: SeatId,
        bands: [Range<usize>; 2],
    ) -> Option<RowKey> {
        if self.selected().mode() != SelectionMode::Single {
            return None;
        }
        let items = self.items(Some(tree), seat);
        items
            .marquee(bands)
            .find(|key| items.eligibility(key).is_selectable())
            .cloned()
    }

    pub(super) fn marquee_bands(
        &self,
        start: [f64; 2],
        end: [f64; 2],
    ) -> Option<[Range<usize>; 2]> {
        start.into_iter().chain(end).all(f64::is_finite).then(|| {
            std::array::from_fn(|axis| {
                self.geometry.axes[axis]
                    .overlapping(start[axis].min(end[axis]), start[axis].max(end[axis]))
            })
        })
    }

    pub(super) fn cancel_marquees(&mut self) {
        self.selection.device_presses.clear();
        let items = Items::new(&self.data, &self.locations, &self.geometry);
        for seat in self.selection.marquees.drain() {
            self.selection.core.apply_range_contribution(
                seat,
                [],
                &items,
                &mut self.selection.delta,
            );
        }
    }

    pub(super) fn take_selection_press(
        &mut self,
        device: InputDeviceId,
        pointer: PointerId,
    ) -> Option<OccupantId> {
        if device == InputDeviceId::DEFAULT {
            self.slots.selection_presses.remove(&pointer)
        } else {
            self.selection.device_presses.remove(&(device, pointer))
        }
    }
}

fn selection_op(modifiers: Modifiers) -> SelectionOp {
    if modifiers.shift {
        SelectionOp::Extend
    } else if modifiers.ctrl || modifiers.meta {
        SelectionOp::Toggle
    } else {
        SelectionOp::Replace
    }
}

fn selection_keys(value: &UiValue) -> impl Iterator<Item = RowKey> + '_ {
    let values = match value {
        UiValue::List(values) => values.as_ref(),
        value => std::slice::from_ref(value),
    };
    values.iter().filter_map(RowKey::from_value)
}

struct SelectionKeys<'a>(&'a [RowKey]);

impl CollectionTopology<RowKey> for SelectionKeys<'_> {
    fn eligibility(&self, _: &RowKey) -> ItemEligibility {
        ItemEligibility::all()
    }

    fn presentation_order<'a>(&'a self) -> impl DoubleEndedIterator<Item = &'a RowKey>
    where
        RowKey: 'a,
    {
        self.0.iter()
    }
}
