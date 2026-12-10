use std::sync::Arc;

use fret_base::{BaseRuntime, ControlEvent, ControlInput};
use fret_core::{
    ChangeSource, DispatchOptions, Modifiers, NodeId, PointerId, PseudoState, SeatId, UiTree,
    behaviors::{Animation, PlacementSide, PlacementTarget},
    input::{PointerPhase, ScrollPhase},
    layout::{LayoutPass, ViewportMetrics},
};
use fret_data::{DataStore, parse_blueprint, patch::MountedBlueprint};

const SOURCE: &str = r#"
@fret(1)

template MenuChain {
    box {
        width: 400px
        height: 160px
        flex-direction: "column"
        menu &first {
            key: "first"
            height: 24px
            flex-shrink: 0
            box &first_trigger @part(trigger) {
                key: "first_trigger"
                width: 72px
                height: 24px
                aria-label: "File"
            }
            box &first_panel @part(content) {
                key: "first_panel"
                width: 72px
                height: 48px
                flex-direction: "column"
                menu &second @part(entry) {
                    key: "second"
                    box &second_trigger @part(trigger) {
                        key: "second_trigger"
                        width: 72px
                        height: 24px
                        aria-label: "Recent"
                    }
                    box &second_panel @part(content) {
                        key: "second_panel"
                        width: 72px
                        height: 48px
                        flex-direction: "column"
                        menu &third @part(entry) {
                            key: "third"
                            box &third_trigger @part(trigger) {
                                key: "third_trigger"
                                width: 72px
                                height: 24px
                                aria-label: "Projects"
                            }
                            box &third_panel @part(content) {
                                key: "third_panel"
                                width: 72px
                                height: 48px
                                menu_item &leaf @part(entry) {
                                    key: "leaf"
                                    width: 72px
                                    height: 24px
                                    aria-label: "Open"
                                }
                            }
                        }
                    }
                }
            }
        }
        scroll_view &scroller {
            key: "scroller"
            width: 400px
            height: 136px
            scroll-axis: "vertical"
            focusable: false
            box &scroll_content {
                key: "scroll_content"
                width: 400px
                height: 360px
                flex-shrink: 0
            }
        }
    }
}
"#;

struct MenuChain {
    tree: UiTree,
    controls: BaseRuntime,
    store: DataStore,
    mount: MountedBlueprint,
}

impl MenuChain {
    fn open() -> Self {
        let mut tree = UiTree::new();
        let mut controls = BaseRuntime::default();
        let mut store = DataStore::new();
        let mount = controls
            .mount(
                &mut tree,
                &mut store,
                parse_blueprint(SOURCE).unwrap(),
                "MenuChain",
                Default::default(),
            )
            .unwrap();
        let mut chain = Self {
            tree,
            controls,
            store,
            mount,
        };
        chain.layout();
        for trigger in ["first_trigger", "second_trigger", "third_trigger"] {
            chain.activate(trigger);
            chain.layout();
        }
        assert!(
            chain
                .panels()
                .iter()
                .all(|&panel| chain.tree.layers().contains(panel))
        );
        chain
    }

    fn node(&self, key: &str) -> NodeId {
        self.mount
            .live_nodes()
            .find(|&node| self.tree.key(node) == Some(key))
            .unwrap_or_else(|| panic!("missing {key}"))
    }

    fn panels(&self) -> [NodeId; 3] {
        ["first_panel", "second_panel", "third_panel"].map(|key| self.node(key))
    }

    fn layout(&mut self) {
        self.controls
            .flush(&mut self.tree, &mut self.store, &mut self.mount)
            .unwrap();
        self.tree
            .layout(LayoutPass::new(ViewportMetrics::new([400.0, 160.0])));
        self.controls.sync_layout(&mut self.tree);
    }

    fn activate(&mut self, key: &str) {
        let target = self.node(key);
        let _ = self.controls.handle(
            &mut self.tree,
            &mut self.store,
            self.mount.root(),
            ControlInput {
                target,
                seat: SeatId::PRIMARY,
                source: ChangeSource::Keyboard,
                event: ControlEvent::Activate,
            },
        );
    }
}

#[test]
fn selecting_a_leaf_plays_each_exit_while_unmount_terminates_them() {
    for unmount in [false, true] {
        let mut chain = MenuChain::open();
        let [first, second, third] = chain.panels();
        for (panel, duration) in [(first, 0.25), (second, 0.5), (third, 1.0)] {
            chain.tree.set_exit_animation(
                panel,
                Some(Arc::new(Animation {
                    duration,
                    ..Animation::default()
                })),
            );
        }
        chain.activate("leaf");
        chain.layout();
        for panel in [first, second, third] {
            assert!(chain.tree.layers().contains(panel));
            assert!(
                chain
                    .tree
                    .pseudo_state(panel)
                    .contains(PseudoState::EXITING)
            );
        }
        if unmount {
            chain
                .controls
                .unmount(&mut chain.tree, &mut chain.store, &mut chain.mount);
        } else {
            for (dt, presented) in [
                (0.3, [false, true, true]),
                (0.3, [false, false, true]),
                (0.5, [false; 3]),
            ] {
                let _ = chain.tree.tick_animations(dt);
                chain.layout();
                assert_eq!(
                    [first, second, third].map(|panel| chain.tree.layers().contains(panel)),
                    presented
                );
            }
        }
        for panel in [first, second, third] {
            assert!(!chain.tree.layers().contains(panel));
            assert!(!chain.tree.animation_running(panel));
        }
    }
}

#[test]
fn wheel_in_middle_submenu_gap_preserves_the_open_chain() {
    assert_wheel_stays_in_menu_chain(PlacementSide::Right);
    assert_wheel_stays_in_menu_chain(PlacementSide::Left);
}

fn assert_wheel_stays_in_menu_chain(expected_side: PlacementSide) {
    let mut chain = MenuChain::open();
    let surface = chain.mount.root();
    let panels = chain.panels();
    if expected_side == PlacementSide::Left {
        let mut first = chain
            .tree
            .surface_layers(surface)
            .find(|layer| layer.root == panels[0])
            .unwrap();
        first.placement_target = Some(PlacementTarget::Point([320.0, 32.0]));
        assert!(chain.tree.update_open_layer(surface, first).unwrap());
        let mut third = chain
            .tree
            .surface_layers(surface)
            .find(|layer| layer.root == panels[2])
            .unwrap();
        third.placement.as_mut().unwrap().side = PlacementSide::Left;
        assert!(chain.tree.update_open_layer(surface, third).unwrap());
    }
    let mut middle = chain
        .tree
        .surface_layers(surface)
        .find(|layer| layer.root == panels[1])
        .unwrap();
    let placement = middle.placement.as_mut().unwrap();
    placement.side = PlacementSide::Right;
    placement.gap = 28.0;
    middle.dismiss_on_wheel = true;
    assert!(chain.tree.update_open_layer(surface, middle).unwrap());
    chain.layout();
    assert_eq!(
        chain.tree.layer_placement(panels[1]).unwrap().side,
        expected_side
    );

    let trigger = chain.node("second_trigger");
    let trigger_bounds = chain.tree.visual_bounds(trigger).unwrap();
    let panel_bounds = chain.tree.visual_bounds(panels[1]).unwrap();
    let (anchor_x, panel_x) = if expected_side == PlacementSide::Left {
        (trigger_bounds.x + 1.0, panel_bounds.x + panel_bounds.width)
    } else {
        (
            trigger_bounds.x + trigger_bounds.width - 1.0,
            panel_bounds.x,
        )
    };
    let aim = [anchor_x, trigger_bounds.y + 12.0];
    let gap = [anchor_x.midpoint(panel_x), aim[1]];
    assert_eq!(chain.tree.hit_test(surface, gap), None);
    let scroller = chain.node("scroller");
    let scroll_content = chain.node("scroll_content");
    let filter = |node, _| node != scroll_content;
    let options = DispatchOptions {
        hit_filter: Some(&filter),
        ..Default::default()
    };
    for (phase, point, target) in [
        (PointerPhase::Move([0.0; 2]), aim, Some(trigger)),
        (PointerPhase::Move([0.0; 2]), gap, Some(trigger)),
        (
            PointerPhase::Wheel([0.0, 28.0], Modifiers::default()),
            gap,
            None,
        ),
        (
            PointerPhase::TrackpadScroll([0.0; 2], Modifiers::default(), ScrollPhase::Started),
            gap,
            None,
        ),
        (
            PointerPhase::TrackpadScroll([0.0, 16.0], Modifiers::default(), ScrollPhase::Moved),
            gap,
            None,
        ),
        (
            PointerPhase::TrackpadScroll([0.0; 2], Modifiers::default(), ScrollPhase::Ended),
            gap,
            None,
        ),
    ] {
        let response = chain.controls.dispatch(
            &mut chain.tree,
            &mut chain.store,
            surface,
            phase.at(PointerId::Mouse, point),
            options,
        );
        assert!(response.consumed);
        assert_eq!(response.target, target);
        assert_eq!(chain.tree.scroll_offset(scroller), [0.0; 2]);
    }
    chain.layout();
    assert!(chain.tree.pointer_hovers(PointerId::Mouse, trigger));
    assert!(
        panels
            .iter()
            .all(|&panel| chain.tree.layers().contains(panel))
    );
}
