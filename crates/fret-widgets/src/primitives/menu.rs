use std::{collections::HashMap, iter::successors};

use fret_core::behaviors::{Interaction, Layer, LayerKind, Placement, PlacementSide};
use fret_core::input::{
    CaptureIntercept, CaptureRule, ControlKeys, CursorIcon, KeyCode, KeyStroke,
};
use fret_core::layout::{Direction, Display, Length, Overflow};
use fret_core::semantics::{
    HasPopup, SemanticsActions as A, SemanticsFlags as F, SemanticsNode, SemanticsRole as R,
};
use fret_core::{
    ChangeSource, CueTrigger, EditMode, EditPhase, NavDirection, NodeId, NodeKind, NodeStyle,
    PathId, PseudoState, SeatId, TreeError, UiTree, UiValue,
};
use smol_str::SmolStr;

use super::{
    Control, Target, Typeahead, Widgets, column, controls::control_cue, emit, roving, spawn,
    text_child,
};

#[derive(Debug)]
pub struct Dropdown {
    pub items: Vec<MenuItem>,
    /// Zero-based index of a root-level option, including separators in the index.
    pub selected: Option<usize>,
    /// Receives the label of an activated option, including options in submenus.
    pub path: Option<PathId>,
}

/// Authored content for one row of a dropdown or submenu.
#[derive(Debug)]
pub struct MenuItem {
    label: SmolStr,
    kind: ItemKind<Vec<MenuItem>, bool>,
    disabled: bool,
}

#[derive(Debug)]
enum ItemKind<T, C> {
    Option,
    Checkable(C),
    Separator,
    Submenu(T),
}

impl MenuItem {
    pub fn option(label: impl Into<SmolStr>) -> Self {
        Self::new(label, ItemKind::Option)
    }

    /// Toggles a retained checked state and keeps its menu open.
    pub fn checkable(label: impl Into<SmolStr>, checked: bool) -> Self {
        Self::new(label, ItemKind::Checkable(checked))
    }

    pub fn separator() -> Self {
        Self::new(SmolStr::default(), ItemKind::Separator)
    }

    pub fn submenu(label: impl Into<SmolStr>, items: Vec<Self>) -> Self {
        Self::new(label, ItemKind::Submenu(items))
    }

    #[must_use]
    pub fn with_disabled(mut self, disabled: bool) -> Self {
        self.disabled = disabled;
        self
    }

    fn new(label: impl Into<SmolStr>, kind: ItemKind<Vec<Self>, bool>) -> Self {
        Self {
            label: label.into(),
            kind,
            disabled: false,
        }
    }
}

#[derive(Debug)]
pub(super) struct Menu {
    label: NodeId,
    layer: NodeId,
    levels: HashMap<NodeId, Level>,
    selected: Option<ItemAddress>,
    path: Option<PathId>,
    listbox: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct ItemAddress {
    layer: NodeId,
    index: usize,
}

#[derive(Debug, Default)]
struct Level {
    rows: Vec<Row>,
    typeahead: Typeahead,
    reveal_after_layout: Option<SeatId>,
    hover_opened: bool,
}

#[derive(Debug)]
struct Row {
    node: NodeId,
    label: SmolStr,
    kind: ItemKind<NodeId, ()>,
}

impl Widgets {
    pub(super) fn mount_menu(
        &mut self,
        tree: &mut UiTree,
        id: NodeId,
        config: Dropdown,
    ) -> Result<Menu, TreeError> {
        let label = text_child(tree, id, SmolStr::default())?;
        tree.node_mut(id)
            .and_then(|mut node| node.set_cursor(Some(CursorIcon::Pointer)))
            .unwrap_or_default();
        tree.set_control_keys(
            id,
            ControlKeys::KEYBOARD_ONLY
                | ControlKeys::VERTICAL
                | ControlKeys::ALT_DOWN
                | ControlKeys::TYPEAHEAD,
        );
        let layer = spawn_popup(tree, id)?;
        let mut menu = Menu {
            label,
            layer,
            levels: HashMap::new(),
            selected: None,
            path: config.path,
            listbox: config
                .items
                .iter()
                .all(|item| matches!(item.kind, ItemKind::Option)),
        };
        menu.mount_level(tree, &mut self.targets, id, layer, config.items)?;
        let selected = config.selected.map(|index| ItemAddress { layer, index });
        menu.select(
            tree,
            id,
            selected.filter(|&item| {
                menu.row(item)
                    .is_some_and(|row| matches!(row.kind, ItemKind::Option))
            }),
        );
        Ok(menu)
    }

    pub fn dropdown_layer(&self, id: NodeId) -> Option<NodeId> {
        match self.controls.get(&id)? {
            Control::Menu(menu) => Some(menu.layer),
            _ => None,
        }
    }

    pub(super) fn activate_menu_trigger(
        &mut self,
        tree: &mut UiTree,
        root: NodeId,
        owner: NodeId,
        source: ChangeSource,
        seat: SeatId,
    ) -> bool {
        let Some(layer) = self.dropdown_layer(owner) else {
            return false;
        };
        self.set_menu_expanded(
            tree,
            root,
            owner,
            !tree.layers().contains(layer),
            source,
            seat,
        )
    }

    pub(super) fn activate_menu_item(
        &mut self,
        tree: &mut UiTree,
        root: NodeId,
        item: NodeId,
        owner: NodeId,
        source: ChangeSource,
        seat: SeatId,
    ) -> bool {
        let Some((target_owner, address, row)) = self.menu_row(tree, item) else {
            return false;
        };
        if target_owner != owner
            || !tree.layers().contains(address.layer)
            || !row.available(tree, address.layer)
        {
            return false;
        }
        let intent = if is_pointer_source(source) {
            Interaction::Pointer
        } else {
            Interaction::Activate
        };
        if !tree.can_interact_for_seat(root, seat, item, intent) {
            return false;
        }
        let Some(Control::Menu(menu)) = self.controls.get_mut(&owner) else {
            return false;
        };
        menu.activate_item(tree, root, owner, address, source, seat)
    }

    pub(super) fn set_menu_expanded(
        &mut self,
        tree: &mut UiTree,
        root: NodeId,
        target: NodeId,
        expanded: bool,
        source: ChangeSource,
        seat: SeatId,
    ) -> bool {
        let Some((owner, layer)) = self.menu_popup(tree, target) else {
            return false;
        };
        let changed = if expanded {
            let Some(Control::Menu(menu)) = self.controls.get_mut(&owner) else {
                return false;
            };
            let initial = menu.selected_at(tree, layer);
            menu.open_level(tree, root, layer, initial, source, seat)
        } else {
            close_popup(tree, layer, source, seat)
        };
        self.sync_dropdown_semantics(tree);
        changed
    }

    pub(super) fn menu_key(
        &mut self,
        tree: &mut UiTree,
        root: NodeId,
        route: NodeId,
        stroke: &KeyStroke,
        seat: SeatId,
    ) -> bool {
        let Some((owner, layer)) = self.menu_route(tree, route) else {
            return false;
        };
        let current = tree
            .focused_for_seat(seat)
            .and_then(|node| self.menu_row(tree, node))
            .filter(|&(target_owner, address, _)| target_owner == owner && address.layer == layer)
            .map(|(_, address, _)| address.index);
        let Some(Control::Menu(menu)) = self.controls.get_mut(&owner) else {
            return false;
        };
        menu.key(tree, root, layer, stroke, current, seat)
    }

    pub(super) fn menu_hover(
        &mut self,
        tree: &mut UiTree,
        root: NodeId,
        target: NodeId,
        source: ChangeSource,
        seat: SeatId,
    ) {
        let Some((owner, address, row)) = self.menu_row(tree, target) else {
            return;
        };
        if tree.layer_surface(address.layer) != Some(root)
            || !row.available(tree, address.layer)
            || !tree.can_interact_for_seat(root, seat, target, Interaction::Pointer)
        {
            return;
        }
        if let ItemKind::Submenu(layer) = row.kind {
            if tree.layers().contains(layer) {
                return;
            }
            if let Some(Control::Menu(menu)) = self.controls.get_mut(&owner)
                && menu.open_level(tree, root, layer, None, source, seat)
            {
                if let Some(level) = menu.levels.get_mut(&layer) {
                    level.hover_opened = true;
                }
                return;
            }
        }
        close_child_popup(tree, root, address.layer, source, seat);
    }

    pub(super) fn sync_dropdown_semantics(&mut self, tree: &mut UiTree) {
        let open = tree.layers().paint_order().filter_map(|layer| {
            let anchor = layer.anchor?;
            let (owner, popup) = self.menu_popup(tree, anchor)?;
            (popup == layer.root).then_some((owner, anchor, popup))
        });
        // Closing a placed layer dirties its anchor when it rejoins the layout tree.
        let closed = tree.dirty_nodes().iter().filter_map(|&anchor| {
            if !tree.authored_semantics(anchor)?.flags.contains(F::EXPANDED) {
                return None;
            }
            let (owner, popup) = self.menu_popup(tree, anchor)?;
            (!tree.layers().contains(popup)).then_some((owner, anchor, popup))
        });
        let pending: Vec<_> = open.chain(closed).collect();
        for (owner, anchor, layer) in pending {
            if let Some(Control::Menu(menu)) = self.controls.get_mut(&owner) {
                menu.sync_popup_semantics(tree, anchor, layer);
            }
        }
    }

    pub(super) fn sync_menu_layout(&mut self, tree: &mut UiTree) {
        // Opening assigns focus before layout computes the popup's scroll range.
        let pending: Vec<_> = tree
            .layers()
            .paint_order()
            .filter_map(|layer| {
                let (owner, popup) = self
                    .menu_popup(tree, layer.anchor?)
                    .filter(|&(_, popup)| popup == layer.root)?;
                let Control::Menu(menu) = self.controls.get_mut(&owner)? else {
                    return None;
                };
                let seat = menu.levels.get_mut(&popup)?.reveal_after_layout.take()?;
                let surface = tree.layer_surface(popup)?;
                let focus = tree
                    .focused_for_seat(seat)
                    .filter(|&id| tree.parent(id) == Some(popup))?;
                Some((surface, focus))
            })
            .collect();
        for (surface, focus) in pending {
            let _ = tree.scroll_into_view(surface, focus);
        }
    }

    fn menu_row(&self, tree: &UiTree, node: NodeId) -> Option<(NodeId, ItemAddress, &Row)> {
        let &Target::Option(owner, index) = self.targets.get(&node)? else {
            return None;
        };
        let address = ItemAddress {
            layer: tree.parent(node)?,
            index,
        };
        let Control::Menu(menu) = self.controls.get(&owner)? else {
            return None;
        };
        let row = menu.row(address)?;
        (row.node == node).then_some((owner, address, row))
    }

    fn menu_popup(&self, tree: &UiTree, anchor: NodeId) -> Option<(NodeId, NodeId)> {
        if let Some(layer) = self.dropdown_layer(anchor) {
            return Some((anchor, layer));
        }
        let (owner, _, row) = self.menu_row(tree, anchor)?;
        match row.kind {
            ItemKind::Submenu(layer) => Some((owner, layer)),
            _ => None,
        }
    }

    fn menu_route(&self, tree: &UiTree, route: NodeId) -> Option<(NodeId, NodeId)> {
        self.dropdown_layer(route)
            .map(|layer| (route, layer))
            .or_else(|| {
                self.menu_popup(tree, tree.parent(route)?)
                    .filter(|&(_, layer)| layer == route)
            })
            .or_else(|| {
                let (owner, address, _) = self.menu_row(tree, route)?;
                Some((owner, address.layer))
            })
    }
}

impl Menu {
    fn mount_level(
        &mut self,
        tree: &mut UiTree,
        targets: &mut HashMap<NodeId, Target>,
        owner: NodeId,
        layer: NodeId,
        items: Vec<MenuItem>,
    ) -> Result<(), TreeError> {
        let listbox = self.listbox && layer == self.layer;
        let size = items
            .iter()
            .filter(|item| !matches!(item.kind, ItemKind::Separator))
            .count();
        tree.node_mut(layer)
            .and_then(|mut node| {
                node.set_semantics(Some(
                    SemanticsNode::new(if listbox { R::ListBox } else { R::Menu }).with(|node| {
                        node.size_of_set = Some(size);
                    }),
                ))
            })
            .unwrap_or_default();
        let mut rows = Vec::with_capacity(items.len());
        let mut order = Vec::with_capacity(size);
        let mut position = 0;
        for MenuItem {
            label,
            kind,
            disabled,
        } in items
        {
            let separator = matches!(kind, ItemKind::Separator);
            let role = match kind {
                ItemKind::Option if listbox => R::Option,
                ItemKind::Checkable(_) => R::MenuItemCheckBox,
                ItemKind::Separator => R::Separator,
                _ => R::MenuItem,
            };
            let enabled = !disabled && !separator;
            let node = spawn(
                tree,
                Some(layer),
                if separator {
                    NodeKind::Box
                } else {
                    NodeKind::Text(label.clone())
                },
                NodeStyle::default().with(|style| {
                    style.focusable = enabled;
                    style.flex_shrink = 0.0;
                    if separator {
                        style.height = Length::Px(1.0);
                    }
                }),
            )?;
            let kind = match kind {
                ItemKind::Option => ItemKind::Option,
                ItemKind::Separator => {
                    tree.set_capture_rules(
                        node,
                        &[CaptureRule {
                            events: CaptureIntercept::POINTER,
                            action: None,
                            stop: true,
                        }],
                    );
                    ItemKind::Separator
                }
                ItemKind::Checkable(checked) => {
                    tree.set_pseudo_state(node, PseudoState::CHECKED, checked);
                    ItemKind::Checkable(())
                }
                ItemKind::Submenu(items) => {
                    let child = spawn_popup(tree, node)?;
                    self.mount_level(tree, targets, owner, child, items)?;
                    ItemKind::Submenu(child)
                }
            };
            if enabled {
                tree.set_control_activation(node, true);
                tree.node_mut(node)?.set_cursor(Some(CursorIcon::Pointer))?;
                order.push(node);
            }
            if !separator {
                position += 1;
                targets.insert(node, Target::Option(owner, rows.len()));
            }
            let semantics = SemanticsNode::new(role).with(|sem| {
                sem.flags.set(F::DISABLED, disabled);
                sem.actions.set(A::ACTIVATE, enabled);
                if !separator {
                    sem.label = Some(label.clone());
                    sem.position_in_set = Some(position);
                    sem.size_of_set = Some(size);
                }
                if let ItemKind::Submenu(child) = kind {
                    sem.has_popup = Some(HasPopup::Menu);
                    sem.controls.push(child);
                    sem.actions
                        .set(A::EXPAND, enabled && self.can_open(tree, child));
                }
            });
            tree.node_mut(node)?.set_semantics(Some(semantics))?;
            rows.push(Row { node, label, kind });
        }
        roving(tree, layer, &order, order.first().copied());
        self.levels.insert(
            layer,
            Level {
                rows,
                ..Level::default()
            },
        );
        Ok(())
    }

    fn show(&self, tree: &mut UiTree, id: NodeId) {
        let text = self
            .selected
            .and_then(|item| self.row(item))
            .map(|row| row.label.clone())
            .unwrap_or_default();
        let _ = tree
            .node_mut(self.label)
            .and_then(|mut node| node.set_text(text.clone()));
        let mut sem = tree.authored_semantics(id).cloned().unwrap_or_default();
        sem.role = if self.listbox { R::ComboBox } else { R::Button };
        sem.has_popup = Some(if self.listbox {
            HasPopup::ListBox
        } else {
            HasPopup::Menu
        });
        if !sem.controls.contains(&self.layer) {
            sem.controls.push(self.layer);
        }
        sem.value = Some(text);
        let open = tree.layers().contains(self.layer);
        let can_open = self.can_open(tree, self.layer);
        sem.actions.set(A::ACTIVATE, open || can_open);
        sem.actions.set(A::EXPAND, !open && can_open);
        sem.actions.set(A::COLLAPSE, open);
        tree.node_mut(id)
            .and_then(|mut node| node.set_semantics(Some(sem)))
            .unwrap_or_default();
    }

    pub(super) fn set_value(&mut self, tree: &mut UiTree, id: NodeId, value: &UiValue) -> bool {
        let selected = if let Some(label) = value.as_str() {
            let Some(choice) = self.find_choice(tree, self.layer, label) else {
                return false;
            };
            Some(choice)
        } else if value == &UiValue::Null {
            None
        } else {
            return false;
        };
        self.select(tree, id, selected);
        self.sync_popup_semantics(tree, id, self.layer);
        true
    }

    fn row(&self, address: ItemAddress) -> Option<&Row> {
        self.levels.get(&address.layer)?.rows.get(address.index)
    }

    fn find_choice(&self, tree: &UiTree, layer: NodeId, label: &str) -> Option<ItemAddress> {
        self.levels
            .get(&layer)?
            .rows
            .iter()
            .enumerate()
            .find_map(|(index, row)| match row.kind {
                ItemKind::Option if row.label == label && tree.parent(row.node) == Some(layer) => {
                    Some(ItemAddress { layer, index })
                }
                ItemKind::Submenu(child) => self.find_choice(tree, child, label),
                _ => None,
            })
    }

    fn select(&mut self, tree: &mut UiTree, owner: NodeId, selected: Option<ItemAddress>) -> bool {
        let previous = std::mem::replace(&mut self.selected, selected);
        if previous != selected {
            for (item, enabled) in [(previous, false), (selected, true)] {
                if let Some(row) = item.and_then(|item| self.row(item)) {
                    tree.set_pseudo_state(row.node, PseudoState::SELECTED, enabled);
                }
            }
        }
        self.show(tree, owner);
        previous != selected
    }

    fn selected_at(&self, tree: &UiTree, layer: NodeId) -> Option<NodeId> {
        let row = self.row(self.selected?)?;
        successors(Some(row.node), |&id| tree.parent(id)).find(|&id| tree.parent(id) == Some(layer))
    }

    fn can_open(&self, tree: &UiTree, layer: NodeId) -> bool {
        self.levels
            .get(&layer)
            .is_some_and(|level| level.rows.iter().any(|row| row.available(tree, layer)))
    }

    fn open_level(
        &mut self,
        tree: &mut UiTree,
        root: NodeId,
        layer: NodeId,
        initial: Option<NodeId>,
        source: ChangeSource,
        seat: SeatId,
    ) -> bool {
        if tree.layers().contains(layer) {
            return false;
        }
        let Some(anchor) = tree.parent(layer) else {
            return false;
        };
        let Some(bounds) = tree.visual_bounds(anchor) else {
            return false;
        };
        let viewport = tree.bounds(root).unwrap_or_default();
        if viewport.width <= 0.0 || viewport.height <= 0.0 || bounds.width <= 0.0 {
            return false;
        }
        let Some(level) = self.levels.get(&layer) else {
            return false;
        };
        let mut eligible = level.rows.iter().filter(|row| row.available(tree, layer));
        let target = initial
            .and_then(|id| eligible.clone().find(|row| row.node == id))
            .or_else(|| eligible.next());
        let Some(target) = target.map(|row| row.node) else {
            return false;
        };
        let Some(previous) = tree.style(layer) else {
            return false;
        };
        let mut style = previous.clone();
        style.display = Display::Flex;
        style.width = Length::Px(bounds.width);
        style.height = Length::Auto;
        let _ = tree
            .node_mut(layer)
            .and_then(|mut node| node.set_style(style));
        for row in &level.rows {
            if !matches!(row.kind, ItemKind::Separator) {
                let _ = tree.node_mut(row.node).and_then(|mut node| {
                    node.edit_style(|style| style.height = Length::Px(bounds.height.max(1.0)))
                });
            }
        }
        let parent = (layer != self.layer).then(|| tree.parent(anchor)).flatten();
        if let Some(parent) = parent {
            close_child_popup(tree, root, parent, source, seat);
        }
        let _ = tree.set_focus_for_seat(root, seat, anchor);
        let side = match (parent.is_some(), tree.root_direction()) {
            (false, _) => PlacementSide::Below,
            (true, Direction::Rtl) => PlacementSide::Left,
            (true, _) => PlacementSide::Right,
        };
        let popup = Layer::new(layer, LayerKind::Menu).with(|popup| {
            popup.anchor = Some(anchor);
            popup.parent_layer = parent;
            popup.placement = Some(Placement {
                side,
                ..Placement::default()
            });
            popup.initial_focus = Some(target);
            popup.dismiss_on_escape = true;
            popup.dismiss_on_backdrop = true;
            popup.dismiss_on_blur = true;
            popup.block_shortcuts = true;
            popup.hide_on_close = true;
        });
        if tree.open_layer(root, popup).is_err() {
            let _ = tree
                .node_mut(layer)
                .and_then(|mut node| node.set_style(previous));
            return false;
        }
        let _ = tree.set_focus_for_seat(root, seat, target);
        if let Some(level) = self.levels.get_mut(&layer) {
            level.reveal_after_layout = Some(seat);
            level.hover_opened = false;
        }
        control_cue(tree, anchor, CueTrigger::Open, source, seat);
        true
    }

    fn activate_item(
        &mut self,
        tree: &mut UiTree,
        root: NodeId,
        owner: NodeId,
        address: ItemAddress,
        source: ChangeSource,
        seat: SeatId,
    ) -> bool {
        let Some(row) = self.row(address) else {
            return false;
        };
        match row.kind {
            ItemKind::Option => {
                let value = UiValue::from(row.label.as_str());
                let changed = self.select(tree, owner, Some(address));
                close_popup(tree, self.layer, source, seat);
                emit(
                    tree,
                    owner,
                    self.path,
                    EditMode::Absolute(value),
                    EditPhase::Commit,
                    source,
                );
                if changed {
                    control_cue(tree, owner, CueTrigger::ValueChange, source, seat);
                }
                true
            }
            ItemKind::Checkable(_) => {
                let node = row.node;
                close_child_popup(tree, root, address.layer, source, seat);
                if tree.focused_for_seat(seat) != Some(node) {
                    let _ = tree.set_focus_for_seat(root, seat, node);
                }
                let checked = tree.pseudo_state(node).contains(PseudoState::CHECKED);
                tree.set_pseudo_state(node, PseudoState::CHECKED, !checked);
                control_cue(tree, node, CueTrigger::ValueChange, source, seat);
                true
            }
            ItemKind::Submenu(layer) if tree.layers().contains(layer) => {
                if is_pointer_source(source)
                    && self
                        .levels
                        .get_mut(&layer)
                        .is_some_and(|level| std::mem::take(&mut level.hover_opened))
                {
                    return true;
                }
                close_popup(tree, layer, source, seat)
            }
            ItemKind::Submenu(layer) => self.open_level(tree, root, layer, None, source, seat),
            ItemKind::Separator => false,
        }
    }

    fn key(
        &mut self,
        tree: &mut UiTree,
        root: NodeId,
        layer: NodeId,
        stroke: &KeyStroke,
        current: Option<usize>,
        seat: SeatId,
    ) -> bool {
        use KeyCode::{Arrow, Character, End, Home, PageDown, PageUp};
        use NavDirection::{Down, Left, Right, Up};
        let opened = tree.layers().contains(layer);
        let source = tree.active_input_device_for_seat(seat).source();
        let rtl = tree.root_direction() == Direction::Rtl;
        if !opened && layer != self.layer {
            return false;
        }
        match stroke.key {
            Arrow(Up) if opened && stroke.modifiers.alt => {
                return close_popup(tree, self.layer, source, seat);
            }
            Arrow(Left | Right) if opened => {
                if (stroke.key == Arrow(Left)) != rtl {
                    return layer != self.layer && close_popup(tree, layer, source, seat);
                }
                let submenu =
                    current.and_then(|index| match self.row(ItemAddress { layer, index })?.kind {
                        ItemKind::Submenu(layer) => Some(layer),
                        _ => None,
                    });
                return submenu.is_some_and(|submenu| {
                    self.open_level(tree, root, submenu, None, source, seat)
                });
            }
            Arrow(Down) if !opened && stroke.modifiers.alt => {
                let initial = self.selected_at(tree, layer);
                return self.open_level(tree, root, layer, initial, source, seat);
            }
            _ => {}
        }
        let Some(level) = self.levels.get_mut(&layer) else {
            return false;
        };
        let eligible = |row: &Row| {
            row.available(tree, layer)
                && (!opened || tree.can_interact_for_seat(root, seat, row.node, Interaction::Focus))
        };
        let rows = &level.rows;
        let next = match &stroke.key {
            Arrow(direction @ (Up | Down)) => level.step(current, *direction == Up, eligible),
            Home => rows.iter().find(|row| eligible(row)),
            End => rows.iter().rfind(|row| eligible(row)),
            PageUp | PageDown => level.page(tree, layer, current, stroke.key == PageUp, eligible),
            Character(query) => {
                let candidates = rows
                    .iter()
                    .enumerate()
                    .filter(|(_, row)| eligible(row))
                    .map(|(index, row)| (index, row.label.as_str()));
                level
                    .typeahead
                    .find(query, tree.input_time(), current, candidates)
                    .and_then(|index| rows.get(index))
            }
            _ => None,
        };
        let Some(next) = next.map(|row| row.node) else {
            return false;
        };
        if opened {
            tree.navigate_focus_for_seat(root, seat, next)
        } else {
            self.open_level(tree, root, layer, Some(next), source, seat)
        }
    }

    fn sync_popup_semantics(&mut self, tree: &mut UiTree, anchor: NodeId, layer: NodeId) {
        let open = tree.layers().contains(layer);
        if !open && let Some(level) = self.levels.get_mut(&layer) {
            level.typeahead = Typeahead::default();
            level.reveal_after_layout = None;
        }
        let active = tree.focused().filter(|&focused| {
            open && tree.parent(focused) == Some(layer)
                && tree
                    .authored_semantics(focused)
                    .is_some_and(|sem| sem.actions.contains(A::ACTIVATE))
                && !tree
                    .semantic_flags(focused)
                    .intersects(F::HIDDEN | F::DISABLED)
        });
        let trigger_active = active.filter(|_| self.listbox && layer == self.layer);
        let expandable = !open && self.can_open(tree, layer);
        if let Some(sem) = tree.authored_semantics(anchor)
            && (sem.active_descendant != trigger_active
                || sem.flags.contains(F::EXPANDED) != open
                || sem.actions.contains(A::EXPAND) != expandable)
        {
            let mut sem = sem.clone();
            sem.active_descendant = trigger_active;
            sem.flags.set(F::EXPANDED, open);
            sem.actions.set(A::EXPAND, expandable);
            sem.actions.set(A::COLLAPSE, open);
            tree.node_mut(anchor)
                .and_then(|mut node| node.set_semantics(Some(sem)))
                .unwrap_or_default();
        }
        if let Some(sem) = tree.authored_semantics(layer)
            && sem.active_descendant != active
        {
            let mut sem = sem.clone();
            sem.active_descendant = active;
            tree.node_mut(layer)
                .and_then(|mut node| node.set_semantics(Some(sem)))
                .unwrap_or_default();
        }
    }
}

impl Row {
    fn available(&self, tree: &UiTree, parent: NodeId) -> bool {
        tree.parent(self.node) == Some(parent)
            && !matches!(self.kind, ItemKind::Separator)
            && tree
                .style(self.node)
                .is_some_and(|style| style.focusable && style.display != Display::None)
            && !tree
                .pseudo_state(self.node)
                .intersects(PseudoState::DISABLED | PseudoState::EXITING)
            && !tree
                .authored_semantics(self.node)
                .is_some_and(|sem| sem.flags.contains(F::HIDDEN))
    }
}

impl Level {
    fn step(
        &self,
        current: Option<usize>,
        backwards: bool,
        eligible: impl Fn(&Row) -> bool,
    ) -> Option<&Row> {
        if backwards {
            let before = current.unwrap_or(self.rows.len());
            self.rows[..before]
                .iter()
                .rev()
                .chain(self.rows[before..].iter().rev())
                .find(|row| eligible(row))
        } else {
            let after = current.map_or(0, |index| index + 1);
            self.rows[after..]
                .iter()
                .chain(&self.rows[..after])
                .find(|row| eligible(row))
        }
    }

    fn page(
        &self,
        tree: &UiTree,
        layer: NodeId,
        current: Option<usize>,
        backwards: bool,
        eligible: impl Fn(&Row) -> bool,
    ) -> Option<&Row> {
        let page = tree.bounds(layer).map_or(0.0, |bounds| bounds.height);
        let Some(index) = current else {
            return self.step(None, backwards, eligible);
        };
        let origin = tree
            .bounds(self.rows[index].node)
            .map_or(0.0, |bounds| bounds.y);
        let crossed_page = |row: &Row| {
            tree.bounds(row.node)
                .is_some_and(|bounds| (bounds.y - origin).abs() >= page)
        };
        let mut fallback = None;
        let mut reached = |&candidate: &usize| {
            let row = &self.rows[candidate];
            if !eligible(row) {
                return false;
            }
            fallback = Some(candidate);
            crossed_page(row)
        };
        if backwards {
            (0..index).rev().find(&mut reached)
        } else {
            (index + 1..self.rows.len()).find(&mut reached)
        }
        .or(fallback)
        .and_then(|index| self.rows.get(index))
    }
}

fn spawn_popup(tree: &mut UiTree, anchor: NodeId) -> Result<NodeId, TreeError> {
    let layer = spawn(
        tree,
        Some(anchor),
        NodeKind::Box,
        column().with(|style| {
            style.display = Display::None;
            (style.overflow_x, style.overflow_y) = (Overflow::Scroll, Overflow::Scroll);
        }),
    )?;
    tree.set_control_keys(
        layer,
        ControlKeys::VERTICAL
            | ControlKeys::HORIZONTAL
            | ControlKeys::EDGES
            | ControlKeys::PAGE
            | ControlKeys::TYPEAHEAD
            | ControlKeys::ALT_UP,
    );
    Ok(layer)
}

fn close_popup(tree: &mut UiTree, layer: NodeId, source: ChangeSource, seat: SeatId) -> bool {
    if !tree.close_layer(layer) {
        return false;
    }
    if let Some(anchor) = tree.parent(layer) {
        control_cue(tree, anchor, CueTrigger::Close, source, seat);
    }
    true
}

fn is_pointer_source(source: ChangeSource) -> bool {
    matches!(
        source,
        ChangeSource::Mouse | ChangeSource::Touch | ChangeSource::Pen | ChangeSource::Ray3D
    )
}

fn close_child_popup(
    tree: &mut UiTree,
    root: NodeId,
    parent: NodeId,
    source: ChangeSource,
    seat: SeatId,
) {
    let child = tree
        .layers()
        .paint_order_in(root)
        .find(|layer| layer.parent_layer == Some(parent));
    if let Some(child) = child {
        close_popup(tree, child.root, source, seat);
    }
}
