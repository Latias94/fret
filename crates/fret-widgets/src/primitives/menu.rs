use fret_core::behaviors::{Layer, LayerKind, PlacementSide, RovingFocus, compute_placement};
use fret_core::input::CursorIcon;
use fret_core::layout::{Display, EdgeInsets, Length, Overflow, Position};
use fret_core::semantics::SemanticsRole;
use fret_core::{NodeId, NodeKind, NodeStyle, PathId, PseudoState, TreeError, UiTree};
use smol_str::SmolStr;

use super::{
    Control, Target, Widgets, column, focus_label, roving, set_semantics, spawn, text_child,
};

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
        tree.set_cursor(id, CursorIcon::Pointer);
        let layer = spawn(
            tree,
            Some(id),
            NodeKind::Box,
            NodeStyle {
                display: Display::None,
                position: Position::Absolute,
                overflow: Overflow::Scroll,
                ..column()
            },
        )?;
        let mut options = Vec::with_capacity(config.options.len());
        for (index, text) in config.options.iter().enumerate() {
            let option = focus_label(tree, layer, text.clone())?;
            set_semantics(tree, option, SemanticsRole::Option, Some(text.clone()));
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
}

impl Menu {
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

    pub(super) fn open(&self, tree: &mut UiTree, root: NodeId, id: NodeId) -> bool {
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
        let size = [
            anchor.width.min(viewport.width),
            (row_height * self.options.len() as f32).min(viewport.height),
        ];
        let (place, _) = compute_placement(anchor, size, viewport, PlacementSide::Below, 0.0);
        let origin = tree.bounds(id).unwrap_or_default();
        let border = tree.style(id).map_or(0.0, |style| style.border_width);
        let Some(mut style) = tree.style(self.layer).cloned() else {
            return false;
        };
        style.display = Display::Flex;
        style.width = Length::Px(place.width);
        style.height = Length::Px(place.height);
        style.inset = EdgeInsets {
            left: Some(Length::Px(place.x - origin.x - border)),
            top: Length::Px(place.y - origin.y - border),
            ..Default::default()
        };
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
                Layer {
                    root: self.layer,
                    kind: LayerKind::Menu,
                    anchor: Some(id),
                    light_dismiss: true,
                    block_shortcuts: true,
                    hide_on_close: true,
                },
            )
            .is_err()
        {
            return false;
        }
        let first = RovingFocus::step(&self.options, None, false, true);
        tree.set_focus(
            self.config
                .selected
                .map(|index| self.options[index])
                .or(first),
        );
        true
    }
}
