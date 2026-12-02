use std::{collections::HashMap, iter::successors};

use fret_core::behaviors::{
    Interaction, Layer, LayerKind, Placement, PlacementSide, PlacementSize, PlacementTarget,
};
use fret_core::input::{
    CaptureIntercept, CaptureRule, ControlKeys, CursorIcon, HitFilter, KeyCode, KeyStroke,
};
use fret_core::layout::{Direction, Display, Length, Overflow};
use fret_core::semantics::{
    HasPopup, SemanticsActions as A, SemanticsFlags as F, SemanticsNode, SemanticsRole as R,
};
use fret_core::{
    ActionId, ChangeSource, CueTrigger, EditMode, EditPhase, EventKind, NavDirection, NodeId,
    NodeKind, NodeStyle, PathId, PseudoState, SeatId, TreeError, UiTree, UiValue,
};
use fret_data::{DataStore, patch::MountedBlueprint};
use smol_str::SmolStr;

use super::{
    Control, Target, Typeahead, Widgets, authored::Attachment, column, controls::control_cue, emit,
    roving, spawn, text_child,
};

#[derive(Debug)]
pub struct Dropdown {
    pub items: Vec<MenuItem>,
    /// The stable key of the initially selected option.
    pub selected: Option<SmolStr>,
    /// Receives the stable key of an activated option, including options in submenus.
    pub path: Option<PathId>,
}

/// Authored content for one row of a dropdown or submenu.
#[derive(Debug)]
pub struct MenuItem {
    pub key: SmolStr,
    pub path: Option<PathId>,
    pub action: Option<ActionId>,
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
        let label = label.into();
        Self {
            key: label.clone(),
            label,
            path: None,
            action: None,
            kind,
            disabled: false,
        }
    }
}

#[derive(Debug)]
pub(super) struct Menu {
    trigger: NodeId,
    label: Option<NodeId>,
    layer: NodeId,
    levels: HashMap<NodeId, Level>,
    selected: Option<ItemAddress>,
    path: Option<PathId>,
    group: Option<SmolStr>,
    listbox: bool,
    authored: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct ItemAddress {
    layer: NodeId,
    index: usize,
}

#[derive(Debug, Default)]
struct Level {
    rows: Vec<Row>,
    placement_size: PlacementSize,
    typeahead: Typeahead,
    reveal_after_layout: Option<SeatId>,
    hover_opened: bool,
}

#[derive(Debug)]
struct Row {
    node: NodeId,
    key: SmolStr,
    label: SmolStr,
    path: Option<PathId>,
    action: Option<ActionId>,
    kind: ItemKind<NodeId, ()>,
}

struct AuthoredMenu<'a> {
    owner: NodeId,
    store: &'a DataStore,
    mount: &'a MountedBlueprint,
    parts: HashMap<NodeId, &'a str>,
}

impl AuthoredMenu<'_> {
    fn attach_level(
        &self,
        widgets: &mut Widgets,
        tree: &mut UiTree,
        popup: NodeId,
        listbox: bool,
    ) -> Level {
        let mut children = Vec::new();
        let mut pending: Vec<_> = tree
            .children(popup)
            .iter()
            .rev()
            .map(|&id| (id, false))
            .collect();
        while let Some((node, scrolled)) = pending.pop() {
            let part = if scrolled {
                self.mount.part(node)
            } else {
                self.parts.get(&node).copied()
            };
            match part {
                Some(part @ ("option" | "check" | "separator" | "submenu")) => {
                    children.push((node, part));
                }
                Some("popup") => {}
                Some("options-scroll") if listbox && self.mount.tag(node) == Some("scroll_bar") => {
                    // The scrollbar owns its chrome. Its viewport holds the dropdown's rows.
                    if let Some(viewport) = tree.children(node).iter().copied().find(|&child| {
                        self.mount.tag(child) == Some("scroll_view")
                            && self.mount.part(child) == Some("viewport")
                    }) {
                        pending.extend(tree.children(viewport).iter().rev().map(|&id| (id, true)));
                    }
                }
                _ if listbox && self.mount.tag(node) == Some("box") => {
                    pending.extend(tree.children(node).iter().rev().map(|&id| (id, scrolled)));
                }
                _ => {}
            }
        }
        let size = children
            .iter()
            .filter(|(_, part)| *part != "separator")
            .count();
        let mut rows = Vec::new();
        let mut order = Vec::new();
        for (node, part) in children {
            let prop = |name| self.mount.active_prop(self.store, node, name);
            let mut semantics = tree.authored_semantics(node).cloned().unwrap_or_default();
            let label = prop("aria-label")
                .or_else(|| prop("label"))
                .or_else(|| {
                    prop("value").filter(|_| matches!(tree.kind(node), Some(NodeKind::Text(_))))
                })
                .and_then(|value| value.as_str().map(SmolStr::new))
                .or_else(|| semantics.label.clone())
                .unwrap_or_default();
            let key = prop("item-key")
                .or_else(|| prop("value"))
                .and_then(|value| value.as_str().map(SmolStr::new))
                .or_else(|| tree.key(node).map(SmolStr::new))
                .unwrap_or_else(|| label.clone());
            let (kind, role) = match part {
                "separator" => (ItemKind::Separator, R::Separator),
                "check" => (ItemKind::Checkable(()), R::MenuItemCheckBox),
                "submenu" => {
                    let Some(child) = tree
                        .children(node)
                        .iter()
                        .copied()
                        .find(|id| self.parts.get(id) == Some(&"popup"))
                    else {
                        continue;
                    };
                    if !tree.layers().is_layer_root(child) {
                        let _ = tree.park_layer(child);
                    }
                    tree.set_control_keys(child, popup_keys());
                    semantics.has_popup = Some(HasPopup::Menu);
                    if !semantics.controls.contains(&child) {
                        semantics.controls.push(child);
                    }
                    (ItemKind::Submenu(child), R::MenuItem)
                }
                _ if listbox => (ItemKind::Option, R::Option),
                _ => (ItemKind::Option, R::MenuItem),
            };
            semantics.role = role;
            if !matches!(kind, ItemKind::Separator) {
                if !label.is_empty() {
                    semantics.label = Some(label.clone());
                }
                semantics.actions.insert(A::ACTIVATE);
                semantics.position_in_set = Some(order.len() + 1);
                semantics.size_of_set = Some(size);
                super::authored::attach_focusable(tree, node, popup_keys());
                widgets
                    .targets
                    .insert(node, Target::Option(self.owner, rows.len()));
                order.push(node);
            }
            let _ = tree
                .node_mut(node)
                .and_then(|mut node| node.set_semantics(Some(semantics)));
            let path = if matches!(kind, ItemKind::Checkable(())) {
                let path = self
                    .mount
                    .write_binding(node, "checked")
                    .map(|binding| binding.path);
                widgets.track_value(node, path);
                if let Some(checked) = prop("checked") {
                    tree.set_pseudo_state(
                        node,
                        PseudoState::CHECKED,
                        checked == UiValue::Bool(true),
                    );
                    tree.set_pseudo_state(
                        node,
                        PseudoState::INDETERMINATE,
                        checked == UiValue::Null,
                    );
                }
                path
            } else {
                self.mount
                    .write_binding(node, "value")
                    .map(|binding| binding.path)
            };
            rows.push(Row {
                node,
                key,
                label,
                path,
                action: None,
                kind,
            });
        }
        roving(tree, popup, &order, order.first().copied());
        let mut semantics = tree.authored_semantics(popup).cloned().unwrap_or_default();
        semantics.role = if listbox { R::ListBox } else { R::Menu };
        semantics.size_of_set = Some(size);
        let _ = tree
            .node_mut(popup)
            .and_then(|mut node| node.set_semantics(Some(semantics)));
        Level {
            rows,
            placement_size: self
                .mount
                .active_prop(self.store, popup, "placement-size")
                .as_ref()
                .and_then(UiValue::as_str)
                .map_or_else(PlacementSize::empty, PlacementSize::from_names),
            ..Level::default()
        }
    }
}

impl Widgets {
    /// Routes authored menu selections in this subtree to their handlers without changing the menu.
    /// The handler can approve the selection and close the layer through command execution.
    pub fn defer_menu_selection_in(&mut self, scope: Option<NodeId>) {
        self.deferred_menu_scope = scope;
    }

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
        tree.set_control_keys(id, trigger_keys());
        let layer = spawn_popup(tree, id)?;
        let mut menu = Menu {
            trigger: id,
            label: Some(label),
            layer,
            levels: HashMap::new(),
            selected: None,
            path: config.path,
            group: None,
            listbox: config
                .items
                .iter()
                .all(|item| matches!(item.kind, ItemKind::Option)),
            authored: false,
        };
        menu.mount_level(tree, &mut self.targets, id, layer, config.items)?;
        for row in menu.levels.values().flat_map(|level| &level.rows) {
            if matches!(row.kind, ItemKind::Checkable(())) {
                self.track_value(row.node, row.path);
            }
        }
        let selected = config
            .selected
            .as_deref()
            .and_then(|key| menu.find_choice(tree, layer, key));
        menu.select(tree, id, selected);
        Ok(menu)
    }

    pub(super) fn attach_menu(
        &mut self,
        tree: &mut UiTree,
        store: &DataStore,
        mount: &MountedBlueprint,
        owner: NodeId,
        anatomy: &Attachment,
    ) -> Option<Menu> {
        let trigger = anatomy.part("trigger").unwrap_or(owner);
        let layer = anatomy.part("popup")?;
        let listbox = mount.tag(owner) == Some("dropdown");
        let label = anatomy
            .part("label")
            .or_else(|| {
                tree.children(trigger)
                    .iter()
                    .copied()
                    .find(|&node| listbox && mount.part(node) == Some("label"))
            })
            .or_else(|| matches!(tree.kind(trigger), Some(NodeKind::Text(_))).then_some(trigger));
        super::authored::attach_focusable(tree, trigger, trigger_keys());
        tree.set_control_keys(layer, popup_keys());
        let _ = tree
            .node_mut(trigger)
            .and_then(|mut node| node.set_cursor(Some(CursorIcon::Pointer)));
        if !tree.layers().is_layer_root(layer) {
            let _ = tree.park_layer(layer);
        }
        if trigger != owner {
            self.targets.insert(trigger, Target::MenuTrigger(owner));
        }
        let mut menu = Menu {
            trigger,
            label,
            layer,
            levels: HashMap::new(),
            selected: None,
            path: mount
                .write_binding(owner, "value")
                .map(|binding| binding.path),
            group: mount
                .active_prop(store, owner, "menu-group")
                .as_ref()
                .and_then(UiValue::as_str)
                .filter(|group| !group.is_empty())
                .map(SmolStr::new),
            listbox,
            authored: true,
        };
        let menu_parts = AuthoredMenu {
            owner,
            store,
            mount,
            parts: anatomy
                .parts
                .iter()
                .map(|(name, node)| (*node, name.as_str()))
                .collect(),
        };
        let mut pending = vec![layer];
        while let Some(popup) = pending.pop() {
            let level = menu_parts.attach_level(self, tree, popup, listbox && popup == layer);
            pending.extend(level.rows.iter().filter_map(|row| match row.kind {
                ItemKind::Submenu(child) => Some(child),
                _ => None,
            }));
            menu.levels.insert(popup, level);
        }
        menu.sync_submenu_actions(tree);
        menu.show(tree, trigger);
        Some(menu)
    }

    pub fn dropdown_parts(&self, id: NodeId) -> Option<(NodeId, NodeId, Option<NodeId>)> {
        let Control::Menu(menu) = self.controls.get(&id)? else {
            return None;
        };
        Some((menu.trigger, menu.layer, menu.label))
    }

    pub fn dropdown_layer(&self, id: NodeId) -> Option<NodeId> {
        self.dropdown_parts(id).map(|(_, layer, _)| layer)
    }

    /// Sets the group of top-level menus that switch on pointer hover on the same surface.
    pub fn set_menu_bar_group(&mut self, id: NodeId, group: Option<&str>) -> bool {
        let Some(Control::Menu(menu)) = self.controls.get_mut(&id) else {
            return false;
        };
        menu.group = group.filter(|group| !group.is_empty()).map(SmolStr::new);
        true
    }

    pub(super) fn activate_menu_trigger(
        &mut self,
        tree: &mut UiTree,
        root: NodeId,
        owner: NodeId,
        source: ChangeSource,
        seat: SeatId,
    ) -> bool {
        let Some(Control::Menu(menu)) = self.controls.get(&owner) else {
            return false;
        };
        self.set_menu_expanded(
            tree,
            root,
            owner,
            !menu.is_open(tree, menu.layer),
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
        if self.deferred_menu_scope.is_some_and(|scope| {
            successors(Some(owner), |&node| tree.parent(node)).any(|node| node == scope)
        }) && let Some(Control::Menu(menu)) = self.controls.get(&owner)
            && menu.authored
            && !menu.listbox
        {
            let event = match row.kind {
                ItemKind::Option => Some("select"),
                ItemKind::Checkable(_) => Some("change"),
                _ => None,
            };
            if let Some(event) = event {
                return tree.with_input_origin(root, seat, |tree| {
                    tree.trigger_for_seat(item, &EventKind::named(event), source, seat)
                });
            }
        }
        let Some(Control::Menu(menu)) = self.controls.get_mut(&owner) else {
            return false;
        };
        tree.with_input_origin(root, seat, |tree| {
            menu.activate_item(tree, root, owner, address, source, seat)
        })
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
        let Some(Control::Menu(menu)) = self.controls.get_mut(&owner) else {
            return false;
        };
        let changed = if expanded {
            let initial = menu.selected_at(tree, layer);
            menu.open_level(tree, root, layer, initial, source, seat)
        } else {
            menu.close_level(tree, layer, source, seat)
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
        let Some((owner, address, row)) =
            routed_targets(tree, target).find_map(|id| self.menu_row(tree, id))
        else {
            return;
        };
        let node = row.node;
        if tree.layer_surface(address.layer) != Some(root)
            || !row.available(tree, address.layer)
            || !tree.can_interact_for_seat(root, seat, node, Interaction::Pointer)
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
        if tree.focused_for_seat(seat) != Some(node) {
            let _ = tree.set_focus_for_seat(root, seat, node);
        }
    }

    pub(super) fn menu_bar_hover(
        &mut self,
        tree: &mut UiTree,
        root: NodeId,
        point: [f32; 2],
        filter: Option<&HitFilter<'_>>,
        source: ChangeSource,
        seat: SeatId,
    ) {
        if !tree.window_has_focus(root) {
            return;
        }
        let Some(top) = tree
            .layers()
            .top_overlay(root)
            .filter(|l| l.kind == LayerKind::Menu)
        else {
            return;
        };
        let Some((active_owner, _)) = top
            .anchor
            .and_then(|anchor| self.menu_popup(tree, anchor))
            .filter(|&(_, popup)| popup == top.root)
        else {
            return;
        };
        let Some(Control::Menu(active)) = self.controls.get(&active_owner) else {
            return;
        };
        let Some(group) = active.group.as_ref() else {
            return;
        };
        let Some(hit) = tree.menu_bar_hit_test(root, top.root, point, filter) else {
            return;
        };
        let Some((owner, next)) = routed_targets(tree, hit).find_map(|trigger| {
            let (owner, _) = self.menu_popup(tree, trigger)?;
            let Control::Menu(menu) = self.controls.get(&owner)? else {
                return None;
            };
            (menu.trigger == trigger).then_some((owner, menu))
        }) else {
            return;
        };
        if owner == active_owner
            || next.group.as_ref() != Some(group)
            || tree.layers().contains(next.layer)
            || !tree.eligibility(next.trigger).is_focus_eligible()
            || tree
                .visual_bounds(next.trigger)
                .is_none_or(|bounds| bounds.width <= 0.0 || bounds.height <= 0.0)
            || tree
                .semantic_flags(next.trigger)
                .intersects(F::DISABLED | F::HIDDEN)
            || !next.can_open(tree, next.layer)
        {
            return;
        }
        let previous = active.layer;
        if close_popup(tree, previous, source, seat) {
            self.set_menu_expanded(tree, root, next.trigger, true, source, seat);
        }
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
                    .filter(|&id| routed_targets(tree, id).last() == Some(popup))?;
                Some((surface, focus))
            })
            .collect();
        for (surface, focus) in pending {
            let _ = tree.scroll_into_view(surface, focus);
        }
        let mut settled = false;
        while let Some((surface, target, source)) = tree.take_rested_submenu_hover() {
            self.menu_hover(tree, surface, target, source, SeatId::PRIMARY);
            tree.request_anim_frame(surface);
            settled = true;
        }
        if settled {
            self.sync_dropdown_semantics(tree);
        }
    }

    fn menu_row(&self, tree: &UiTree, node: NodeId) -> Option<(NodeId, ItemAddress, &Row)> {
        let &Target::Option(owner, index) = self.targets.get(&node)? else {
            return None;
        };
        let layer = routed_targets(tree, node).last()?;
        let address = ItemAddress { layer, index };
        let Control::Menu(menu) = self.controls.get(&owner)? else {
            return None;
        };
        let row = menu.row(address)?;
        (row.node == node).then_some((owner, address, row))
    }

    fn menu_popup(&self, tree: &UiTree, anchor: NodeId) -> Option<(NodeId, NodeId)> {
        let owner = match self.targets.get(&anchor) {
            Some(Target::MenuTrigger(owner)) => *owner,
            _ => anchor,
        };
        if let Some(layer) = self.dropdown_layer(owner) {
            return Some((owner, layer));
        }
        let (owner, _, row) = self.menu_row(tree, anchor)?;
        match row.kind {
            ItemKind::Submenu(layer) => Some((owner, layer)),
            _ => None,
        }
    }

    fn menu_route(&self, tree: &UiTree, route: NodeId) -> Option<(NodeId, NodeId)> {
        self.menu_popup(tree, route)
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
    pub(super) fn inherit_runtime(&mut self, tree: &mut UiTree, owner: NodeId, mut previous: Self) {
        let row = previous.selected.and_then(|item| previous.row(item));
        let next = row.and_then(|row| self.find_choice(tree, self.layer, &row.key));
        if let Some(row) = row {
            let replacement = next.and_then(|address| self.row(address));
            if replacement.is_none_or(|replacement| replacement.node != row.node) {
                tree.set_pseudo_state(row.node, PseudoState::SELECTED, false);
            }
        }
        for (&popup, level) in &mut self.levels {
            if let Some(prior) = previous.levels.remove(&popup) {
                level.typeahead = prior.typeahead;
                level.reveal_after_layout = prior.reveal_after_layout;
                level.hover_opened = prior.hover_opened;
            }
        }
        self.select(tree, owner, next);
    }

    pub(super) fn unregister_layers(&self, tree: &mut UiTree) {
        tree.unregister_layer(self.layer);
        for &layer in self.levels.keys().filter(|&&layer| layer != self.layer) {
            tree.unregister_layer(layer);
        }
    }

    fn sync_submenu_actions(&self, tree: &mut UiTree) {
        for row in self.levels.values().flat_map(|level| &level.rows) {
            if let ItemKind::Submenu(layer) = row.kind
                && let Some(mut semantics) = tree.authored_semantics(row.node).cloned()
            {
                let open = tree.layers().contains(layer);
                semantics
                    .actions
                    .set(A::EXPAND, !open && self.can_open(tree, layer));
                semantics.actions.set(A::COLLAPSE, open);
                let _ = tree
                    .node_mut(row.node)
                    .and_then(|mut target| target.set_semantics(Some(semantics)));
            }
        }
    }

    pub(super) fn set_path(&mut self, path: Option<PathId>) {
        self.path = path;
    }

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
            key,
            label,
            path,
            action,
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
                    style.focus_mode = enabled.into();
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
            rows.push(Row {
                node,
                key,
                label,
                path,
                action,
                kind,
            });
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

    fn show(&self, tree: &mut UiTree, _owner: NodeId) {
        let id = self.trigger;
        let text = self
            .selected
            .and_then(|item| self.row(item))
            .map(|row| row.label.clone());
        let mut sem = tree.authored_semantics(id).cloned().unwrap_or_default();
        if let Some(label) = self.label {
            let caption = text.clone().or_else(|| sem.placeholder.clone());
            let _ = tree
                .node_mut(label)
                .and_then(|mut node| node.set_text(caption.unwrap_or_default()));
        }
        sem.role = if self.listbox { R::ComboBox } else { R::Button };
        sem.has_popup = Some(if self.listbox {
            HasPopup::ListBox
        } else {
            HasPopup::Menu
        });
        if !sem.controls.contains(&self.layer) {
            sem.controls.push(self.layer);
        }
        sem.value = if self.listbox {
            text
        } else {
            Some(text.unwrap_or_default())
        };
        let open = self.is_open(tree, self.layer);
        let can_open = self.can_open(tree, self.layer);
        sem.actions.set(A::ACTIVATE, open || can_open);
        sem.actions.set(A::EXPAND, !open && can_open);
        sem.actions.set(A::COLLAPSE, open);
        tree.node_mut(id)
            .and_then(|mut node| node.set_semantics(Some(sem)))
            .unwrap_or_default();
    }

    pub(super) fn set_value(&mut self, tree: &mut UiTree, id: NodeId, value: &UiValue) -> bool {
        let layer = self.layer;
        let selected = match value {
            UiValue::Str(key) => match self.find_choice(tree, layer, key) {
                Some(choice) => Some(choice),
                // Keep the visual selection usable until the user commits a replacement.
                None if self.authored && self.listbox => {
                    self.levels.get(&layer).and_then(|level| {
                        level
                            .rows
                            .iter()
                            .position(|row| {
                                matches!(row.kind, ItemKind::Option) && row.available(tree, layer)
                            })
                            .map(|index| ItemAddress { layer, index })
                    })
                }
                None => return false,
            },
            UiValue::Null => None,
            _ => return false,
        };
        self.select(tree, id, selected);
        self.sync_popup_semantics(tree, self.trigger, self.layer);
        true
    }

    fn row(&self, address: ItemAddress) -> Option<&Row> {
        self.levels.get(&address.layer)?.rows.get(address.index)
    }

    fn find_choice(&self, tree: &UiTree, layer: NodeId, key: &str) -> Option<ItemAddress> {
        let eligible = |row: &Row| {
            if self.authored && self.listbox {
                row.available(tree, layer)
            } else {
                tree.parent(row.node) == Some(layer)
            }
        };
        self.levels
            .get(&layer)?
            .rows
            .iter()
            .enumerate()
            .find_map(|(index, row)| match row.kind {
                ItemKind::Option if row.key == key && eligible(row) => {
                    Some(ItemAddress { layer, index })
                }
                ItemKind::Submenu(child) => self.find_choice(tree, child, key),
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
        let selected = self.selected?;
        let row = self.row(selected)?;
        if selected.layer == layer {
            return Some(row.node);
        }
        successors(Some(row.node), |&id| tree.parent(id)).find(|&id| tree.parent(id) == Some(layer))
    }

    fn can_open(&self, tree: &UiTree, layer: NodeId) -> bool {
        self.levels
            .get(&layer)
            .is_some_and(|level| level.rows.iter().any(|row| row.available(tree, layer)))
    }

    fn is_open(&self, tree: &UiTree, layer: NodeId) -> bool {
        tree.layers().contains(layer)
            && !(self.listbox
                && layer == self.layer
                && tree.pseudo_state(layer).contains(PseudoState::EXITING))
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
        if self.is_open(tree, layer) {
            return false;
        }
        let Some(anchor) = (if layer == self.layer {
            Some(self.trigger)
        } else {
            tree.parent(layer)
        }) else {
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
        let reopening = tree.layers().contains(layer);
        let Some(previous) = tree.style(layer) else {
            return false;
        };
        if !self.authored {
            let _ = tree.node_mut(layer).and_then(|mut node| {
                node.edit_style(|style| {
                    style.display = Display::Flex;
                    style.width = Length::Px(bounds.width);
                    style.height = Length::Auto;
                })
            });
            for row in &level.rows {
                if !matches!(row.kind, ItemKind::Separator) {
                    let _ = tree.node_mut(row.node).and_then(|mut node| {
                        node.edit_style(|style| style.height = Length::Px(bounds.height.max(1.0)))
                    });
                }
            }
        }
        let parent = (layer != self.layer)
            .then(|| routed_targets(tree, anchor).last())
            .flatten();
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
            popup.safe_corridor = true;
            popup.placement_target = Some(PlacementTarget::Anchor(anchor));
            popup.placement_size = level.placement_size;
            popup.placement = Some(Placement {
                side,
                ..Placement::default()
            });
            popup.hide_when_detached = true;
            popup.initial_focus = Some(target);
            popup.dismiss_on_escape = true;
            popup.dismiss_on_backdrop = true;
            popup.dismiss_on_blur = true;
            popup.block_shortcuts = true;
            popup.hide_on_close = !self.authored;
        });
        if !reopening {
            tree.set_deferred_animation_origin(layer, source, seat);
        }
        if tree
            .with_cue_origin((source, seat), |tree| tree.open_layer(root, popup))
            .is_err()
        {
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

    fn close_level(
        &self,
        tree: &mut UiTree,
        layer: NodeId,
        source: ChangeSource,
        seat: SeatId,
    ) -> bool {
        if !self.is_open(tree, layer) {
            return false;
        }
        if self.listbox && layer == self.layer && tree.start_exit_for_seat(layer, source, seat) {
            tree.set_pseudo_state(layer, PseudoState::OPEN, false);
            if let Some(anchor) = tree.parent(layer) {
                control_cue(tree, anchor, CueTrigger::Close, source, seat);
            }
            return true;
        }
        close_popup(tree, layer, source, seat)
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
                let value = UiValue::Str(row.key.as_str().into());
                let (node, action, row_path) = (row.node, row.action, row.path);
                let path = row_path.or(self.path);
                if path.is_some()
                    && !tree.can_interact_for_seat(root, seat, node, Interaction::Edit)
                {
                    return false;
                }
                let changed = self.select(tree, owner, Some(address));
                self.close_level(tree, self.layer, source, seat);
                emit(
                    tree,
                    if row_path.is_some() { node } else { owner },
                    path,
                    EditMode::Absolute(value.clone()),
                    EditPhase::Commit,
                    source,
                );
                emit_item_action(tree, node, action, value, source, seat, "select");
                if changed {
                    control_cue(tree, owner, CueTrigger::ValueChange, source, seat);
                }
                true
            }
            ItemKind::Checkable(_) => {
                let node = row.node;
                if !tree.can_interact_for_seat(root, seat, node, Interaction::Edit) {
                    return false;
                }
                let (path, action) = (row.path, row.action);
                close_child_popup(tree, root, address.layer, source, seat);
                if tree.focused_for_seat(seat) != Some(node) {
                    let _ = tree.set_focus_for_seat(root, seat, node);
                }
                let checked = tree.pseudo_state(node).contains(PseudoState::CHECKED);
                tree.set_pseudo_state(node, PseudoState::CHECKED, !checked);
                tree.set_pseudo_state(node, PseudoState::INDETERMINATE, false);
                let value = UiValue::Bool(!checked);
                emit(
                    tree,
                    node,
                    path,
                    EditMode::Absolute(value.clone()),
                    EditPhase::Commit,
                    source,
                );
                emit_item_action(tree, node, action, value, source, seat, "change");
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
        let opened = self.is_open(tree, layer);
        let source = tree.active_input_device_for_seat(seat).source();
        let rtl = tree.root_direction() == Direction::Rtl;
        if !opened && layer != self.layer {
            return false;
        }
        match stroke.key {
            Arrow(Up) if opened && stroke.modifiers.alt => {
                return self.close_level(tree, self.layer, source, seat);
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
        let open = self.is_open(tree, layer);
        if !open && let Some(level) = self.levels.get_mut(&layer) {
            level.typeahead = Typeahead::default();
            level.reveal_after_layout = None;
        }
        let active = tree.focused().filter(|&focused| {
            open && routed_targets(tree, focused).last() == Some(layer)
                && tree.authored_semantics(focused).is_some_and(|sem| {
                    matches!(sem.role, R::Option | R::MenuItem | R::MenuItemCheckBox)
                        && sem.actions.contains(A::ACTIVATE)
                })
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
        !matches!(self.kind, ItemKind::Separator)
            && tree
                .style(self.node)
                .is_some_and(|style| style.focus_mode == fret_core::FocusMode::All)
            && routed_targets(tree, self.node)
                .take_while(|&node| node == parent || tree.eligibility(node).is_focus_eligible())
                .any(|node| node == parent)
    }
}

impl Widgets {
    pub(super) fn set_menu_item_value(
        &self,
        tree: &mut UiTree,
        node: NodeId,
        value: &UiValue,
    ) -> bool {
        let Some((_, _, row)) = self.menu_row(tree, node) else {
            return false;
        };
        if !matches!(row.kind, ItemKind::Checkable(())) {
            return false;
        }
        let checked = match *value {
            UiValue::Bool(checked) => checked,
            UiValue::Null => false,
            _ => return false,
        };
        tree.set_pseudo_state(node, PseudoState::CHECKED, checked);
        tree.set_pseudo_state(node, PseudoState::INDETERMINATE, *value == UiValue::Null);
        true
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
    tree.set_control_keys(layer, popup_keys());
    Ok(layer)
}

fn trigger_keys() -> ControlKeys {
    ControlKeys::KEYBOARD_ONLY
        | ControlKeys::VERTICAL
        | ControlKeys::ALT_DOWN
        | ControlKeys::TYPEAHEAD
}

fn popup_keys() -> ControlKeys {
    ControlKeys::VERTICAL
        | ControlKeys::HORIZONTAL
        | ControlKeys::EDGES
        | ControlKeys::PAGE
        | ControlKeys::TYPEAHEAD
        | ControlKeys::ALT_UP
}

fn emit_item_action(
    tree: &mut UiTree,
    node: NodeId,
    action: Option<ActionId>,
    value: UiValue,
    source: ChangeSource,
    seat: SeatId,
    authored_event: &str,
) {
    if let Some(action) = action {
        tree.emit_trigger(node, action, Some(value), source, seat);
    } else {
        let _ = tree.trigger_for_seat(node, &EventKind::named(authored_event), source, seat);
    }
}

fn routed_targets(tree: &UiTree, target: NodeId) -> impl Iterator<Item = NodeId> + '_ {
    successors(Some(target), |&node| {
        (!tree.layers().is_layer_root(node))
            .then(|| tree.parent(node))
            .flatten()
    })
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
