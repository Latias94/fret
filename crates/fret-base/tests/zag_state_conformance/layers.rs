use fret_base::{EditKey, WriteOutcome, WriteRejection};
use fret_core::{
    EditPhase, InputRoutePolicy, InputRoutingVerdict, KeyCode, PointerId, PseudoState, UiAction,
    WakeDemand,
    behaviors::{LayerKind, PlacementSide},
    input::PointerPhase,
    layout::Length,
};

use super::Scene;

const HOVER: &str = r#"@fret(1)
extern disabled_trigger: Bool
extern replace_trigger: Bool
extern shown: Bool
action change_open(Bool) = "change_open"
template Main {
    box { width: 320px; height: 240px
        @KIND@ { key: "overlay"; delay-ms: 20; placement-gap: 28
            width: 96px; height: 28px; position: "absolute"; inset-left: 55px; inset-top: 130px
            @SETTINGS@
            if (!replace_trigger) {
                button @part(trigger) { key: "trigger"; width: 96px; height: 28px; disabled: disabled_trigger }
            }
            if (replace_trigger) {
                button @part(trigger) { key: "replacement"; width: 96px; height: 28px }
            }
            box @part(content) { key: "panel"; width: 120px; height: 78px
                button @part(close) { key: "close"; width: 70px; height: 24px }
            }
        }
        button { key: "outside"; position: "absolute"; inset-left: 230px; inset-top: 8px; width: 60px; height: 32px }
    }
}
"#;

fn hover(kind: &str, options: &str) -> Scene {
    let mut scene = Scene::new(
        &HOVER.replace("@KIND@", kind).replace("@SETTINGS@", options),
        &[
            ("disabled_trigger", false.into()),
            ("replace_trigger", false.into()),
            ("shown", false.into()),
        ],
    );
    scene.sample_time(0);
    scene
}

fn motion(scene: &mut Scene, ms: u64, key: &str) {
    scene.sample_time(ms);
    scene.pointer(key, PointerPhase::Move([0.0; 2]));
}

fn opening(scene: &Scene) -> Option<u64> {
    scene.tree.layer_open_generation(scene.node("panel"))
}

fn bridge(scene: &Scene) -> [f32; 2] {
    let trigger = scene.tree.visual_bounds(scene.node("trigger")).unwrap();
    let panel = scene.node("panel");
    let popup = scene.tree.visual_bounds(panel).unwrap();
    let y = match scene.tree.layer_placement(panel).unwrap().side {
        PlacementSide::Above => (trigger.y + popup.y + popup.height) * 0.5,
        PlacementSide::Below => (trigger.y + trigger.height + popup.y) * 0.5,
        side => panic!("expected vertical placement, got {side:?}"),
    };
    [trigger.x + trigger.width * 0.5, y]
}

#[test]
fn hover_leave_grace_cancels_on_reentry_and_closes_at_the_new_deadline() {
    for kind in ["tooltip", "hover_card"] {
        let mut scene = hover(kind, "close-delay: 120");
        motion(&mut scene, 0, "trigger");
        assert_eq!(opening(&scene), None);
        assert_eq!(scene.wake(0).deadline_ns(), Some(20_000_000));
        scene.advance_to(20);
        let generation = opening(&scene).unwrap();
        let panel = scene.node("panel");
        let placed = scene.tree.layer_placement(panel).unwrap();
        assert_eq!(placed.side, PlacementSide::Above);

        motion(&mut scene, 30, "outside");
        assert_eq!(opening(&scene), Some(generation));
        assert_eq!(scene.wake(30).deadline_ns(), Some(150_000_000));
        motion(&mut scene, 100, "trigger");
        assert_eq!(scene.wake(100), WakeDemand::Parked);
        scene.advance_to(150);
        assert_eq!(opening(&scene), Some(generation));

        motion(&mut scene, 160, "outside");
        assert_eq!(scene.wake(160).deadline_ns(), Some(280_000_000));
        motion(&mut scene, 180, "panel");
        assert_eq!(scene.wake(180), WakeDemand::Parked);
        let outside = scene.node("outside");
        scene
            .tree
            .set_active_stack_scope(outside, Some(InputRoutePolicy::EngineOnly))
            .unwrap();
        scene.sample_time(210);
        let response = scene.pointer("outside", PointerPhase::Move([0.0; 2]));
        assert_eq!(response.verdict, InputRoutingVerdict::PassToEngine);
        assert!(!response.consumed);
        assert_eq!(scene.wake(210).deadline_ns(), Some(330_000_000));

        scene.sample_time(230);
        let overlay = scene.node("overlay");
        scene
            .tree
            .node_mut(overlay)
            .unwrap()
            .edit_style(|style| style.inset.top = Length::Px(32.0))
            .unwrap();
        scene.layout();
        assert_eq!(
            scene.tree.layer_placement(panel).unwrap().side,
            PlacementSide::Below
        );
        assert_eq!(opening(&scene), Some(generation));
        assert_eq!(scene.wake(230).deadline_ns(), Some(330_000_000));
        let bridge = bridge(&scene);
        scene.sample_time(275);
        scene.send(PointerPhase::Move([0.0; 2]).at(PointerId::Mouse, bridge));
        let wake = scene.wake(275);
        assert!(
            wake.deadline_ns()
                .is_some_and(|deadline| deadline > 330_000_000),
            "{kind} at {bridge:?}: {wake:?}",
        );
        scene.advance_to(330);
        assert_eq!(opening(&scene), Some(generation));
        motion(&mut scene, 350, "outside");
        assert_eq!(scene.wake(350).deadline_ns(), Some(470_000_000));
        scene.advance_to(469);
        assert_eq!(opening(&scene), Some(generation));
        scene.advance_to(470);
        assert_eq!(opening(&scene), None);
        assert_eq!(scene.wake(470), WakeDemand::Parked);
        assert_eq!(
            scene.state("overlay").accepted_value().as_bool(),
            Some(false)
        );
        scene.advance_to(1000);
        assert_eq!(scene.wake(1000), WakeDemand::Parked);
        assert!(scene.actions().is_empty());
    }
}

#[test]
fn hover_grace_releases_deadlines_on_disable_trigger_replacement_and_explicit_close() {
    for kind in ["tooltip", "hover_card"] {
        for end in ["disabled_trigger", "replace_trigger", "escape"] {
            let mut scene = hover(kind, "close-delay: 120");
            motion(&mut scene, 0, "trigger");
            scene.advance_to(20);
            assert!(opening(&scene).is_some());
            motion(&mut scene, 50, "outside");
            assert_eq!(scene.wake(50).deadline_ns(), Some(170_000_000));
            scene.sample_time(60);
            if end == "escape" {
                assert!(scene.key(KeyCode::Escape).consumed);
            } else {
                let path = scene.store.path(end);
                assert!(scene.store.set(path, true.into()));
                scene.flush();
            }
            assert_eq!(opening(&scene), None, "{kind} {end}");
            assert_eq!(scene.wake(60), WakeDemand::Parked, "{kind} {end}");
            scene.advance_to(500);
            assert_eq!(opening(&scene), None);
            assert_eq!(scene.wake(500), WakeDemand::Parked);
            assert!(scene.actions().is_empty());
        }
    }
}

fn hover_receipt(scene: &mut Scene, expected: bool) -> EditKey {
    let actions = scene.actions();
    let [
        action @ UiAction::Trigger {
            payload: Some(value),
            ..
        },
    ] = actions.as_slice()
    else {
        panic!("expected one visibility change, got {actions:?}")
    };
    assert_eq!(value.as_bool(), Some(expected));
    scene.base.edit_key_for_action(action).unwrap()
}

fn accept_hover(scene: &mut Scene, key: EditKey, shown: bool) {
    let path = scene.store.path("shown");
    assert!(scene.store.set(path, shown.into()));
    let revision = scene.store.revision(path).unwrap();
    assert!(scene.base.acknowledge_write(
        &mut scene.tree,
        &mut scene.store,
        key,
        WriteOutcome::Accepted {
            canonical: shown.into(),
            revision,
        }
    ));
    scene.flush();
}

#[test]
fn explicit_hover_close_releases_the_corridor_while_awaiting_the_host() {
    for kind in ["tooltip", "hover_card"] {
        let mut scene = hover(
            kind,
            r#"close-delay: 100; open: shown; on open_change(value) => emit change_open(value)"#,
        );
        motion(&mut scene, 0, "trigger");
        scene.advance_to(20);
        let open = hover_receipt(&mut scene, true);
        accept_hover(&mut scene, open, true);
        let generation = opening(&scene).unwrap();
        motion(&mut scene, 30, "outside");
        assert_eq!(scene.wake(30).deadline_ns(), Some(130_000_000));
        let bridge = bridge(&scene);
        scene.sample_time(50);
        scene.send(PointerPhase::Move([0.0; 2]).at(PointerId::Mouse, bridge));
        assert!(
            scene
                .wake(50)
                .deadline_ns()
                .is_some_and(|ns| ns > 130_000_000)
        );

        scene.sample_time(60);
        assert!(scene.key(KeyCode::Escape).consumed);
        let close = hover_receipt(&mut scene, false);
        assert_eq!(opening(&scene), Some(generation));
        assert_eq!(scene.wake(60), WakeDemand::Parked);
        scene.advance_to(500);
        assert_eq!(opening(&scene), Some(generation));
        assert!(scene.actions().is_empty());
        accept_hover(&mut scene, close, false);
        assert_eq!(opening(&scene), None);
        assert_eq!(scene.wake(500), WakeDemand::Parked);
    }
}

#[test]
fn hover_grace_queues_one_close_per_leave_after_focus_release_and_host_veto() {
    for kind in ["tooltip", "hover_card"] {
        let mut scene = hover(
            kind,
            r#"close-delay: 100; open: shown; on open_change(value) => emit change_open(value)"#,
        );
        motion(&mut scene, 0, "trigger");
        scene.advance_to(20);
        let open = hover_receipt(&mut scene, true);
        accept_hover(&mut scene, open, true);
        let generation = opening(&scene).unwrap();
        let trigger = scene.node("trigger");
        assert!(
            scene
                .tree
                .set_accessibility_focus(scene.mount.root(), trigger)
        );
        motion(&mut scene, 40, "outside");
        assert_eq!(scene.wake(40), WakeDemand::Parked);
        scene.sample_time(50);
        scene.focus("outside");
        scene.layout();
        assert_eq!(scene.wake(50).deadline_ns(), Some(150_000_000));
        scene.advance_to(149);
        assert!(scene.actions().is_empty());
        scene.advance_to(150);
        let close = hover_receipt(&mut scene, false);
        assert_eq!(opening(&scene), Some(generation));
        assert_eq!(scene.wake(150), WakeDemand::Parked);
        assert!(scene.base.acknowledge_write(
            &mut scene.tree,
            &mut scene.store,
            close,
            WriteOutcome::Rejected(WriteRejection {
                code: "busy".into(),
                message: "Keep open".into(),
            })
        ));
        scene.advance_to(500);
        assert_eq!(opening(&scene), Some(generation));
        assert!(scene.actions().is_empty());
        assert_eq!(scene.wake(500), WakeDemand::Parked);

        motion(&mut scene, 550, "trigger");
        motion(&mut scene, 560, "outside");
        scene.advance_to(660);
        let retry = hover_receipt(&mut scene, false);
        assert_ne!(close, retry);
        accept_hover(&mut scene, retry, false);
        assert_eq!(opening(&scene), None);
        assert_eq!(scene.wake(660), WakeDemand::Parked);
        scene.advance_to(1000);
        assert!(scene.actions().is_empty());
    }
}

const DIALOG: &str = r#"@fret(1)
action outside_click() = "outside_click"
template Main {
    box { width: 320px; height: 240px
        dialog { modal: false
            button @part(trigger) { key: "opener"; width: 92px; height: 26px }
            col @part(content) { key: "panel"; width: 140px; height: 84px
                button @part(safe-action) { key: "inside"; width: 90px; height: 28px }
                button @part(close) { key: "close"; width: 90px; height: 28px }
            }
        }
        button { key: "outside"; position: "absolute"; inset-right: 8px; inset-top: 8px;
            width: 60px; height: 30px; on click => emit outside_click()
        }
    }
}
"#;

#[test]
fn nonmodal_dialog_allows_outside_press_and_restores_focus_on_escape() {
    let mut scene = Scene::new(DIALOG, &[]);
    scene.click("opener");
    scene.layout();
    let panel = scene.node("panel");
    let layer = scene
        .tree
        .layers()
        .paint_order()
        .find(|layer| layer.root == panel)
        .unwrap();
    assert_eq!(layer.kind, LayerKind::Popover);
    assert_eq!(layer.scrim_color, fret_render::Color::TRANSPARENT);
    assert_eq!(scene.tree.focused(), Some(scene.node("inside")));
    assert!(
        scene
            .tree
            .set_focus_in(scene.mount.root(), scene.node("outside"))
    );
    assert!(opening(&scene).is_some());
    assert!(
        scene
            .tree
            .set_focus_in(scene.mount.root(), scene.node("inside"))
    );
    assert!(scene.key(KeyCode::Escape).consumed);
    assert_eq!(opening(&scene), None);
    assert_eq!(scene.tree.focused(), Some(scene.node("opener")));

    scene.click("opener");
    scene.layout();
    scene.click("outside");
    assert_eq!(opening(&scene), None);
    assert_eq!(scene.tree.focused(), Some(scene.node("outside")));
    let actions = scene.actions();
    assert!(
        matches!(actions.as_slice(), [UiAction::Trigger { action, source, .. }]
        if *source == scene.node("outside") && scene.store.action_interner().resolve(*action) == Some("outside_click"))
    );
}

#[test]
fn nonmodal_dialog_click_through_activates_outside_toggle_once() {
    let mut scene = Scene::new(
        r#"@fret(1)
        extern checked: Bool
        template Main {
            box { width: 320px; height: 240px
                dialog { modal: false
                    button @part(trigger) { key: "opener"; width: 92px; height: 26px }
                    col @part(content) { key: "panel"; width: 140px; height: 84px
                        button @part(close) { key: "close"; width: 90px; height: 28px }
                    }
                }
                toggle { key: "toggle"; value <=> checked; position: "absolute";
                    inset-right: 8px; inset-top: 8px; width: 60px; height: 30px
                    box @part(trigger) { key: "outside"; width: 60px; height: 30px }
                }
            }
        }
        "#,
        &[("checked", false.into())],
    );
    scene.click("opener");
    scene.layout();
    assert!(opening(&scene).is_some());
    scene.click("outside");
    assert_eq!(opening(&scene), None);
    assert_eq!(scene.tree.focused(), Some(scene.node("outside")));
    let actions = scene.actions();
    assert_eq!(
        actions
            .iter()
            .filter(|action| matches!(
                action,
                UiAction::SetPath {
                    phase: EditPhase::Commit,
                    ..
                }
            ))
            .count(),
        1,
        "expected one toggle commit, got {actions:?}"
    );
}

const POPOVER: &str = r#"@fret(1)
extern shown: Bool
extern auto_focus_enabled: Bool
template Main {
    col { width: 320px; height: 240px
        popover { open <=> shown; auto-focus: auto_focus_enabled
            button @part(trigger) { key: "opener"; width: 112px; height: 26px }
            col @part(content) { key: "panel"; width: 140px; height: 84px
                text_input { key: "inside"; autofocus: true; width: 100px; height: 28px }
                button @part(close) { key: "close"; width: 90px; height: 28px }
            }
        }
        button { key: "outside"; width: 80px; height: 26px }
    }
}
"#;

#[test]
fn popover_auto_focus_opt_out_preserves_the_opening_focus_until_interaction() {
    for prior in ["opener", "outside"] {
        let mut scene = Scene::new(
            POPOVER,
            &[
                ("shown", false.into()),
                ("auto_focus_enabled", false.into()),
            ],
        );
        let shown = scene.store.path("shown");
        let auto_focus_enabled = scene.store.path("auto_focus_enabled");
        scene.focus(prior);
        assert!(scene.store.set(shown, true.into()));
        scene.flush();
        let panel = scene.node("panel");
        assert!(opening(&scene).is_some());
        scene.tree.settle_popover_autofocus(panel);
        assert_eq!(scene.tree.focused(), Some(scene.node(prior)));
        assert!(
            !scene
                .tree
                .pseudo_state(scene.node("inside"))
                .contains(PseudoState::FOCUSED)
        );
        scene.click("inside");
        assert_eq!(scene.tree.focused(), Some(scene.node("inside")));
        assert!(scene.tree.is_text_editing(scene.node("inside")));
        assert!(scene.store.set(shown, false.into()));
        scene.flush();
        assert_eq!(opening(&scene), None);
        assert_eq!(scene.tree.focused(), Some(scene.node(prior)));

        assert!(scene.store.set(auto_focus_enabled, true.into()));
        assert!(scene.store.set(shown, true.into()));
        scene.flush();
        assert_eq!(scene.tree.focused(), Some(scene.node("inside")));
    }
}

#[test]
fn delayed_tooltip_handoff_closes_peer_immediately_and_keeps_warm_grace() {
    let mut scene = Scene::new(
        r#"@fret(1)
        template Main {
            col {
                tooltip { delay-ms: 300; close-delay: 120; warm-group: "group"
                    button @part(trigger) { key: "a"; width: 80px; height: 25px }
                    text("A") @part(content) { key: "tip-a"; width: 30px; height: 18px }
                }
                tooltip { delay-ms: 300; close-delay: 120; warm-group: "group"
                    button @part(trigger) { key: "b"; width: 80px; height: 25px }
                    text("B") @part(content) { key: "tip-b"; width: 30px; height: 18px }
                }
            }
        }
    "#,
        &[],
    );
    motion(&mut scene, 0, "a");
    scene.advance_to(300);
    let a = scene.node("tip-a");
    let b = scene.node("tip-b");
    assert!(scene.tree.layer_open_generation(a).is_some());
    motion(&mut scene, 320, "b");
    assert!(scene.tree.layer_open_generation(a).is_none());
    assert!(scene.tree.layer_open_generation(b).is_some());
    motion(&mut scene, 330, "a");
    assert!(scene.tree.layer_open_generation(b).is_none());
    assert!(scene.tree.layer_open_generation(a).is_some());
}

#[test]
fn disabling_an_automatic_hover_overlay_settles_open_before_reenable() {
    for kind in ["tooltip", "hover_card"] {
        let mut scene = hover(kind, "close-delay: 120");
        motion(&mut scene, 0, "trigger");
        scene.advance_to(20);
        assert!(opening(&scene).is_some(), "{kind}");
        let disabled = scene.store.path("disabled_trigger");
        assert!(scene.store.set(disabled, true.into()));
        scene.flush();
        motion(&mut scene, 30, "outside");
        assert!(scene.store.set(disabled, false.into()));
        scene.flush();
        assert_eq!(
            scene.state("overlay").accepted_value().as_bool(),
            Some(false)
        );
        assert!(opening(&scene).is_none());
        motion(&mut scene, 400, "trigger");
        scene.advance_to(420);
        assert!(opening(&scene).is_some());
    }
}

#[test]
fn rejected_unavailable_close_recovers_when_the_original_trigger_reenables() {
    for kind in ["tooltip", "hover_card"] {
        let mut scene = hover(
            kind,
            r#"open: shown; on open_change(value) => emit change_open(value)"#,
        );
        motion(&mut scene, 0, "trigger");
        scene.advance_to(20);
        let open = hover_receipt(&mut scene, true);
        accept_hover(&mut scene, open, true);
        assert!(opening(&scene).is_some(), "{kind}");

        let disabled = scene.store.path("disabled_trigger");
        assert!(scene.store.set(disabled, true.into()));
        scene.flush();
        scene.advance_to(21);
        assert_eq!(opening(&scene), None);
        let close = hover_receipt(&mut scene, false);
        assert!(scene.base.acknowledge_write(
            &mut scene.tree,
            &mut scene.store,
            close,
            WriteOutcome::Rejected(WriteRejection {
                code: "busy".into(),
                message: "Keep open".into(),
            }),
        ));
        assert_eq!(opening(&scene), None);
        assert!(scene.store.set(disabled, false.into()));
        scene.flush();
        assert!(opening(&scene).is_some(), "{kind}");
        assert_eq!(
            scene.state("overlay").accepted_value().as_bool(),
            Some(true)
        );
        assert!(scene.actions().is_empty());
    }
}

#[test]
fn warm_group_waits_for_controlled_close_and_exit_after_dwell() {
    let mut scene = Scene::new(
        r#"@fret(1)
        extern shown: Bool
        action change_open(Bool) = "change_open"
        template Main {
            col {
                tooltip { delay-ms: 20; close-delay: 100; warm-group: "help"
                    open: shown; on open_change(value) => emit change_open(value)
                    button @part(trigger) { key: "a"; width: 80px; height: 25px }
                    text("A") @part(content) { key: "tip-a"; width: 30px; height: 18px }
                }
                tooltip { delay-ms: 20; warm-group: "help"
                    button @part(trigger) { key: "b"; width: 80px; height: 25px }
                    text("B") @part(content) { key: "tip-b"; width: 30px; height: 18px }
                }
            }
        }"#,
        &[("shown", false.into())],
    );
    let first = scene.node("tip-a");
    let second = scene.node("tip-b");
    scene.tree.set_exit_transition(first, true);
    motion(&mut scene, 0, "a");
    scene.advance_to(20);
    let open = hover_receipt(&mut scene, true);
    accept_hover(&mut scene, open, true);
    let generation = scene.tree.layer_open_generation(first).unwrap();

    motion(&mut scene, 30, "b");
    let close = hover_receipt(&mut scene, false);
    scene.advance_to(100);
    assert_eq!(scene.tree.layer_open_generation(first), Some(generation));
    assert_eq!(scene.tree.layer_open_generation(second), None);
    assert!(scene.actions().is_empty());

    accept_hover(&mut scene, close, false);
    assert!(
        scene
            .tree
            .pseudo_state(first)
            .contains(PseudoState::EXITING)
    );
    scene.advance_to(110);
    assert_eq!(scene.tree.layer_open_generation(second), None);
    scene.tree.finish_exit_transition(first);
    let _ = scene.tree.tick_animations(0.1);
    scene.advance_to(120);
    scene.advance_to(121);
    assert_eq!(scene.tree.layer_open_generation(first), None);
    assert!(scene.tree.layer_open_generation(second).is_some());
}

#[test]
fn custom_trigger_relations_follow_the_focusable_slot_child_and_retire() {
    use fret_core::behaviors::PlacementTarget;

    for kind in ["popover", "tooltip"] {
        let source = r#"@fret(1)
        extern replacement: Bool
        extern mounted: Bool
        template Main {
            col { if (mounted) {
                @KIND@ { trigger-wrapper: true; default-open: true
                    box @part(trigger) { key: "wrapper"; width: 80px; height: 30px
                        button { key: "first"; width: 80px; height: 30px; disabled: replacement }
                        if (replacement) {
                            button { key: "second"; width: 80px; height: 30px }
                        }
                    }
                    box @part(content) { key: "panel"; width: 100px; height: 50px }
                }
            } }
        }"#;
        let mut scene = Scene::new(
            &source.replace("@KIND@", kind),
            &[("replacement", false.into()), ("mounted", true.into())],
        );
        let panel = scene.node("panel");
        let wrapper = scene.node("wrapper");
        let first = scene.node("first");
        assert_eq!(
            scene.tree.layer_placement(panel).unwrap().target,
            PlacementTarget::Anchor(wrapper)
        );
        let related = |scene: &Scene, node| {
            let semantic = scene.tree.semantic_node(node).unwrap();
            if kind == "tooltip" {
                semantic
                    .described_by_targets()
                    .any(|target| target == panel)
            } else {
                semantic.has_popup.is_some() && semantic.controls.contains(&panel)
            }
        };
        assert!(related(&scene, first), "{kind}");
        assert!(!related(&scene, wrapper), "{kind}");
        let replacement = scene.store.path("replacement");
        assert!(scene.store.set(replacement, true.into()));
        scene.flush();
        let second = scene.node("second");
        assert!(!related(&scene, first), "{kind}");
        assert!(related(&scene, second), "{kind}");
        let mounted = scene.store.path("mounted");
        assert!(scene.store.set(mounted, false.into()));
        scene.flush();
        assert_eq!(scene.tree.layer_open_generation(panel), None);
        assert!(scene.tree.semantic_node(second).is_none());
    }
}

#[test]
fn escape_inside_dialog_with_focused_toast_queues_only_the_dialog_close() {
    use fret_base::Toast;

    let mut scene = Scene::new(
        r#"@fret(1)
        extern shown: Bool
        action change_open(Bool) = "change_open"
        template Main {
            col {
                dialog { open: shown; on open_change(value) => emit change_open(value)
                    button @part(trigger) { width: 80px; height: 30px }
                    col @part(content) { key: "dialog"; width: 220px; height: 120px
                        button @part(close) { width: 80px; height: 30px }
                        toast_viewport { key: "deck"; width: 160px; height: 40px
                            box @part(item) { width: 160px; height: 40px
                                button @part(dismiss) { key: "dismiss"; width: 60px; height: 30px }
                            }
                        }
                    }
                }
            }
        }"#,
        &[("shown", true.into())],
    );
    let deck = scene.control("deck");
    scene
        .base
        .push_toast(&mut scene.tree, deck, Toast::new("Ready", None))
        .unwrap();
    scene.layout();
    scene.focus("dismiss");
    assert!(scene.key(KeyCode::Escape).consumed);
    assert!(
        scene
            .tree
            .layer_open_generation(scene.node("dialog"))
            .is_some()
    );
    let _close = hover_receipt(&mut scene, false);
    assert_eq!(scene.base.toast_presentations(deck).count(), 1);
}

#[test]
fn negative_hover_close_delay_behaves_like_zero() {
    let mut scene = hover("tooltip", "close-delay: -10");
    motion(&mut scene, 0, "trigger");
    scene.advance_to(20);
    assert!(opening(&scene).is_some());
    motion(&mut scene, 30, "outside");
    assert!(opening(&scene).is_none());
}

#[test]
fn popover_without_open_focus_can_tab_in_back_out_and_escape_to_opener() {
    let mut scene = Scene::new(
        &POPOVER.replace("open <=> shown", "default-open: false"),
        &[
            ("shown", false.into()),
            ("auto_focus_enabled", false.into()),
        ],
    );
    scene.focus("opener");
    scene.click("opener");
    scene.layout();
    assert!(opening(&scene).is_some());
    assert_eq!(scene.tree.focused(), Some(scene.node("opener")));
    assert!(scene.key(KeyCode::Tab).consumed);
    assert_eq!(scene.tree.focused(), Some(scene.node("inside")));
    let shift_tab = fret_core::KeyStroke::logical(
        KeyCode::Tab,
        fret_core::Modifiers {
            shift: true,
            ..Default::default()
        },
    );
    assert!(
        scene
            .send(fret_core::InputEvent::KeyDown {
                stroke: shift_tab.clone(),
                repeat: false
            })
            .consumed
    );
    scene.send(fret_core::InputEvent::KeyUp { stroke: shift_tab });
    assert_eq!(scene.tree.focused(), Some(scene.node("opener")));
    assert!(scene.key(KeyCode::Tab).consumed);
    assert!(scene.key(KeyCode::Escape).consumed);
    assert!(opening(&scene).is_none());
    assert_eq!(scene.tree.focused(), Some(scene.node("opener")));
}

#[test]
fn menubar_bare_alt_and_f10_enter_navigate_and_restore_focus() {
    for entry in [KeyCode::Modifier, KeyCode::Function(10)] {
        let mut scene = Scene::new(
            r#"@fret(1)
            template Main {
                col {
                    button { key: "opener"; width: 80px; height: 25px }
                    menu_bar {
                        menu @part(entry) {
                            button @part(trigger) { key: "file"; width: 80px; height: 25px }
                            box @part(content) { button @part(item) { width: 80px; height: 25px } }
                        }
                        menu @part(entry) {
                            button @part(trigger) { key: "edit"; width: 80px; height: 25px }
                            box @part(content) { button @part(item) { width: 80px; height: 25px } }
                        }
                    }
                }
            }
        "#,
            &[],
        );
        scene.focus("opener");
        let down = fret_core::KeyStroke::logical(
            entry.clone(),
            fret_core::Modifiers {
                alt: entry == KeyCode::Modifier,
                ..Default::default()
            },
        );
        scene.send(fret_core::InputEvent::KeyDown {
            stroke: down,
            repeat: false,
        });
        scene.send(fret_core::InputEvent::KeyUp {
            stroke: fret_core::KeyStroke::logical(entry, Default::default()),
        });
        assert_eq!(scene.tree.focused(), Some(scene.node("file")));
        assert!(
            scene
                .key(KeyCode::Arrow(fret_core::NavDirection::Right))
                .consumed
        );
        assert_eq!(scene.tree.focused(), Some(scene.node("edit")));
        assert!(scene.key(KeyCode::Escape).consumed);
        assert_eq!(scene.tree.focused(), Some(scene.node("opener")));
    }
}

const FOLDS: &str = r#"@fret(1)
extern expanded: List<RowKey>
extern remove_a: Bool
extern disable_a: Bool
template Main {
    accordion { key: "folds"; multiple: true; collapsible: false; value <=> expanded
        flex-direction: "column"
        if (!remove_a) {
            button @part(trigger) { key: "a"; item-key: "a"; disabled: disable_a; width: 80px; height: 24px }
            box @part(content) { item-key: "a"; width: 80px; height: 24px }
        }
        button @part(trigger) { key: "b"; item-key: "b"; width: 80px; height: 24px }
        box @part(content) { item-key: "b"; width: 80px; height: 24px }
    }
}
"#;

fn folds() -> Scene {
    Scene::new(
        FOLDS,
        &[
            ("expanded", fret_data::UiValue::List(["a".into()].into())),
            ("remove_a", false.into()),
            ("disable_a", false.into()),
        ],
    )
}

#[test]
fn accordion_removal_retires_pending_keys_and_allows_the_survivor_to_commit() {
    let mut scene = folds();
    scene.click("b");
    let pending = scene.state("folds").edit_key().unwrap();
    assert!(scene.actions().iter().any(|action| matches!(action, UiAction::SetPath { phase: EditPhase::Commit, mode: fret_core::EditMode::Absolute(value), .. } if value.as_list() == Some(&["a".into(), "b".into()]))));
    let remove = scene.store.path("remove_a");
    assert!(scene.store.set(remove, true.into()));
    scene.flush();
    assert!(!scene.base.acknowledge_write(
        &mut scene.tree,
        &mut scene.store,
        pending,
        WriteOutcome::Accepted {
            canonical: fret_data::UiValue::List(["a".into(), "b".into()].into()),
            revision: 10
        }
    ));
    let _ = scene.actions();
    scene.click("b");
    assert!(scene.actions().iter().any(|action| matches!(action, UiAction::SetPath { phase: EditPhase::Commit, mode: fret_core::EditMode::Absolute(value), .. } if value.as_list() == Some(&["b".into()]))));
}

#[test]
fn accordion_home_and_end_skip_explicitly_disabled_noncollapsible_open_item() {
    let mut scene = folds();
    let disabled = scene.store.path("disable_a");
    assert!(scene.store.set(disabled, true.into()));
    scene.flush();
    scene.focus("b");
    for key in [KeyCode::Home, KeyCode::End] {
        scene.key(key);
        assert_eq!(scene.tree.focused(), Some(scene.node("b")));
    }
}
