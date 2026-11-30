use fret_core::behaviors::{FocusDirection, FocusStep, Layer, LayerKind, Placement, RovingFocus};
use fret_core::input::CursorIcon;
use fret_core::layout::{Display, Length, Overflow};
use fret_core::semantics::{
    HasPopup, SemanticsActions, SemanticsFlags, SemanticsNode, SemanticsRole,
};
use fret_core::{NodeId, NodeKind, PathId, PseudoState, SeatId, TreeError, UiTree};
use smol_str::SmolStr;

use super::{Control, Target, Widgets, column, focus_label, roving, spawn, text_child};

#[derive(Debug)]
pub struct Dropdown {
    pub options: Vec<SmolStr>,
    pub selected: Option<usize>,
    pub path: Option<PathId>,
}

#[derive(Debug)]
pub(super) struct Menu {
    pub(super) config: Dropdown,
    label: NodeId,
    pub(super) layer: NodeId,
    pub(super) options: Vec<NodeId>,
}

impl Widgets {
    pub(super) fn mount_menu(
        &mut self,
        tree: &mut UiTree,
        id: NodeId,
        mut config: Dropdown,
    ) -> Result<Menu, TreeError> {
        config.selected = config
            .selected
            .filter(|&index| index < config.options.len());
        let label = text_child(tree, id, SmolStr::default())?;
        tree.set_cursor(id, Some(CursorIcon::Pointer));
        let layer = spawn(
            tree,
            Some(id),
            NodeKind::Box,
            column().with(|style| {
                style.display = Display::None;
                (style.overflow_x, style.overflow_y) = (Overflow::Scroll, Overflow::Scroll);
            }),
        )?;
        tree.set_semantics(
            layer,
            Some(SemanticsNode::new(SemanticsRole::ListBox).with(|node| {
                node.size_of_set = Some(config.options.len());
            })),
        );
        let mut options = Vec::with_capacity(config.options.len());
        for (index, text) in config.options.iter().enumerate() {
            let option = focus_label(tree, layer, text.clone())?;
            tree.set_semantics(
                option,
                Some(SemanticsNode::new(SemanticsRole::Option).with(|node| {
                    node.label = Some(text.clone());
                    node.actions = SemanticsActions::ACTIVATE;
                    node.position_in_set = Some(index + 1);
                    node.size_of_set = Some(config.options.len());
                })),
            );
            self.targets.insert(option, Target::Option(id, index));
            options.push(option);
        }
        roving(tree, layer, &options, true);
        Ok(Menu {
            config,
            label,
            layer,
            options,
        })
    }

    pub fn dropdown_layer(&self, id: NodeId) -> Option<NodeId> {
        match self.controls.get(&id)? {
            Control::Menu(menu) => Some(menu.layer),
            _ => None,
        }
    }

    pub(super) fn sync_dropdown_semantics(&self, tree: &mut UiTree) {
        let open = tree.layers().paint_order().filter_map(|layer| {
            let id = layer.anchor?;
            (self.dropdown_layer(id) == Some(layer.root)).then_some(id)
        });
        // Closing a placed layer dirties its owner when it rejoins the layout tree.
        let closed = tree.dirty_nodes().iter().copied().filter(|&id| {
            self.dropdown_layer(id).is_some_and(|layer| {
                !tree.layers().contains(layer)
                    && tree
                        .authored_semantics(id)
                        .is_some_and(|sem| sem.flags.contains(SemanticsFlags::EXPANDED))
            })
        });
        let owners: Vec<_> = open.chain(closed).collect();
        for id in owners {
            if let Some(Control::Menu(menu)) = self.controls.get(&id) {
                menu.sync_popup_semantics(tree, id);
            }
        }
    }
}

impl Menu {
    pub(super) fn sync_popup_semantics(&self, tree: &mut UiTree, id: NodeId) {
        let open = tree.layers().contains(self.layer);
        let active = tree.focused().filter(|&focused| {
            open && tree.parent(focused) == Some(self.layer)
                && tree
                    .authored_semantics(focused)
                    .is_some_and(|sem| sem.role == SemanticsRole::Option)
        });
        if let Some(node) = tree.authored_semantics(id)
            && (node.active_descendant != active
                || node.flags.contains(SemanticsFlags::EXPANDED) != open)
        {
            let mut node = node.clone();
            node.active_descendant = active;
            node.flags.set(SemanticsFlags::EXPANDED, open);
            tree.set_semantics(id, Some(node));
        }
    }

    pub(super) fn show(&self, tree: &mut UiTree, id: NodeId) {
        let text = self
            .config
            .selected
            .and_then(|index| self.config.options.get(index))
            .cloned()
            .unwrap_or_default();
        let _ = tree.set_text(self.label, text.clone());
        if let Some(mut node) = tree.authored_semantics(id).cloned() {
            node.value = Some(text);
            node.actions.insert(SemanticsActions::ACTIVATE);
            node.has_popup = Some(HasPopup::ListBox);
            if !node.controls.contains(&self.layer) {
                node.controls.push(self.layer);
            }
            tree.set_semantics(id, Some(node));
        }
        for (index, &option) in self.options.iter().enumerate() {
            tree.set_pseudo_state(
                option,
                PseudoState::SELECTED,
                Some(index) == self.config.selected,
            );
        }
    }

    pub(super) fn open(&self, tree: &mut UiTree, root: NodeId, id: NodeId, seat: SeatId) -> bool {
        if tree.layers().contains(self.layer) {
            return tree.close_layer(self.layer);
        }
        let Some(anchor) = tree.visual_bounds(id) else {
            return false;
        };
        let viewport = tree.bounds(root).unwrap_or_default();
        if self.options.is_empty() || viewport.width <= 0.0 || viewport.height <= 0.0 {
            return false;
        }
        let row_height = anchor.height.max(1.0);
        let Some(mut style) = tree.style(self.layer).cloned() else {
            return false;
        };
        style.display = Display::Flex;
        style.width = Length::Px(anchor.width);
        style.height = Length::Auto;
        let _ = tree.set_style(self.layer, style);
        for &option in &self.options {
            if let Some(mut style) = tree.style(option).cloned() {
                style.height = Length::Px(row_height);
                style.flex_shrink = 0.0;
                let _ = tree.set_style(option, style);
            }
        }
        if tree
            .open_layer(
                root,
                Layer::new(self.layer, LayerKind::Menu).with(|layer| {
                    layer.anchor = Some(id);
                    layer.placement = Some(Placement::default());
                    layer.light_dismiss = true;
                    layer.block_shortcuts = true;
                    layer.hide_on_close = true;
                }),
            )
            .is_err()
        {
            return false;
        }
        let first = RovingFocus::step(
            &self.options,
            None,
            FocusStep {
                direction: FocusDirection::Forward,
                wrap: true,
            },
        );
        if let Some(option) = self
            .config
            .selected
            .and_then(|index| self.options.get(index).copied())
            .or(first)
        {
            let _ = tree.set_focus_for_seat(root, seat, option);
        }
        true
    }
}
