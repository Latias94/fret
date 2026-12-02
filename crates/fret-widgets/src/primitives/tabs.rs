use std::{
    collections::{HashMap, HashSet},
    iter::successors,
};

use fret_core::behaviors::{
    FocusDirection, FocusRecovery, FocusStep, Interaction, KeepLifecycle, RovingFocus, RowKey,
};
use fret_core::input::{ControlKeys, KeyCode, KeyStroke, NavDirection};
use fret_core::layout::{Direction, Display, FlexDirection, LayoutDirection};
use fret_core::semantics::{
    Orientation, SemanticsActions, SemanticsFlags, SemanticsNode, SemanticsRole,
};
use fret_core::{
    ActionId, ChangeSource, CueTrigger, EditMode, EditPhase, EventKind, NodeId, NodeKind,
    NodeStyle, PathId, PseudoState, SeatId, TreeError, UiTree, UiValue,
};
use smol_str::SmolStr;

use super::controls::control_cue;
use super::{Control, Target, Widgets, column, emit, focus_label, roving, set_display, spawn};

#[derive(Debug, Default)]
pub struct Tab {
    pub key: RowKey,
    pub label: SmolStr,
    pub lifecycle: KeepLifecycle,
    pub closable: bool,
}

/// Whether navigating to a tab also selects its panel.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum TabActivation {
    #[default]
    Automatic,
    Manual,
}

#[derive(Debug)]
pub struct Tabs {
    pub items: Vec<Tab>,
    pub selected: Option<RowKey>,
    pub path: Option<PathId>,
    pub orientation: Orientation,
    pub activation: TabActivation,
    pub on_close: Option<ActionId>,
}

impl Default for Tabs {
    fn default() -> Self {
        Self {
            items: Vec::new(),
            selected: None,
            path: None,
            orientation: Orientation::Horizontal,
            activation: TabActivation::Automatic,
            on_close: None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TabsParts {
    pub strip: NodeId,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TabParts {
    pub header: NodeId,
    pub panel: Option<NodeId>,
    pub close: Option<NodeId>,
}

#[derive(Debug)]
pub(super) struct AuthoredTab {
    pub(super) key: RowKey,
    pub(super) header: NodeId,
    pub(super) panel: Option<NodeId>,
    pub(super) close: Option<NodeId>,
    pub(super) closable: bool,
}

#[derive(Debug)]
struct TabPage {
    key: RowKey,
    parts: TabParts,
    lifecycle: KeepLifecycle,
    display: Display,
    closable: bool,
}

impl TabPage {
    fn show(&mut self, tree: &mut UiTree, root: NodeId, authored: bool) -> Result<(), TreeError> {
        if let Some(panel) = self.parts.panel.filter(|&id| tree.kind(id).is_some()) {
            if !authored {
                tree.append_child(root, panel)?;
            }
            if tree
                .style(panel)
                .is_some_and(|style| style.display != self.display)
            {
                set_display(tree, panel, self.display);
            }
        } else if !authored {
            self.parts.panel = Some(spawn_panel(tree, root, self.parts.header, self.display)?);
        }
        tree.set_pseudo_state(self.parts.header, PseudoState::SELECTED, true);
        Ok(())
    }

    fn init_header(&self, tree: &mut UiTree, orientation: Orientation) -> Result<(), TreeError> {
        let header = self.parts.header;
        tree.node_mut(header)?
            .edit_style(|style| style.focus_mode = fret_core::FocusMode::All)?;
        tree.set_control_activation(header, true);
        let mut keys = ControlKeys::EDGES
            | ControlKeys::PAGE
            | match orientation {
                Orientation::Vertical => ControlKeys::VERTICAL,
                Orientation::Horizontal => ControlKeys::HORIZONTAL,
            };
        keys.set(ControlKeys::DELETE, self.closable);
        tree.set_control_keys(header, keys);
        if let Some(close) = self.parts.close {
            tree.set_control_activation(close, self.closable);
            if self.closable {
                tree.node_mut(close)?
                    .edit_style(|style| style.focus_mode = fret_core::FocusMode::All)?;
                edit_semantics(tree, close, SemanticsRole::Button, |semantic| {
                    semantic.actions.insert(SemanticsActions::ACTIVATE);
                });
            }
        }
        Ok(())
    }

    fn sync_semantics(&self, tree: &mut UiTree, index: usize, len: usize) {
        edit_semantics(tree, self.parts.header, SemanticsRole::Tab, |semantic| {
            semantic.actions.insert(SemanticsActions::ACTIVATE);
            semantic.position_in_set = Some(index + 1);
            semantic.size_of_set = Some(len);
            semantic.controls.clear();
            semantic.controls.extend(self.parts.panel);
        });
        if let Some(panel) = self.parts.panel {
            edit_semantics(tree, panel, SemanticsRole::TabPanel, |semantic| {
                semantic.labelled_by = Some(self.parts.header);
            });
        }
    }
}

#[derive(Debug)]
pub(super) struct TabSet {
    pages: Vec<TabPage>,
    indices: HashMap<RowKey, usize>,
    selected: Option<RowKey>,
    recent: Vec<RowKey>,
    closed: HashMap<RowKey, NodeId>,
    strip: NodeId,
    parking: Option<NodeId>,
    path: Option<PathId>,
    orientation: Orientation,
    activation: TabActivation,
    on_close: Option<ActionId>,
}

impl TabSet {
    fn new(strip: NodeId, parking: Option<NodeId>, config: &Tabs) -> Self {
        Self {
            pages: Vec::new(),
            indices: HashMap::new(),
            selected: None,
            recent: Vec::new(),
            closed: HashMap::new(),
            strip,
            parking,
            path: config.path,
            orientation: config.orientation,
            activation: config.activation,
            on_close: config.on_close,
        }
    }

    fn index(&self, key: &str) -> Option<usize> {
        self.indices.get(key).copied()
    }

    fn selected_index(&self) -> Option<usize> {
        self.index(self.selected.as_deref()?)
    }

    fn remember(&mut self, key: &RowKey) {
        self.recent.retain(|old| old != key);
        self.recent.push(key.clone());
    }

    fn reindex(&mut self) {
        self.indices.clear();
        self.indices.extend(
            self.pages
                .iter()
                .enumerate()
                .map(|(index, page)| (page.key.clone(), index)),
        );
        self.recent.retain(|key| self.indices.contains_key(key));
    }

    fn eligible_header(&self, tree: &UiTree, index: usize) -> bool {
        let header = self.pages[index].parts.header;
        contains(tree, self.strip, header)
            && !tree
                .semantic_flags(header)
                .intersects(SemanticsFlags::DISABLED | SemanticsFlags::HIDDEN)
    }

    fn fallback(&self, tree: &UiTree, pivot: usize, skip: Option<usize>) -> Option<usize> {
        self.recent
            .iter()
            .rev()
            .filter_map(|key| self.index(key))
            .chain(pivot..self.pages.len())
            .chain((0..pivot.min(self.pages.len())).rev())
            .find(|&index| Some(index) != skip && self.eligible_header(tree, index))
    }

    fn sync_structure(
        &self,
        tree: &mut UiTree,
        root: NodeId,
        targets: &mut HashMap<NodeId, Target>,
    ) {
        edit_semantics(tree, self.strip, SemanticsRole::Tabs, |semantic| {
            semantic.orientation = Some(self.orientation);
            semantic.size_of_set = Some(self.pages.len());
        });
        for (index, page) in self.pages.iter().enumerate() {
            page.sync_semantics(tree, index, self.pages.len());
            targets.insert(page.parts.header, Target::Tab(root, index));
            if let Some(close) = page.parts.close.filter(|_| page.closable) {
                targets.insert(close, Target::TabClose(root, index));
            }
        }
        self.sync_roving(tree);
    }

    fn sync_roving(&self, tree: &mut UiTree) {
        if self.pages.is_empty() {
            tree.set_focus_scope(self.strip, None);
        } else {
            let order: Vec<_> = self.pages.iter().map(|page| page.parts.header).collect();
            roving(
                tree,
                self.strip,
                &order,
                self.selected_index().map(|index| order[index]),
            );
        }
    }

    fn publish_selection(
        &self,
        tree: &mut UiTree,
        root: NodeId,
        source: ChangeSource,
        seat: SeatId,
    ) {
        let value = self
            .selected
            .as_deref()
            .map_or(UiValue::Null, |key| UiValue::Str(key.into()));
        emit(
            tree,
            root,
            self.path,
            EditMode::Absolute(value),
            EditPhase::Commit,
            source,
        );
        control_cue(tree, root, CueTrigger::ValueChange, source, seat);
    }
}

impl Widgets {
    pub(super) fn mount_tabs(
        &mut self,
        tree: &mut UiTree,
        root: NodeId,
        config: Tabs,
    ) -> Result<TabSet, TreeError> {
        validate_keys(config.items.iter().map(|item| item.key.as_str()))?;
        let vertical = config.orientation == Orientation::Vertical;
        tree.node_mut(root)?.edit_style(|style| {
            style.flex_direction = if vertical {
                FlexDirection::Row
            } else {
                FlexDirection::Column
            };
        })?;
        let strip = spawn(
            tree,
            Some(root),
            NodeKind::Box,
            if vertical {
                column()
            } else {
                NodeStyle::default()
            },
        )?;
        let parking = spawn(
            tree,
            Some(root),
            NodeKind::Box,
            NodeStyle::default().with(|style| style.display = Display::None),
        )?;
        let mut tabs = TabSet::new(strip, Some(parking), &config);
        for item in config.items {
            tabs.pages.push(spawn_page(
                tree,
                root,
                strip,
                parking,
                tabs.orientation,
                item,
            )?);
        }
        tabs.reindex();
        let selected = config
            .selected
            .as_deref()
            .and_then(|key| tabs.index(key))
            .or_else(|| tabs.fallback(tree, 0, None));
        show_initial_tab(tree, root, &mut tabs, selected)?;
        tabs.sync_structure(tree, root, &mut self.targets);
        Ok(tabs)
    }

    pub(super) fn attach_tabs(
        &mut self,
        tree: &mut UiTree,
        root: NodeId,
        strip: NodeId,
        parts: Vec<AuthoredTab>,
        config: Tabs,
    ) -> Result<(), TreeError> {
        if !self.owns_tree(tree) {
            return Err(TreeError::ForeignTree);
        }
        validate_keys(parts.iter().map(|part| part.key.as_str()))?;
        if tree.kind(root).is_none() || !contains(tree, root, strip) {
            return Err(TreeError::MissingNode);
        }
        let mut claimed = HashSet::new();
        for part in &parts {
            if part.header == strip
                || !contains(tree, strip, part.header)
                || [Some(part.header), part.panel, part.close]
                    .into_iter()
                    .flatten()
                    .any(|id| {
                        id == strip
                            || id == root
                            || !contains(tree, root, id)
                            || !claimed.insert(id)
                    })
            {
                return Err(TreeError::InvalidChildOrder);
            }
        }
        let mut tabs = TabSet::new(strip, None, &config);
        let mut displays = HashMap::new();
        let mut initial = config.selected;
        let mut fallback = true;
        let mut pivot = 0;
        if let Some(Control::Tabs(old)) = self.controls.get(&root) {
            if old.strip != strip {
                tree.set_focus_scope(old.strip, None);
            }
            pivot = old.selected_index().unwrap_or_default();
            initial = old.selected.clone();
            fallback = initial.is_some() || old.pages.is_empty();
            tabs.recent.clone_from(&old.recent);
            for page in &old.pages {
                self.targets.remove(&page.parts.header);
                if let Some(close) = page.parts.close {
                    self.targets.remove(&close);
                }
                displays.extend(page.parts.panel.map(|panel| (panel, page.display)));
            }
            for part in &parts {
                if old.closed.get(&part.key) == Some(&part.header) {
                    tabs.closed.insert(part.key.clone(), part.header);
                }
            }
        }
        for part in parts {
            if tabs.closed.contains_key(&part.key) {
                for id in [Some(part.header), part.panel, part.close]
                    .into_iter()
                    .flatten()
                {
                    set_display(tree, id, Display::None);
                }
                continue;
            }
            let display = part
                .panel
                .and_then(|panel| {
                    tree.style(panel)
                        .map(|style| style.display)
                        .filter(|display| *display != Display::None)
                        .or_else(|| displays.get(&panel).copied())
                })
                .unwrap_or(Display::Flex);
            let page = TabPage {
                key: part.key,
                parts: TabParts {
                    header: part.header,
                    panel: part.panel,
                    close: part.close,
                },
                lifecycle: KeepLifecycle::Keep,
                display,
                closable: part.closable || part.close.is_some() || tabs.on_close.is_some(),
            };
            page.init_header(tree, tabs.orientation)?;
            tabs.pages.push(page);
        }
        tabs.reindex();
        let selected = initial
            .as_deref()
            .and_then(|key| tabs.index(key))
            .or_else(|| fallback.then(|| tabs.fallback(tree, pivot, None)).flatten());
        show_initial_tab(tree, root, &mut tabs, selected)?;
        for (index, page) in tabs.pages.iter().enumerate() {
            if Some(index) != selected
                && let Some(panel) = page.parts.panel
                && tree
                    .style(panel)
                    .is_some_and(|style| style.display != Display::None)
            {
                self.suspend(tree, panel);
                set_display(tree, panel, Display::None);
            }
        }
        tabs.sync_structure(tree, root, &mut self.targets);
        self.controls.insert(root, Control::Tabs(tabs));
        Ok(())
    }

    fn tab_set(&self, root: NodeId) -> Option<&TabSet> {
        match self.controls.get(&root)? {
            Control::Tabs(tabs) => Some(tabs),
            _ => None,
        }
    }

    pub fn tabs_parts(&self, root: NodeId) -> Option<TabsParts> {
        Some(TabsParts {
            strip: self.tab_set(root)?.strip,
        })
    }

    pub fn tab_parts(&self, root: NodeId, key: &str) -> Option<TabParts> {
        let tabs = self.tab_set(root)?;
        Some(tabs.pages[tabs.index(key)?].parts)
    }

    pub fn tab_header(&self, root: NodeId, key: &str) -> Option<NodeId> {
        Some(self.tab_parts(root, key)?.header)
    }

    pub fn tab_panel(&self, root: NodeId, key: &str) -> Option<NodeId> {
        self.tab_parts(root, key)?.panel
    }

    pub fn selected_tab(&self, root: NodeId) -> Option<&str> {
        self.tab_set(root)?.selected.as_deref()
    }

    pub(super) fn set_tabs_value(
        &mut self,
        tree: &mut UiTree,
        root: NodeId,
        value: &UiValue,
    ) -> bool {
        let key = match value {
            UiValue::Null => None,
            UiValue::Str(key) if self.tab_parts(root, key).is_some() => Some(key.as_ref()),
            _ => return false,
        };
        self.update_tab_selection(tree, root, key).is_some()
    }

    fn update_tab_selection(
        &mut self,
        tree: &mut UiTree,
        root: NodeId,
        key: Option<&str>,
    ) -> Option<bool> {
        if !self.owns_tree(tree) || tree.kind(root).is_none() {
            return None;
        }
        let Some(Control::Tabs(tabs)) = self.controls.get_mut(&root) else {
            return None;
        };
        if tabs.selected.as_deref() == key {
            return Some(false);
        }
        let retired = tabs.selected_index();
        let authored = tabs.parking.is_none();
        let len = tabs.pages.len();
        let next = if let Some(key) = key {
            let index = tabs.index(key)?;
            let page = &mut tabs.pages[index];
            if !contains(tree, tabs.strip, page.parts.header)
                || page.show(tree, root, authored).is_err()
            {
                return None;
            }
            page.sync_semantics(tree, index, len);
            Some(SmolStr::new(key))
        } else {
            None
        };
        if let Some(key) = &next {
            tabs.remember(key);
        }
        tabs.selected = next;
        let parked = tabs.parking;
        let retired = retired.and_then(|index| {
            let old = &mut tabs.pages[index];
            tree.set_pseudo_state(old.parts.header, PseudoState::SELECTED, false);
            let panel = old.parts.panel?;
            if old.lifecycle == KeepLifecycle::Destroy {
                old.display = Display::Flex;
                old.parts.panel = None;
                old.sync_semantics(tree, index, len);
            } else if let Some(style) = tree
                .style(panel)
                .filter(|style| style.display != Display::None)
            {
                old.display = style.display;
            }
            Some((panel, old.lifecycle))
        });
        tabs.sync_roving(tree);
        if let Some((panel, lifecycle)) = retired {
            match lifecycle {
                KeepLifecycle::Destroy => {
                    let _ = self.remove(tree, panel);
                }
                KeepLifecycle::Keep | KeepLifecycle::Release => {
                    self.suspend(tree, panel);
                    set_display(tree, panel, Display::None);
                    if lifecycle == KeepLifecycle::Release
                        && let Some(parking) = parked
                    {
                        let _ = tree.append_child(parking, panel);
                    }
                }
            }
        }
        Some(true)
    }

    pub(super) fn activate_tab(
        &mut self,
        tree: &mut UiTree,
        root: NodeId,
        index: usize,
        source: ChangeSource,
        seat: SeatId,
    ) -> bool {
        let Some(key) = self
            .tab_set(root)
            .and_then(|tabs| tabs.pages.get(index))
            .map(|page| page.key.clone())
        else {
            return false;
        };
        match self.update_tab_selection(tree, root, Some(&key)) {
            Some(true) => {
                if let Some(tabs) = self.tab_set(root) {
                    tabs.publish_selection(tree, root, source, seat);
                }
                true
            }
            Some(false) => true,
            None => false,
        }
    }

    /// Reorders, adds, and removes Rust-owned tabs, retaining parts for surviving keys.
    pub fn set_tabs_items(
        &mut self,
        tree: &mut UiTree,
        root: NodeId,
        items: Vec<Tab>,
    ) -> Result<(), TreeError> {
        if !self.owns_tree(tree) {
            return Err(TreeError::ForeignTree);
        }
        validate_keys(items.iter().map(|item| item.key.as_str()))?;
        let Some(Control::Tabs(tabs)) = self.controls.get_mut(&root) else {
            return Err(TreeError::MissingNode);
        };
        let parking = tabs.parking.ok_or(TreeError::InvalidChildOrder)?;
        tree.kind(tabs.strip).ok_or(TreeError::MissingNode)?;
        tree.kind(parking).ok_or(TreeError::MissingNode)?;
        let had_items = !tabs.pages.is_empty();
        let pivot = tabs.selected_index().unwrap_or_default();
        let mut previous: HashMap<_, _> = std::mem::take(&mut tabs.pages)
            .into_iter()
            .map(|page| (page.key.clone(), page))
            .collect();
        for item in items {
            let page = match previous.remove(&item.key) {
                Some(mut page)
                    if tree.parent(page.parts.header) == Some(tabs.strip)
                        && matches!(tree.kind(page.parts.header), Some(NodeKind::Text(_))) =>
                {
                    tree.node_mut(page.parts.header)?.set_text(item.label)?;
                    page.closable = item.closable;
                    page.lifecycle = item.lifecycle;
                    page.init_header(tree, tabs.orientation)?;
                    page
                }
                stale => {
                    if let Some(stale) = stale {
                        previous.insert(stale.key.clone(), stale);
                    }
                    spawn_page(tree, root, tabs.strip, parking, tabs.orientation, item)?
                }
            };
            tabs.pages.push(page);
        }
        tabs.reindex();
        let prior = tabs.selected.take();
        let selected = prior
            .as_deref()
            .and_then(|key| tabs.index(key))
            .or_else(|| {
                if prior.is_some() || !had_items {
                    tabs.fallback(tree, pivot, None)
                } else {
                    None
                }
            });
        show_initial_tab(tree, root, tabs, selected)?;
        let handoff = selected.map(|index| tabs.pages[index].parts.header);
        let strip = tabs.strip;
        for page in previous.values() {
            recover_focus(tree, page.parts, handoff);
        }
        tabs.sync_structure(tree, root, &mut self.targets);
        let mut order: Vec<_> = tabs.pages.iter().map(|page| page.parts.header).collect();
        for page in previous.into_values() {
            self.retire_tab(tree, page.parts, false);
        }
        let headers: HashSet<_> = order.iter().copied().collect();
        order.extend(
            tree.children(strip)
                .iter()
                .copied()
                .filter(|node| !headers.contains(node)),
        );
        if tree.children(strip) != order {
            tree.reorder_children(strip, &order)?;
        }
        Ok(())
    }

    /// Requests closure. An action handler accepts the request by calling `close_tab`.
    #[must_use]
    pub fn request_tab_close(&mut self, tree: &mut UiTree, root: NodeId, key: &str) -> bool {
        self.tab_set(root)
            .and_then(|tabs| tabs.index(key))
            .is_some_and(|index| {
                self.request_tab_close_at(
                    tree,
                    root,
                    index,
                    ChangeSource::Programmatic,
                    SeatId::PRIMARY,
                )
            })
    }

    pub(super) fn request_tab_close_at(
        &mut self,
        tree: &mut UiTree,
        root: NodeId,
        index: usize,
        source: ChangeSource,
        seat: SeatId,
    ) -> bool {
        if !self.owns_tree(tree) {
            return false;
        }
        let Some(tabs) = self.tab_set(root) else {
            return false;
        };
        let Some(page) = tabs
            .pages
            .get(index)
            .filter(|page| page.closable && contains(tree, tabs.strip, page.parts.header))
        else {
            return false;
        };
        if let Some(action) = tabs.on_close {
            tree.emit_trigger(
                root,
                action,
                Some(UiValue::Str(page.key.as_str().into())),
                source,
                seat,
            );
            return true;
        }
        let event = EventKind::named("close");
        tree.trigger(page.parts.header, &event, source)
            || tree.trigger(root, &event, source)
            || self.close_tab_at(tree, root, index, source, seat)
    }

    /// Accepts closure of a closable tab by key and recovers focus for affected seats.
    /// Authored parts stay mounted and hidden until the blueprint removes their key.
    #[must_use]
    pub fn close_tab(&mut self, tree: &mut UiTree, root: NodeId, key: &str) -> bool {
        self.tab_set(root)
            .and_then(|tabs| tabs.index(key))
            .is_some_and(|index| {
                self.close_tab_at(
                    tree,
                    root,
                    index,
                    ChangeSource::Programmatic,
                    SeatId::PRIMARY,
                )
            })
    }

    fn close_tab_at(
        &mut self,
        tree: &mut UiTree,
        root: NodeId,
        index: usize,
        source: ChangeSource,
        seat: SeatId,
    ) -> bool {
        if !self.owns_tree(tree) {
            return false;
        }
        let Some(Control::Tabs(tabs)) = self.controls.get_mut(&root) else {
            return false;
        };
        if !tabs
            .pages
            .get(index)
            .is_some_and(|page| page.closable && contains(tree, tabs.strip, page.parts.header))
        {
            return false;
        }
        let selected = tabs.selected_index();
        let changed = selected == Some(index);
        let fallback = tabs.fallback(tree, index + 1, Some(index));
        let handoff = selected
            .filter(|&selected| selected != index && tabs.eligible_header(tree, selected))
            .or(fallback)
            .map(|next| tabs.pages[next].parts.header);
        if changed && show_initial_tab(tree, root, tabs, fallback).is_err() {
            return false;
        }
        let closed = tabs.pages.remove(index);
        let authored = tabs.parking.is_none();
        if authored {
            tabs.closed.insert(closed.key, closed.parts.header);
        }
        tabs.reindex();
        tabs.sync_structure(tree, root, &mut self.targets);
        recover_focus(tree, closed.parts, handoff);
        self.retire_tab(tree, closed.parts, authored);
        if changed && let Some(tabs) = self.tab_set(root) {
            tabs.publish_selection(tree, root, source, seat);
        }
        true
    }

    fn retire_tab(&mut self, tree: &mut UiTree, parts: TabParts, authored: bool) {
        self.targets.remove(&parts.header);
        if let Some(close) = parts.close {
            self.targets.remove(&close);
        }
        tree.set_pseudo_state(parts.header, PseudoState::SELECTED, false);
        for part in [Some(parts.header), parts.panel, parts.close]
            .into_iter()
            .flatten()
        {
            if authored {
                self.suspend(tree, part);
                set_display(tree, part, Display::None);
            } else {
                let _ = self.remove(tree, part);
            }
        }
    }

    pub(super) fn tabs_key(
        &mut self,
        tree: &mut UiTree,
        root: NodeId,
        id: NodeId,
        stroke: &KeyStroke,
        seat: SeatId,
    ) -> bool {
        use FocusDirection::{Backward, Forward};
        use KeyCode::{Arrow, Delete, End, Home, PageDown, PageUp};
        use NavDirection::{Down, Left, Right, Up};
        let Some(&Target::Tab(owner, index)) = self.targets.get(&id) else {
            return false;
        };
        let Some(tabs) = self.tab_set(owner) else {
            return false;
        };
        if stroke.modifiers.shortcut()
            || tree.focused_for_seat(seat) != Some(id)
            || !contains(tree, tabs.strip, id)
            || !tree.can_interact_for_seat(root, seat, id, Interaction::Focus)
        {
            return false;
        }
        let source = tree.active_input_device_for_seat(seat).source();
        if stroke.key == Delete && !stroke.modifiers.shift {
            return self.request_tab_close_at(tree, owner, index, source, seat);
        }
        let len = tabs.pages.len();
        let available = |index: &usize| {
            let header = tabs.pages[*index].parts.header;
            tabs.eligible_header(tree, *index)
                && tree.can_interact_for_seat(root, seat, header, Interaction::Focus)
        };
        let step = |direction, wrap| {
            successors(Some(index), |&current| {
                RovingFocus::step_index(len, Some(current), FocusStep { direction, wrap })
            })
            .skip(1)
            .take(len.saturating_sub(1))
            .find(available)
        };
        let next = match (tabs.orientation, &stroke.key) {
            (_, Home) => (0..len).find(available),
            (_, End) => (0..len).rev().find(available),
            (_, PageUp) => step(Backward, false),
            (_, PageDown) => step(Forward, false),
            (Orientation::Vertical, Arrow(Up)) => step(Backward, true),
            (Orientation::Vertical, Arrow(Down)) => step(Forward, true),
            (Orientation::Horizontal, Arrow(direction @ (Left | Right))) => {
                let forward = (*direction == Right) != is_rtl(tree, tabs.strip);
                step(if forward { Forward } else { Backward }, true)
            }
            _ => return false,
        };
        if let Some(next) = next.filter(|&next| next != index) {
            let header = tabs.pages[next].parts.header;
            let automatic = tabs.activation == TabActivation::Automatic;
            if tree.navigate_focus_for_seat(root, seat, header) && automatic {
                self.activate_tab(tree, owner, next, source, seat);
            }
        }
        true
    }
}

fn validate_keys<'a>(keys: impl Iterator<Item = &'a str>) -> Result<(), TreeError> {
    let mut seen = HashSet::new();
    for key in keys {
        if key.is_empty() || !seen.insert(key) {
            return Err(TreeError::InvalidChildOrder);
        }
    }
    Ok(())
}

fn contains(tree: &UiTree, ancestor: NodeId, id: NodeId) -> bool {
    tree.kind(id).is_some()
        && successors(Some(id), |&node| tree.parent(node)).any(|node| node == ancestor)
}

fn show_initial_tab(
    tree: &mut UiTree,
    root: NodeId,
    tabs: &mut TabSet,
    selected: Option<usize>,
) -> Result<(), TreeError> {
    let active = selected
        .map(|index| {
            let page = &mut tabs.pages[index];
            if let Some(style) = page
                .parts
                .panel
                .and_then(|panel| tree.style(panel))
                .filter(|style| style.display != Display::None)
            {
                page.display = style.display;
            }
            page.show(tree, root, tabs.parking.is_none())?;
            Ok::<_, TreeError>(page.key.clone())
        })
        .transpose()?;
    if let Some(key) = &active {
        tabs.remember(key);
    }
    tabs.selected = active;
    for (index, page) in tabs.pages.iter().enumerate() {
        tree.set_pseudo_state(
            page.parts.header,
            PseudoState::SELECTED,
            selected == Some(index),
        );
    }
    Ok(())
}

fn recover_focus(tree: &mut UiTree, parts: TabParts, target: Option<NodeId>) {
    let Some(target) = target else {
        return;
    };
    let affected: Vec<_> = tree
        .focused_seats()
        .map(|(_, id)| id)
        .filter(|&id| {
            [Some(parts.header), parts.panel, parts.close]
                .into_iter()
                .flatten()
                .any(|part| contains(tree, part, id))
        })
        .collect();
    for id in affected {
        tree.set_focus_recovery(
            id,
            FocusRecovery {
                target: Some(target),
            },
        );
    }
}

fn edit_semantics(
    tree: &mut UiTree,
    id: NodeId,
    role: SemanticsRole,
    edit: impl FnOnce(&mut SemanticsNode),
) {
    let mut semantics = tree
        .authored_semantics(id)
        .cloned()
        .unwrap_or_else(|| SemanticsNode::new(role));
    semantics.role = role;
    edit(&mut semantics);
    let _ = tree
        .node_mut(id)
        .and_then(|mut node| node.set_semantics(Some(semantics)));
}

fn spawn_page(
    tree: &mut UiTree,
    root: NodeId,
    strip: NodeId,
    parking: NodeId,
    orientation: Orientation,
    item: Tab,
) -> Result<TabPage, TreeError> {
    let header = focus_label(tree, strip, item.label)?;
    tree.node_mut(header)?.set_key(item.key.clone())?;
    let panel = match item.lifecycle {
        KeepLifecycle::Keep => Some(spawn_panel(tree, root, header, Display::None)?),
        KeepLifecycle::Release => Some(spawn_panel(tree, parking, header, Display::None)?),
        KeepLifecycle::Destroy => None,
    };
    let page = TabPage {
        key: item.key,
        parts: TabParts {
            header,
            panel,
            close: None,
        },
        lifecycle: item.lifecycle,
        display: Display::Flex,
        closable: item.closable,
    };
    page.init_header(tree, orientation)?;
    Ok(page)
}

fn spawn_panel(
    tree: &mut UiTree,
    parent: NodeId,
    header: NodeId,
    display: Display,
) -> Result<NodeId, TreeError> {
    let panel = spawn(
        tree,
        Some(parent),
        NodeKind::Box,
        column().with(|style| style.display = display),
    )?;
    edit_semantics(tree, panel, SemanticsRole::TabPanel, |semantic| {
        semantic.labelled_by = Some(header)
    });
    Ok(panel)
}

fn is_rtl(tree: &UiTree, node: NodeId) -> bool {
    match successors(Some(node), |&id| {
        tree.layer_surface(id).or_else(|| tree.parent(id))
    })
    .find_map(|id| {
        tree.style(id)
            .map(|style| style.direction)
            .filter(|&direction| direction != LayoutDirection::Inherit)
    }) {
        Some(direction) => direction == LayoutDirection::Rtl,
        None => tree.root_direction() == Direction::Rtl,
    }
}
