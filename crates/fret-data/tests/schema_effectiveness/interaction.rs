use fret_core::{
    ActiveInputDevice, DragEffect, InputEvent, NavDirection, NodeKind, PointerButton, PointerId,
    SeatId, UiAction,
    behaviors::{LayerKind, PlacementAlign, PlacementSide, PlacementSize, PlacementTarget},
    input::{DragKindId, DropZone, PointerPhase},
};
use fret_data::{DataStore, UiValue, patch::MountOptions};
use fret_render::{Color, Rect};

use super::super::{Coverage, Fixture};

pub(crate) fn check(coverage: &mut Coverage) {
    visual_parts(coverage);
    focus_scope(coverage);
    navigation(coverage);
    layers(coverage);
    drag(coverage);
}

fn confirm() -> InputEvent {
    InputEvent::Confirm {
        device: ActiveInputDevice::Gamepad,
        seat: SeatId::PRIMARY,
    }
}

fn navigate(direction: NavDirection) -> InputEvent {
    InputEvent::Navigate {
        direction,
        device: ActiveInputDevice::Gamepad,
        seat: SeatId::PRIMARY,
    }
}

fn focus_scope(coverage: &mut Coverage) {
    coverage.general(&[
        "focus-scope",
        "forward-focus",
        "return-focus",
        "trap-pointer",
        "clear-text",
    ]);
    let mut scene = Fixture::new(
        r##"
        @fret(1)

        template Main {
            button &opener {
                key: "opener"
                value: "Outside"
                width: 50px
                height: 20px
            }
            box &scope {
                key: "scope"
                focus-scope: true
                forward-focus: "#field"
                width: 160px
                height: 40px
                button &clear {
                    key: "clear"
                    value: "Clear"
                    clear-text: "#field"
                    width: 60px
                    height: 20px
                }
                text_input &field {
                    key: "field"
                    value: "Draft"
                    width: 70px
                    height: 20px
                }
            }
        }
    "##,
    );
    scene.layout();
    let scope = scene.find("scope");
    let editor = scene.find("field");
    assert_eq!(scene.tree.navigation_scope(editor), scope, "focus-scope");
    assert!(scene.tree.set_focus_in(scene.root(), scope));
    assert_eq!(scene.tree.focused(), Some(editor), "forward-focus");
    assert_eq!(scene.tree.text_edit(editor).unwrap().draft(), "Draft");
    assert!(scene.tree.set_focus_in(scene.root(), scene.find("clear")));
    assert!(scene.dispatch(confirm()).consumed);
    assert_eq!(scene.tree.focused(), Some(editor), "clear-text");
    assert_eq!(
        scene.tree.text_edit(editor).unwrap().draft(),
        "",
        "clear-text"
    );

    let mut scene = Fixture::new(
        r##"
        @fret(1)

        template Main {
            button &opener {
                key: "opener"
                value: "Outside"
                width: 50px
                height: 20px
            }
            box &scope {
                key: "scope"
                trap-pointer: true
                return-focus: "#opener"
                button &child {
                    key: "child"
                    value: "Inside"
                    width: 50px
                    height: 20px
                }
            }
        }
    "##,
    );
    scene.layout();
    let opener = scene.find("opener");
    assert_eq!(scene.tree.hit_test(scene.root(), [5.0, 5.0]), Some(opener));
    assert!(scene.tree.set_focus_in(scene.root(), scene.find("child")));
    assert_eq!(
        scene.tree.hit_test(scene.root(), [5.0, 5.0]),
        None,
        "trap-pointer"
    );
    scene.tree.set_focus_scope(scene.find("scope"), None);
    assert_eq!(scene.tree.focused(), Some(opener), "return-focus");
}

fn visual_parts(coverage: &mut Coverage) {
    coverage.general(&["visual-from"]);
    let scene = Fixture::new(
        r#"
        @fret(1)

        template Main {
            button &source {
                selected: true
            }
            text &target @visual-from(&source, selected) {
                key: "target"
                value: "Decorative"
            }
        }
    "#,
    );
    assert_eq!(
        scene
            .tree
            .state_attr(scene.find("target"), "data-visual-selected"),
        Some("true")
    );
}

fn navigation(coverage: &mut Coverage) {
    for (name, direction, (left, top)) in [
        ("nav-up", NavDirection::Up, (80, 120)),
        ("nav-down", NavDirection::Down, (80, 40)),
        ("nav-left", NavDirection::Left, (120, 80)),
        ("nav-right", NavDirection::Right, (40, 80)),
        ("nav-up-left", NavDirection::UpLeft, (120, 120)),
        ("nav-up-right", NavDirection::UpRight, (40, 120)),
        ("nav-down-left", NavDirection::DownLeft, (120, 40)),
        ("nav-down-right", NavDirection::DownRight, (40, 40)),
    ] {
        coverage.general(&[name]);
        let mut scene = Fixture::new(&format!(
            r##"
@fret(1)

template Main {{
    button &from {{
        key: "from"
        {name}: "#destination"
        position: "absolute"
        inset-left: 80px
        inset-top: 80px
        width: 20px
        height: 20px
    }}
    button &destination {{
        key: "destination"
        position: "absolute"
        inset-left: {left}
        inset-top: {top}
        width: 20px
        height: 20px
    }}
}}
        "##
        ));
        scene.layout();
        assert!(scene.tree.set_focus_in(scene.root(), scene.find("from")));
        assert!(scene.dispatch(navigate(direction)).consumed, "{name}");
        assert_eq!(
            scene.tree.focused(),
            Some(scene.find("destination")),
            "{name}"
        );
    }

    coverage.general(&["nav-trap"]);
    let mut scene = Fixture::new(
        r#"
        @fret(1)

        template Main {
            box {
                focus-scope: true
                nav-trap: "horizontal"
                button &inside {
                    key: "inside"
                    width: 20px
                    height: 20px
                }
            }
            button &right {
                position: "absolute"
                inset-left: 60px
                width: 20px
                height: 20px
            }
            button &below {
                key: "below"
                position: "absolute"
                inset-top: 60px
                width: 20px
                height: 20px
            }
        }
    "#,
    );
    scene.layout();
    let inside = scene.find("inside");
    assert!(scene.tree.set_focus_in(scene.root(), inside));
    assert!(scene.dispatch(navigate(NavDirection::Right)).consumed);
    assert_eq!(scene.tree.focused(), Some(inside), "nav-trap horizontal");
    assert!(scene.dispatch(navigate(NavDirection::Down)).consumed);
    assert_eq!(
        scene.tree.focused(),
        Some(scene.find("below")),
        "nav-trap leaves vertical navigation available"
    );
}

fn layers(coverage: &mut Coverage) {
    let style_layer = |name, value| {
        coverage.general(&[name]);
        Fixture::styled("box", r#"layer: "popover""#, name, value)
    };
    let layer = |scene: &Fixture| scene.tree.surface_layers(scene.root()).next().unwrap();
    observe_fields!(style_layer, layer;
        "placement-size": r#""match-anchor-width""# => placement_size = PlacementSize::MATCH_ANCHOR_WIDTH;
        "hide-when-detached": "false" => hide_when_detached = false;
        "safe-corridor": "true" => safe_corridor = true;
        "dismiss-on-escape": "false" => dismiss_on_escape = false;
        "dismiss-on-backdrop": "false" => dismiss_on_backdrop = false;
        "dismiss-on-blur": "false" => dismiss_on_blur = false;
        "dismiss-on-wheel": "true" => dismiss_on_wheel = true;
        "sloppy-outside-press": "true" => outside_press = fret_core::behaviors::OutsidePressPolicy::Sloppy;
        "block-shortcuts": "true" => block_shortcuts = true;
        "click-through-dismiss": "true" => click_through_dismiss = true;
    );

    coverage.general(&[
        "layer",
        "open",
        "anchor",
        "placement",
        "placement-inset",
        "placement-point",
        "scrim-color",
        "interactive-tooltip",
    ]);
    let mut scene = Fixture::new(
        r##"
        @fret(1)

        style (.popover) {
            layer: "popover"
            anchor: "#anchor"
            placement: "right-end"
        }
        style (.top) {
            placement: "viewport-top"
            placement-inset: 7
            scrim-color: #804020
        }
        template Main {
            button &anchor {
                key: "anchor"
                width: 30px
                height: 20px
            }
            box &popover {
                key: "popover"
                class: "popover"
                open: show
            }
            box &top {
                key: "top"
                layer: "modal"
                class: "top"
                open: show
            }
        }
    "##,
    );
    assert_eq!(scene.tree.surface_layers(scene.root()).count(), 0, "open");
    scene.set("show", true);
    let layer = |key| {
        scene
            .tree
            .surface_layers(scene.root())
            .find(|layer| layer.root == scene.find(key))
            .unwrap_or_else(|| panic!("missing layer {key}"))
    };
    let popover = layer("popover");
    assert_eq!(popover.kind, LayerKind::Popover, "layer");
    assert_eq!(popover.anchor, Some(scene.find("anchor")), "anchor");
    let placement = popover.placement.unwrap();
    assert_eq!(
        (placement.side, placement.align),
        (PlacementSide::Right, PlacementAlign::End),
        "placement"
    );
    let modal = layer("top");
    assert_eq!(
        modal.placement_target,
        Some(PlacementTarget::ViewportTop(7.0)),
        "placement-inset"
    );
    assert_eq!(
        modal.scrim_color,
        Color::from_srgb8(128, 64, 32, 255),
        "scrim-color"
    );
    let mut store = DataStore::new();
    let point = store.path("point");
    assert!(store.set(point, UiValue::Vec2([20.0, 30.0])));
    let scene = Fixture::mount(
        r#"
        @fret(1)

        style (box) {
            placement: "point"
            placement-point: point
            interactive-tooltip: true
        }
        template Main {
            box {
                layer: "tooltip"
            }
        }
        "#,
        store,
        &[],
        MountOptions::default(),
    );
    let tooltip = scene.tree.surface_layers(scene.root()).next().unwrap();
    assert_eq!(
        tooltip.placement_target,
        Some(PlacementTarget::Point([20.0, 30.0])),
        "placement-point"
    );
    assert!(tooltip.occlude, "interactive-tooltip");
}

fn drag(coverage: &mut Coverage) {
    coverage.general(&[
        "draggable",
        "drag-kind",
        "drag-handle",
        "drag-effect",
        "drag-preview",
        "drop-kinds",
        "drop-zones",
        "drop-allow-ui-descendant",
        "on-drag-start",
        "on-drag-end",
        "on-drag-cancel",
        "on-drop",
    ]);
    let mut scene = Fixture::new(
        r##"
        @fret(1)

        action cancelled() = "cancelled"
        action dropped() = "dropped"
        action ended() = "ended"
        action started() = "started"
        template Main {
            box {
                draggable: enabled
                drag-kind: 17
                drag-handle: 51
                drag-effect: "copy"
                drag-preview: "#ghost"
                on drag_start => emit started()
                on drag_end => emit ended()
                on drag_cancel => emit cancelled()
                width: 160px
                height: 80px
                box &ghost {
                    position: "absolute"
                    inset-left: 25px
                    inset-top: 10px
                    width: 22px
                    height: 16px
                }
                box &target {
                    key: "target"
                    position: "absolute"
                    inset-left: 60px
                    width: 100px
                    height: 80px
                    drop-kinds: accepted
                    drop-zones: "vertical-inset"
                    drop-allow-ui-descendant: true
                    on drop => emit dropped()
                }
            }
        }
    "##,
    );
    scene.set("enabled", true);
    scene.set("accepted", 17_i64);
    scene.layout();
    let primary = PointerButton::Primary;
    let start = |scene: &mut Fixture| {
        let _ = scene.dispatch(PointerPhase::Down(primary).at(PointerId::Mouse, [5.0, 5.0]));
        let _ = scene.dispatch(PointerPhase::Move([65.0, 15.0]).at(PointerId::Mouse, [70.0, 20.0]));
    };
    start(&mut scene);
    let payload = scene.tree.drag_session().unwrap().payload();
    assert_eq!(payload.kind, DragKindId(17), "drag-kind");
    assert_eq!(payload.handles.as_slice(), [51], "drag-handle");
    assert_eq!(payload.effect, DragEffect::Copy, "drag-effect");
    let preview = scene.tree.surface_layers(scene.root()).next().unwrap().root;
    assert_eq!(scene.tree.kind(preview), Some(&NodeKind::Box));
    assert_eq!(
        scene.tree.visual_bounds(preview),
        Some(Rect::new(78.0, 28.0, 22.0, 16.0)),
        "drag-preview"
    );
    let target = scene.find("target");
    assert_eq!(
        scene.tree.drag_over(),
        Some((target, DropZone::Inside)),
        "drop-allow-ui-descendant"
    );
    let _ = scene.dispatch(PointerPhase::Up(primary).at(PointerId::Mouse, [70.0, 65.0]));
    let actions = scene
        .store
        .publish_frame(&mut scene.tree, [])
        .unwrap()
        .into_actions()
        .collect::<Vec<_>>();
    assert!(actions.iter().any(|action| matches!(action, UiAction::DragDrop { target: node, zone: DropZone::After, .. } if *node == target)), "drop-zones: {actions:?}");
    let triggers = |scene: &Fixture, actions: &[UiAction]| -> Vec<String> {
        actions
            .iter()
            .filter_map(|action| match action {
                UiAction::Trigger { action, .. } => scene
                    .store
                    .action_interner()
                    .resolve(*action)
                    .map(str::to_owned),
                _ => None,
            })
            .collect()
    };
    assert_eq!(triggers(&scene, &actions), ["started", "dropped", "ended"]);

    scene.set("accepted", 99_i64);
    start(&mut scene);
    assert!(scene.tree.drag_over().is_none(), "drop-kinds");
    let _ = scene.dispatch(InputEvent::WindowFocus(false));
    let actions = scene
        .store
        .publish_frame(&mut scene.tree, [])
        .unwrap()
        .into_actions()
        .collect::<Vec<_>>();
    assert_eq!(triggers(&scene, &actions), ["started", "cancelled"]);

    scene.set("enabled", false);
    let _ = scene.dispatch(InputEvent::WindowFocus(true));
    start(&mut scene);
    assert!(scene.tree.drag_session().is_none(), "draggable");
}
