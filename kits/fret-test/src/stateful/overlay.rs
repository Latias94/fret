use fret_core::{
    FocusMode, NodeId, NodeKind, NodeStyle, Transform2d,
    behaviors::{Layer, LayerKind, Placement, PlacementSize},
    layout::{Length, Position},
};

use super::Observations;
use crate::FretTester;

pub(super) struct Overlay {
    pub(super) anchor: NodeId,
    pub(super) popup: NodeId,
    hide: bool,
    at_anchor: bool,
    open: bool,
    matched_width: Option<f32>,
    resized: bool,
}

impl Overlay {
    pub(super) fn open(
        ui: &mut FretTester,
        hide: bool,
        autofocus: bool,
        match_width: bool,
    ) -> Self {
        let root = ui.root();
        let style = NodeStyle::default().with(|style| {
            style.position = Position::Absolute;
            style.inset.start = Length::Px(168.0);
            style.inset.top = Length::Px(8.0);
            style.width = Length::Px(16.0);
            style.height = Length::Px(16.0);
            style.focus_mode = FocusMode::All;
        });
        let anchor = ui
            .tree
            .spawn_child(root, NodeKind::Box, style.clone())
            .unwrap();
        let popup = ui.tree.spawn(
            NodeKind::Text("Menu".into()),
            style.with(|style| {
                if match_width {
                    style.width = Length::Px(32.0);
                }
            }),
        );
        ui.layout();
        if autofocus {
            assert!(ui.tree.set_focus_in(root, anchor));
        }
        let kind = if autofocus {
            LayerKind::Menu
        } else {
            LayerKind::HoverCard
        };
        ui.tree
            .open_layer(
                root,
                Layer::new(popup, kind).with(|layer| {
                    layer.anchor = Some(anchor);
                    layer.placement = Some(Placement::default());
                    layer
                        .placement_size
                        .set(PlacementSize::MATCH_ANCHOR_WIDTH, match_width);
                    layer.hide_when_detached = hide;
                    layer.initial_focus = autofocus.then_some(popup);
                }),
            )
            .unwrap();
        if autofocus {
            assert_eq!(ui.tree.focused(), Some(popup), "menu initial focus");
        }
        Self {
            anchor,
            popup,
            hide,
            at_anchor: true,
            open: true,
            matched_width: match_width.then_some(16.0),
            resized: false,
        }
    }

    pub(super) fn resize_anchor(&mut self, ui: &mut FretTester, width: u8) {
        let width = 24.0 + f32::from(width % 40);
        if self.at_anchor && self.matched_width.is_some_and(|current| current != width) {
            ui.tree
                .node_mut(self.anchor)
                .unwrap()
                .edit_style(|style| {
                    style.width = Length::Px(width);
                })
                .unwrap();
            self.matched_width = Some(width);
            self.resized = true;
        }
    }

    pub(super) fn displace(&mut self, ui: &mut FretTester, detach: bool) -> bool {
        if !self.at_anchor {
            return false;
        }
        self.at_anchor = false;
        if detach {
            ui.tree.detach_subtree(self.anchor).unwrap();
        } else {
            ui.tree
                .node_mut(self.anchor)
                .unwrap()
                .set_transform(Transform2d {
                    translate: [1_000.0, 0.0],
                    ..Default::default()
                })
                .unwrap();
        }
        self.open = !self.hide;
        assert!(
            ui.tree.kind(self.anchor).is_some(),
            "clipped or detached anchor must stay live"
        );
        true
    }

    pub(super) fn delete(&mut self, ui: &mut FretTester) -> bool {
        let focused = ui.tree.focused();
        let was_open = ui.tree.layers().contains(self.popup);
        if !ui.tree.remove_subtree(self.anchor) {
            return false;
        }
        self.open = false;
        self.at_anchor = false;
        assert!(
            !ui.tree.layers().contains(self.popup),
            "deleted anchor left its overlay open"
        );
        if [Some(self.anchor), Some(self.popup)].contains(&focused) {
            let fallback = ui.tree.focused().expect("eligible overlay focus recovery");
            assert_ne!(fallback, self.popup, "focus stayed in retired overlay");
        } else {
            assert_eq!(
                ui.tree.focused(),
                focused,
                "non-focusing layer stole focus on deletion"
            );
        }
        was_open
    }

    pub(super) fn check(&mut self, ui: &FretTester, observed: &mut Observations) {
        assert_eq!(
            ui.tree.layer_surface(self.popup),
            self.open.then_some(ui.root()),
            "overlay anchor policy"
        );
        assert_eq!(
            ui.tree.layer_placement(self.popup).is_some(),
            self.open,
            "settled overlay placement"
        );
        if let Some(width) = self.matched_width.filter(|_| self.open) {
            assert_eq!(
                ui.tree.visual_bounds(self.anchor).unwrap().width,
                width,
                "overlay anchor width"
            );
            assert_eq!(
                ui.tree.local_bounds(self.popup).unwrap().width,
                width,
                "overlay did not match its anchor width"
            );
            observed.overlay_anchor_width_resizes += usize::from(std::mem::take(&mut self.resized));
        }
    }
}
