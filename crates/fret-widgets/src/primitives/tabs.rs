use std::iter::successors;

use fret_core::behaviors::{
    FocusDirection, FocusRecovery, FocusStep, Interaction, KeepLifecycle, RovingFocus,
};
use fret_core::input::{ControlKeys, KeyCode, KeyStroke, NavDirection};
use fret_core::layout::{Direction, Display, FlexDirection, LayoutDirection};
use fret_core::semantics::{
    Orientation, SemanticsActions, SemanticsFlags, SemanticsNode, SemanticsRole,
};
use fret_core::{
    ChangeSource, CueTrigger, EditMode, EditPhase, NodeId, NodeKind, NodeStyle, PathId,
    PseudoState, SeatId, TreeError, UiTree, UiValue,
};
use smol_str::SmolStr;

use super::controls::control_cue;
use super::{Control, Target, Widgets, column, emit, focus_label, roving, set_display, spawn};

#[derive(Debug, Default)]
pub struct Tab {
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
    pub selected: usize,
    pub path: Option<PathId>,
    pub orientation: Orientation,
    pub activation: TabActivation,
}

impl Default for Tabs {
    fn default() -> Self {
        Self {
            items: Vec::new(),
            selected: 0,
            path: None,
            orientation: Orientation::Horizontal,
            activation: TabActivation::Automatic,
        }
    }
}

#[derive(Debug)]
struct TabPage {
    header: NodeId,
    panel: Option<NodeId>,
    lifecycle: KeepLifecycle,
    display: Display,
    closable: bool,
}

impl TabPage {
    fn show(&mut self, tree: &mut UiTree, root: NodeId) -> Result<(), TreeError> {
        let panel = if let Some(panel) = self.panel.filter(|&id| tree.kind(id).is_some()) {
            tree.append_child(root, panel)?;
            set_display(tree, panel, self.display);
            panel
        } else {
            spawn_panel(tree, root, self.header, self.display)?
        };
        self.panel = Some(panel);
        tree.set_pseudo_state(self.header, PseudoState::SELECTED, true);
        Ok(())
    }

    fn sync_semantics(&self, tree: &mut UiTree, index: usize, len: usize) {
        let mut semantics = tree
            .authored_semantics(self.header)
            .cloned()
            .unwrap_or_else(|| SemanticsNode::new(SemanticsRole::Tab));
        semantics.actions.insert(SemanticsActions::ACTIVATE);
        semantics.position_in_set = Some(index + 1);
        semantics.size_of_set = Some(len);
        semantics.controls.clear();
        semantics.controls.extend(self.panel);
        tree.node_mut(self.header)
            .and_then(|mut node| node.set_semantics(Some(semantics)))
            .unwrap_or_default();
    }
}

#[derive(Debug)]
pub(super) struct TabSet {
    pages: Vec<TabPage>,
    selected: Option<usize>,
    strip: NodeId,
    parking: NodeId,
    path: Option<PathId>,
    orientation: Orientation,
    activation: TabActivation,
}

impl TabSet {
    fn sync_structure(&self, tree: &mut UiTree) {
        let mut semantics = tree
            .authored_semantics(self.strip)
            .cloned()
            .unwrap_or_else(|| SemanticsNode::new(SemanticsRole::Tabs));
        semantics.orientation = Some(self.orientation);
        semantics.size_of_set = Some(self.pages.len());
        tree.node_mut(self.strip)
            .and_then(|mut node| node.set_semantics(Some(semantics)))
            .unwrap_or_default();
        for (index, page) in self.pages.iter().enumerate() {
            page.sync_semantics(tree, index, self.pages.len());
        }
        self.sync_roving(tree);
    }

    fn sync_roving(&self, tree: &mut UiTree) {
        if self.pages.is_empty() {
            tree.set_focus_scope(self.strip, None);
        } else {
            let order: Vec<_> = self.pages.iter().map(|page| page.header).collect();
            roving(
                tree,
                self.strip,
                &order,
                self.selected.map(|index| order[index]),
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
            .map_or(UiValue::Null, |index| UiValue::I64(index as i64));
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
        let vertical = config.orientation == Orientation::Vertical;
        tree.node_mut(root).and_then(|mut node| {
            node.edit_style(|style| {
                style.flex_direction = if vertical {
                    FlexDirection::Row
                } else {
                    FlexDirection::Column
                };
            })
        })?;
        let strip_style = if vertical {
            column()
        } else {
            NodeStyle::default()
        };
        let strip = spawn(tree, Some(root), NodeKind::Box, strip_style)?;
        let parking = spawn(
            tree,
            Some(root),
            NodeKind::Box,
            NodeStyle::default().with(|style| style.display = Display::None),
        )?;
        let len = config.items.len();
        let selected = len.checked_sub(1).map(|last| config.selected.min(last));
        let mut tabs = TabSet {
            pages: Vec::with_capacity(len),
            selected,
            strip,
            parking,
            path: config.path,
            orientation: config.orientation,
            activation: config.activation,
        };
        let keys = ControlKeys::EDGES
            | ControlKeys::PAGE
            | if vertical {
                ControlKeys::VERTICAL
            } else {
                ControlKeys::HORIZONTAL
            };
        for (index, tab) in config.items.into_iter().enumerate() {
            let header = focus_label(tree, strip, tab.label)?;
            let mut keys = keys;
            keys.set(ControlKeys::DELETE, tab.closable);
            tree.set_control_keys(header, keys);
            self.targets.insert(header, Target::Tab(root, index));
            let active = selected == Some(index);
            tree.set_pseudo_state(header, PseudoState::SELECTED, active);
            let panel = match (active, tab.lifecycle) {
                (true, _) => Some(spawn_panel(tree, root, header, Display::Flex)?),
                (false, KeepLifecycle::Keep) => {
                    Some(spawn_panel(tree, root, header, Display::None)?)
                }
                (false, KeepLifecycle::Release) => {
                    Some(spawn_panel(tree, parking, header, Display::None)?)
                }
                (false, KeepLifecycle::Destroy) => None,
            };
            tabs.pages.push(TabPage {
                header,
                panel,
                lifecycle: tab.lifecycle,
                display: Display::Flex,
                closable: tab.closable,
            });
        }
        tabs.sync_structure(tree);
        Ok(tabs)
    }

    fn tab_set(&self, root: NodeId) -> Option<&TabSet> {
        match self.controls.get(&root)? {
            Control::Tabs(tabs) => Some(tabs),
            _ => None,
        }
    }

    pub fn tab_header(&self, root: NodeId, index: usize) -> Option<NodeId> {
        Some(self.tab_set(root)?.pages.get(index)?.header)
    }

    pub fn tab_panel(&self, root: NodeId, index: usize) -> Option<NodeId> {
        self.tab_set(root)?.pages.get(index)?.panel
    }

    pub fn selected_tab(&self, root: NodeId) -> Option<usize> {
        self.tab_set(root)?.selected
    }

    pub(super) fn select_tab(&mut self, tree: &mut UiTree, root: NodeId, index: usize) -> bool {
        let Some(Control::Tabs(tabs)) = self.controls.get_mut(&root) else {
            return false;
        };
        let Some(page) = tabs
            .pages
            .get_mut(index)
            .filter(|page| tree.parent(page.header) == Some(tabs.strip))
        else {
            return false;
        };
        if tabs.selected == Some(index) || page.show(tree, root).is_err() {
            return false;
        }
        let len = tabs.pages.len();
        tabs.pages[index].sync_semantics(tree, index, len);
        let parking = tabs.parking;
        let retired = tabs.selected.replace(index).and_then(|old_index| {
            let old = &mut tabs.pages[old_index];
            tree.set_pseudo_state(old.header, PseudoState::SELECTED, false);
            let panel = old.panel?;
            if old.lifecycle == KeepLifecycle::Destroy {
                old.display = Display::Flex;
                old.panel = None;
                old.sync_semantics(tree, old_index, len);
            } else if let Some(style) = tree.style(panel) {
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
                    if lifecycle == KeepLifecycle::Release {
                        let _ = tree.append_child(parking, panel);
                    }
                }
            }
        }
        true
    }

    pub(super) fn activate_tab(
        &mut self,
        tree: &mut UiTree,
        root: NodeId,
        index: usize,
        source: ChangeSource,
        seat: SeatId,
    ) -> bool {
        if self.select_tab(tree, root, index) {
            if let Some(tabs) = self.tab_set(root) {
                tabs.publish_selection(tree, root, source, seat);
            }
            true
        } else {
            self.selected_tab(root) == Some(index)
        }
    }

    /// Closes a closable tab and its panel. Focus prefers the following enabled tab, then the
    /// previous one. With no eligible tab, the tree recovers focus and the selected value is null.
    #[must_use]
    pub fn close_tab(&mut self, tree: &mut UiTree, root: NodeId, index: usize) -> bool {
        self.close_tab_from(
            tree,
            root,
            index,
            ChangeSource::Programmatic,
            SeatId::PRIMARY,
        )
    }

    fn close_tab_from(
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
        let Some(Control::Tabs(tabs)) = self
            .controls
            .get_mut(&root)
            .filter(|_| tree.kind(root).is_some())
        else {
            return false;
        };
        if !tabs
            .pages
            .get(index)
            .is_some_and(|page| page.closable && tree.parent(page.header) == Some(tabs.strip))
        {
            return false;
        }
        let adjacent = (index + 1..tabs.pages.len())
            .chain((0..index).rev())
            .find(|&i| {
                let header = tabs.pages[i].header;
                tree.parent(header) == Some(tabs.strip)
                    && !tree
                        .semantic_flags(header)
                        .intersects(SemanticsFlags::DISABLED | SemanticsFlags::HIDDEN)
            });
        let handoff = adjacent.map(|i| tabs.pages[i].header);
        let prior = tabs.selected;
        let mut selected = prior;
        if prior == Some(index) {
            selected = adjacent;
            if let Some(next) = selected
                && tabs.pages[next].show(tree, root).is_err()
            {
                return false;
            }
        }
        let closed = tabs.pages.remove(index);
        tabs.selected = selected.map(|i| i - usize::from(i > index));
        self.targets.remove(&closed.header);
        for (index, page) in tabs.pages.iter().enumerate().skip(index) {
            if tree.parent(page.header) == Some(tabs.strip) {
                self.targets.insert(page.header, Target::Tab(root, index));
            }
        }
        tabs.sync_structure(tree);
        if let Some(target) = handoff {
            let affected: Vec<_> = tree
                .focused_seats()
                .map(|(_, id)| id)
                .filter(|&id| {
                    successors(Some(id), |&node| tree.parent(node))
                        .any(|node| node == closed.header || Some(node) == closed.panel)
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
        let selection_changed = prior == Some(index) || prior != tabs.selected;
        let _ = self.remove(tree, closed.header);
        if let Some(panel) = closed.panel {
            let _ = self.remove(tree, panel);
        }
        if selection_changed && let Some(tabs) = self.tab_set(root) {
            tabs.publish_selection(tree, root, source, seat);
        }
        true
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
            || tree.parent(id) != Some(tabs.strip)
            || !tree.can_interact_for_seat(root, seat, id, Interaction::Focus)
        {
            return false;
        }
        let source = tree.active_input_device_for_seat(seat).source();
        if stroke.key == Delete && !stroke.modifiers.shift {
            return self.close_tab_from(tree, owner, index, source, seat);
        }
        let len = tabs.pages.len();
        let available = |index: &usize| {
            let header = tabs.pages[*index].header;
            tree.parent(header) == Some(tabs.strip)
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
            let header = tabs.pages[next].header;
            let automatic = tabs.activation == TabActivation::Automatic;
            if tree.navigate_focus_for_seat(root, seat, header) && automatic {
                self.activate_tab(tree, owner, next, source, seat);
            }
        }
        true
    }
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
    tree.node_mut(panel)
        .and_then(|mut node| {
            node.set_semantics(Some(
                SemanticsNode::new(SemanticsRole::TabPanel)
                    .with(|semantics| semantics.labelled_by = Some(header)),
            ))
        })
        .unwrap_or_default();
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
