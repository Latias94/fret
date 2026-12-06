use std::time::Duration;

use fret_base::{
    BaseRuntime, CONTROL_TAGS, ControlEvent, ControlInput, PortDelta, Toast, ToastTimer,
    UiSurfaceRuntime, WakeDemand, WriteOutcome, WriteRejection,
};
use fret_core::{
    ChangeReason, ChangeSource, EditMode, EditPhase, EventKind, FrameClockSample, InputEvent,
    KeyCode, KeyStroke, NavDirection, NodeId, PointerButton, PointerId, PseudoState, SeatId,
    UiAction, UiTree,
    input::{ActiveInputDevice, PointerCapture, PointerPhase},
    layout::{LayoutPass, Length, ViewportMetrics},
    paint::PaintCache,
    text::TextLayoutCache,
};
use fret_data::{
    DataStore, UiValue,
    frame::{SurfaceFrame, SurfaceFrameInput},
    parse_blueprint,
    patch::{MountOptions, MountedBlueprint},
};
use fret_render::DrawList;

const VIEWPORT: [f32; 2] = [480.0, 360.0];
const SECOND: u64 = 1_000_000_000;

struct Scene {
    tree: UiTree,
    store: DataStore,
    base: BaseRuntime,
    mount: MountedBlueprint,
}

impl Scene {
    fn new(source: &str) -> Self {
        let mut tree = UiTree::new();
        let mut store = DataStore::new();
        let mut base = BaseRuntime::default();
        let mount = base
            .mount(
                &mut tree,
                &mut store,
                parse_blueprint(source).unwrap(),
                "Main",
                Default::default(),
            )
            .unwrap();
        let mut scene = Self {
            tree,
            store,
            base,
            mount,
        };
        scene.layout();
        scene
    }

    fn root(&self) -> NodeId {
        self.mount.root()
    }

    fn node(&self, name: &str) -> NodeId {
        self.tree.find_by_key(self.root(), name).unwrap()
    }

    fn layout(&mut self) {
        let root = self.root();
        let pass = || LayoutPass::new(ViewportMetrics::new(VIEWPORT));
        self.tree.layout(pass());
        self.base.sync_overlay_layout(&mut self.tree, root);
        self.tree.layout(pass());
    }

    fn set(&mut self, name: &str, value: bool) {
        let path = self.store.path(name);
        assert!(self.store.set(path, UiValue::Bool(value)));
    }

    fn flush(&mut self) {
        self.base
            .flush(&mut self.tree, &mut self.store, &mut self.mount)
            .unwrap();
    }

    fn input(&mut self, event: InputEvent) -> bool {
        let root = self.root();
        self.base
            .dispatch(
                &mut self.tree,
                &mut self.store,
                root,
                event,
                Default::default(),
            )
            .consumed
    }

    fn activate(&mut self, name: &str) {
        let root = self.root();
        let target = self.node(name);
        assert!(
            self.base
                .handle(
                    &mut self.tree,
                    &mut self.store,
                    root,
                    ControlInput {
                        target,
                        source: ChangeSource::Programmatic,
                        seat: SeatId::PRIMARY,
                        event: ControlEvent::Activate,
                    },
                )
                .is_some()
        );
    }

    fn point(&self, name: &str) -> [f32; 2] {
        let bounds = self.tree.visual_bounds(self.node(name)).unwrap();
        [
            bounds.x + bounds.width / 2.0,
            bounds.y + bounds.height / 2.0,
        ]
    }

    fn move_pointer(&mut self, id: PointerId, point: [f32; 2]) {
        self.input(InputEvent::PointerMove {
            id,
            point,
            delta: [0.0; 2],
        });
    }

    fn advance(&mut self, milliseconds: u64) {
        self.base.advance(
            &mut self.tree,
            &mut self.store,
            self.base.frame_counter() + 1,
            Duration::from_millis(milliseconds),
        );
    }

    fn step(&mut self, epoch: u64, monotonic_ns: u64) {
        let input = SurfaceFrameInput::new(self.root(), ViewportMetrics::new(VIEWPORT), 1.0, 0.001);
        UiSurfaceRuntime::new(
            SurfaceFrame {
                tree: &mut self.tree,
                store: &mut self.store,
                text: &mut TextLayoutCache::new(),
                paint_cache: &mut PaintCache::default(),
                draw_list: &mut DrawList::default(),
            },
            &mut self.base,
        )
        .with_clock(FrameClockSample {
            frame_epoch: epoch,
            monotonic_ns,
            dt_seconds: 0.001,
        })
        .step(input, [&mut self.mount])
        .unwrap();
    }
}

const SUBMENU: &str = r#"
@fret(1)
extern child_open: Bool = "child_open"
extern child_disabled: Bool = "child_disabled"
action dismiss_child() = "dismiss_child"
template Main {
    col { width: 480px; height: 360px
        menu &parent {
            key: "parent"
            box @part(trigger) { key: "open-parent"; width: 96px; height: 36px }
            box @part(content) {
                key: "parent-panel"; width: 130px; height: 64px; flex-direction: "column"
                menu @part(entry) {
                    open: child_open
                    box @part(trigger) { key: "open-child"; disabled: child_disabled; width: 130px; height: 32px }
                    col @part(content) {
                        key: "child-panel"; width: 110px; height: 32px
                        on dismiss => emit dismiss_child()
                        menu_item @part(entry) { key: "child-entry"; height: 32px }
                    }
                }
                menu_item @part(entry) { key: "sibling"; height: 32px }
            }
        }
        box @visual-from(&parent, open) { key: "parent-marker" }
    }
}
"#;

fn submenu_scene() -> Scene {
    let mut scene = Scene::new(SUBMENU);
    scene.set("child_open", false);
    scene.set("child_disabled", false);
    scene.flush();
    scene.activate("open-parent");
    scene.flush();
    scene.layout();
    scene
}

#[test]
fn submenu_back_and_hover_defer_closing_to_the_opening_owner() {
    for hover in [false, true] {
        let mut scene = submenu_scene();
        scene.set("child_open", true);
        scene.flush();
        scene.layout();
        let child = scene.node("child-panel");
        let entry = scene.node("child-entry");
        let opening = scene.tree.layer_open_generation(child).unwrap();
        assert_eq!(scene.tree.focused(), Some(entry));

        if hover {
            scene.move_pointer(PointerId::Mouse, scene.point("sibling"));
            scene.advance(200);
        } else {
            let stroke = KeyStroke::logical(KeyCode::Arrow(NavDirection::Left), Default::default());
            assert!(scene.input(InputEvent::KeyDown {
                stroke,
                repeat: false
            }));
        }
        let actions = scene.store.drain_actions(&mut scene.tree);
        assert!(
            matches!(actions.as_slice(), [UiAction::Trigger { source, .. }] if *source == child)
        );
        assert_eq!(scene.tree.layer_open_generation(child), Some(opening));
        assert_eq!(scene.tree.focused(), Some(entry));

        scene.set("child_open", false);
        scene.flush();
        assert_eq!(scene.tree.layer_open_generation(child), None);
        let target = if hover { "sibling" } else { "open-child" };
        assert_eq!(scene.tree.focused(), Some(scene.node(target)));
    }
}

#[test]
fn menu_open_projects_from_the_root_and_disabled_submenu_cannot_open() {
    let mut scene = submenu_scene();
    assert_eq!(
        scene
            .tree
            .state_attr(scene.node("parent-marker"), "data-visual-open"),
        Some("true")
    );
    scene.set("child_disabled", true);
    scene.set("child_open", true);
    scene.flush();
    assert!(
        scene
            .tree
            .layer_open_generation(scene.node("child-panel"))
            .is_none()
    );

    let source = SUBMENU
        .replace("menu &parent", "context_menu &parent")
        .replace("key: \"parent\"", "key: \"parent\"; default-open: true");
    let context = Scene::new(&source);
    assert_eq!(
        context
            .tree
            .state_attr(context.node("parent-marker"), "data-visual-open"),
        Some("true")
    );
}

const HOST_RADIO: &str = r#"
        @fret(1)
        extern old: Bool = "old"
        extern next: Bool = "next"
        template Main {
            col { width: 480px; height: 360px
                menu {
                    box @part(trigger) { key: "trigger"; width: 120px; height: 32px }
                    col @part(content) { key: "panel"; width: 120px; height: 64px
                        menu_item_radio @part(entry) { key: "old"; value <=> old; height: 32px }
                        menu_item_radio @part(entry) { key: "next"; value <=> next; close-on-select: true; height: 32px }
                    }
                }
            }
        }
    "#;

fn open_radio_scene(source: &str) -> Scene {
    let mut scene = Scene::new(source);
    scene.set("old", true);
    scene.set("next", false);
    scene.flush();
    scene.activate("trigger");
    scene.flush();
    scene.layout();
    scene.base.take_delta();
    scene
}

#[test]
fn rejecting_the_radio_loser_keeps_the_previous_selection_after_the_winner_receipt() {
    let mut scene = open_radio_scene(HOST_RADIO);
    let [old, next] = [scene.node("old"), scene.node("next")];
    let [old_id, next_id] = [old, next].map(|node| scene.base.control(node).unwrap());
    let seat = SeatId(1);
    let root = scene.root();
    let source = ChangeSource::Gamepad;
    let winner = scene
        .base
        .handle(
            &mut scene.tree,
            &mut scene.store,
            root,
            ControlInput {
                target: next,
                seat,
                source,
                event: ControlEvent::Activate,
            },
        )
        .unwrap();
    let actions = scene.store.drain_actions(&mut scene.tree);
    let commits: Vec<_> = actions
        .iter()
        .filter_map(|action| match action {
            UiAction::SetPath {
                source: target,
                seat: actual,
                source_kind,
                tx,
                reason,
                phase: EditPhase::Commit,
                mode: EditMode::Absolute(UiValue::Bool(value)),
                ..
            } => {
                assert_eq!(
                    (*actual, *source_kind, tx.0, *reason),
                    (seat, source, winner.tx, ChangeReason::TriggerToggle)
                );
                Some((
                    *target,
                    *value,
                    scene.base.edit_key_for_action(action).unwrap(),
                ))
            }
            _ => None,
        })
        .collect();
    assert_eq!(commits.len(), 2);
    let loser = commits
        .iter()
        .find(|&&(target, value, _)| target == old && !value)
        .unwrap()
        .2;
    assert!(commits.contains(&(next, true, winner)));

    assert!(scene.base.acknowledge_write(
        &mut scene.tree,
        &mut scene.store,
        winner,
        WriteOutcome::Accepted {
            canonical: UiValue::Bool(true),
            revision: u64::MAX - 1
        }
    ));
    assert_eq!(
        scene.base.state(old_id).unwrap().accepted_value(),
        &UiValue::Bool(true)
    );
    assert_eq!(
        scene.base.state(next_id).unwrap().accepted_value(),
        &UiValue::Bool(false)
    );
    assert!(scene.base.acknowledge_write(
        &mut scene.tree,
        &mut scene.store,
        loser,
        WriteOutcome::Rejected(WriteRejection {
            code: "veto".into(),
            message: "Keep this item selected".into()
        })
    ));
    scene.flush();
    assert_eq!(
        scene.base.state(old_id).unwrap().accepted_value(),
        &UiValue::Bool(true)
    );
    assert_eq!(
        scene.base.state(next_id).unwrap().accepted_value(),
        &UiValue::Bool(false)
    );
    assert!(scene.tree.pseudo_state(old).contains(PseudoState::CHECKED));
    assert!(!scene.tree.pseudo_state(next).contains(PseudoState::CHECKED));
    assert!(
        scene
            .tree
            .layer_open_generation(scene.node("panel"))
            .is_some()
    );
    assert!(
        !scene
            .base
            .take_delta()
            .ports
            .iter()
            .any(|port| matches!(port,
                PortDelta::ValueChanged { control, .. } if *control == old_id || *control == next_id
            ))
    );
}

#[test]
fn controlled_radio_readbacks_settle_both_members_together() {
    let source = HOST_RADIO
        .replace(
            "template Main",
            "action change(Bool) = \"change\"\n        template Main",
        )
        .replace(
            "value <=> old",
            "value: old; on change(checked) => emit change(checked)",
        )
        .replace(
            "value <=> next",
            "value: next; on change(checked) => emit change(checked)",
        );
    let mut scene = open_radio_scene(&source);
    let [old, next] = [scene.node("old"), scene.node("next")];
    let [old_id, next_id] = [old, next].map(|node| scene.base.control(node).unwrap());
    scene.activate("next");
    assert_eq!(scene.store.drain_actions(&mut scene.tree).len(), 2);

    scene.set("next", true);
    scene.flush();
    assert_eq!(
        scene.base.state(old_id).unwrap().accepted_value(),
        &UiValue::Bool(true)
    );
    assert_eq!(
        scene.base.state(next_id).unwrap().accepted_value(),
        &UiValue::Bool(false)
    );
    assert!(scene.tree.pseudo_state(old).contains(PseudoState::CHECKED));
    assert!(!scene.tree.pseudo_state(next).contains(PseudoState::CHECKED));
    let panel = scene.node("panel");
    assert!(scene.tree.layer_open_generation(panel).is_some());

    scene.set("old", false);
    scene.flush();
    let changes: Vec<_> = scene
        .base
        .take_delta()
        .ports
        .into_iter()
        .filter_map(|delta| match delta {
            PortDelta::ValueChanged {
                control,
                current: UiValue::Bool(value),
                ..
            } if control == old_id || control == next_id => Some((control, value)),
            _ => None,
        })
        .collect();
    assert_eq!(changes, [(old_id, false), (next_id, true)]);
    assert_eq!(scene.tree.layer_open_generation(panel), None);
}

#[test]
fn retiring_one_radio_occupant_releases_both_members_for_a_new_selection() {
    let mut scene = open_radio_scene(HOST_RADIO);
    let old = scene.node("old");
    let winner = scene.base.control(scene.node("next")).unwrap();
    scene.activate("next");
    let first = scene.base.state(winner).unwrap().edit_key().unwrap();
    scene.store.drain_actions(&mut scene.tree);
    scene.tree.retire_occupant(old).unwrap();

    scene.activate("next");
    let second = scene.base.state(winner).unwrap().edit_key().unwrap();
    assert_ne!(first.tx, second.tx);
    assert!(!scene.base.acknowledge_write(
        &mut scene.tree,
        &mut scene.store,
        first,
        WriteOutcome::Accepted {
            canonical: UiValue::Bool(true),
            revision: 2
        },
    ));
    assert!(scene.tree.pseudo_state(old).contains(PseudoState::CHECKED));
    assert_eq!(scene.base.state(winner).unwrap().edit_key(), Some(second));
}

#[test]
fn a_host_radio_rejection_does_not_commit_its_mounted_local_peer() {
    for (mounted, host) in [("old", "next"), ("next", "old")] {
        let mounted_was_checked = mounted == "old";
        let source = HOST_RADIO
            .replace(&format!(r#"extern {mounted}: Bool = "{mounted}""#), "")
            .replace(
                "template Main {",
                &format!("template Main {{\n state {mounted}: Bool = {mounted_was_checked}"),
            );
        let mut scene = Scene::new(&source);
        scene.set(host, !mounted_was_checked);
        scene.flush();
        scene.activate("trigger");
        scene.flush();
        scene.layout();
        let mounted_path = scene
            .mount
            .write_binding(scene.node(mounted), "value")
            .unwrap()
            .path;
        let host_path = scene.store.path(host);
        let revision = scene.store.revision(host_path).unwrap() + 1;
        let [old, next] = [scene.node("old"), scene.node("next")];
        let [old_id, next_id] = [old, next].map(|node| scene.base.control(node).unwrap());
        for accepted in [false, true] {
            scene.activate("next");
            scene.flush();
            let actions = scene.store.drain_actions(&mut scene.tree);
            let key = actions
                .iter()
                .find_map(|action| match action {
                    UiAction::SetPath {
                        path,
                        phase: EditPhase::Commit,
                        mode: EditMode::Absolute(UiValue::Bool(checked)),
                        ..
                    } => {
                        assert_eq!((*path, *checked), (host_path, mounted_was_checked));
                        scene.base.edit_key_for_action(action)
                    }
                    _ => None,
                })
                .unwrap();
            assert_eq!(actions.len(), 2); // The host member's Begin and Commit.
            let outcome = if accepted {
                WriteOutcome::Accepted {
                    canonical: UiValue::Bool(mounted_was_checked),
                    revision,
                }
            } else {
                WriteOutcome::Rejected(WriteRejection {
                    code: "veto".into(),
                    message: "Keep the current selection".into(),
                })
            };
            assert_eq!(
                scene.store.get(mounted_path),
                Some(&UiValue::Bool(mounted_was_checked))
            );
            assert!(
                scene
                    .base
                    .acknowledge_write(&mut scene.tree, &mut scene.store, key, outcome)
            );
            assert_eq!(
                scene.store.get(mounted_path),
                Some(&UiValue::Bool(mounted_was_checked))
            );
            assert_eq!(
                scene.base.state(old_id).unwrap().accepted_value(),
                &UiValue::Bool(true)
            );
            assert_eq!(
                scene.base.state(next_id).unwrap().accepted_value(),
                &UiValue::Bool(false)
            );
            let cached = (accepted && mounted_was_checked).then(|| {
                let batch = scene
                    .store
                    .publish_frame(&mut scene.tree, [&mut scene.mount])
                    .unwrap();
                let [receipt] = batch.settlements.as_slice() else {
                    panic!("expected one deferred local receipt, got {batch:?}");
                };
                assert_eq!(receipt.occupant.node, old);
                assert_eq!(receipt.tx.0, key.tx);
                assert!(scene.tree.pseudo_state(old).contains(PseudoState::CHECKED));
                (receipt.occupant, receipt.tx)
            });
            scene.flush();
            if let Some((occupant, tx)) = cached {
                assert!(scene.store.take_edit_settlement_for(occupant, tx).is_none());
            }
            assert_eq!(
                scene.store.get(mounted_path),
                Some(&UiValue::Bool(mounted_was_checked != accepted))
            );
            assert_eq!(
                scene.base.state(old_id).unwrap().accepted_value(),
                &UiValue::Bool(!accepted)
            );
            assert_eq!(
                scene.base.state(next_id).unwrap().accepted_value(),
                &UiValue::Bool(accepted)
            );
            assert_eq!(
                scene.tree.pseudo_state(old).contains(PseudoState::CHECKED),
                !accepted
            );
            assert_eq!(
                scene.tree.pseudo_state(next).contains(PseudoState::CHECKED),
                accepted
            );
        }
    }
}

#[test]
fn stale_mounted_local_radio_edit_rejects_both_writes() {
    use fret_data::frame::SettlementOutcome;

    let source = r#"
        @fret(1)
        template Main {
            state old: Bool = true
            state next: Bool = false
            menu {
                box @part(trigger) { key: "trigger"; width: 120px; height: 32px }
                col @part(content) { key: "panel"; width: 120px; height: 64px
                    menu_item_radio @part(entry) { key: "old"; value <=> old; height: 32px }
                    menu_item_radio @part(entry) { key: "next"; value <=> next; height: 32px }
                }
            }
        }
        "#;
    let pipelines: [fn(&mut Scene); 3] = [
        Scene::flush,
        |scene| {
            let batch = scene
                .store
                .publish_frame(&mut scene.tree, [&mut scene.mount])
                .unwrap();
            assert!(batch.actions.is_empty());
            let [loser, winner] = batch.settlements.as_slice() else {
                panic!("expected both radio settlements, got {batch:?}");
            };
            assert_eq!(loser.tx, winner.tx);
            assert_ne!(loser.occupant, winner.occupant);
            assert_eq!(loser.outcome, SettlementOutcome::Superseded);
            assert_eq!(winner.outcome, SettlementOutcome::Superseded);
            scene.flush();
        },
        |scene| {
            assert!(scene.store.drain_actions(&mut scene.tree).is_empty());
            scene.flush();
        },
    ];
    for (index, publish) in pipelines.into_iter().enumerate() {
        for stale_winner in [false, true] {
            let mut scene = Scene::new(source);
            scene.activate("trigger");
            scene.flush();
            scene.layout();
            let [old, next] = ["old", "next"].map(|name| scene.node(name));
            let [old_path, next_path] =
                [old, next].map(|node| scene.mount.write_binding(node, "value").unwrap().path);
            scene.activate("next");
            let stale = if stale_winner { next_path } else { old_path };
            assert!(scene.store.set(stale, UiValue::Bool(stale_winner)));
            assert!(scene.store.set(stale, UiValue::Bool(!stale_winner)));
            let revisions = [old_path, next_path].map(|path| scene.store.revision(path));
            publish(&mut scene);
            assert_eq!(
                scene.store.get(old_path),
                Some(&UiValue::Bool(true)),
                "pipeline {index}"
            );
            assert_eq!(
                scene.store.get(next_path),
                Some(&UiValue::Bool(false)),
                "pipeline {index}"
            );
            assert_eq!(
                [old_path, next_path].map(|path| scene.store.revision(path)),
                revisions
            );
            assert!(scene.tree.pseudo_state(old).contains(PseudoState::CHECKED));
            assert!(!scene.tree.pseudo_state(next).contains(PseudoState::CHECKED));

            scene.activate("next");
            scene.flush();
            assert_eq!(scene.store.get(old_path), Some(&UiValue::Bool(false)));
            assert_eq!(scene.store.get(next_path), Some(&UiValue::Bool(true)));
            assert!(!scene.tree.pseudo_state(old).contains(PseudoState::CHECKED));
            assert!(scene.tree.pseudo_state(next).contains(PseudoState::CHECKED));
        }
    }
}

const DRAWER: &str = r#"
@fret(1)
extern shown: Bool = "shown"
action dismiss() = "dismiss"
template Main {
    box { width: 480px; height: 360px
        drawer {
            open: shown; side: "bottom"; swipe: true
            dismiss-on-escape: false; dismiss-on-backdrop: false
            col @part(content) {
                key: "panel"; width: 200px; height: 180px
                on dismiss => emit dismiss()
                box @part(handle) { key: "handle"; width: 150px; height: 40px }
            }
        }
    }
}
"#;

#[test]
fn a_late_attached_modal_requires_a_deliverable_dismiss_route() {
    let source = r#"
        @fret(1)
        extern shown: Bool = "shown"
        action dismiss() = "dismiss"
        template Modal {
            event close()
            dialog {
                open: shown
                box @part(content) {
                    key: "panel"; width: 120px; height: 80px
                    on dismiss => emit self::close()
                }
            }
        }
        template Main { Modal { /* handler */ } }
    "#;
    for (deliverable, attach_before_placement) in [(false, false), (true, false), (true, true)] {
        let mut scene = Scene::new(
            r#"@fret(1)
            template Main {
                box { width: 480px; height: 360px
                    host_slot { key: "slot" }
                }
            }"#,
        );
        scene.step(1, SECOND);
        scene.set("shown", true);
        let handler = if deliverable {
            "on close => emit dismiss()"
        } else {
            ""
        };
        let mut modal = parse_blueprint(&source.replace("/* handler */", handler))
            .unwrap()
            .compile(CONTROL_TAGS)
            .unwrap()
            .mount(
                &mut scene.tree,
                &mut scene.store,
                "Main",
                MountOptions {
                    track_changes: true,
                    ..Default::default()
                },
            )
            .unwrap();
        let escape = || InputEvent::KeyDown {
            stroke: KeyStroke::logical(KeyCode::Escape, Default::default()),
            repeat: false,
        };
        let detached_opening = if attach_before_placement {
            scene
                .base
                .attach(&mut scene.tree, &mut scene.store, &modal)
                .unwrap();
            let panel = scene.tree.find_by_key(modal.root(), "panel").unwrap();
            let generation = scene.tree.layer_open_generation(panel).unwrap();
            let _ = scene
                .tree
                .dispatch(modal.root(), escape(), Default::default());
            let stale = scene.tree.drain_dismiss_attempts().next().unwrap();
            Some((generation, stale))
        } else {
            None
        };
        let slot = scene.node("slot");
        scene.tree.append_child(slot, modal.root()).unwrap();
        if !attach_before_placement {
            scene
                .base
                .attach(&mut scene.tree, &mut scene.store, &modal)
                .unwrap();
        }
        scene.layout();
        let panel = scene.node("panel");
        let opening = scene.tree.layer_open_generation(panel);
        assert_eq!(
            scene
                .store
                .has_deliverable_event(&scene.tree, panel, &EventKind::Dismiss),
            deliverable
        );
        assert_eq!(
            opening.is_some(),
            deliverable,
            "attached before placement: {attach_before_placement}"
        );
        if let Some(opening) = opening {
            assert_eq!(scene.tree.layer_surface(panel), Some(scene.root()));
            if let Some((previous, stale)) = detached_opening {
                assert_ne!(opening, previous);
                assert!(!scene.tree.is_current_dismiss_attempt(stale));
                scene
                    .base
                    .dismiss_attempt(&mut scene.tree, &mut scene.store, stale);
                assert!(scene.store.drain_actions(&mut scene.tree).is_empty());
            }
            assert!(scene.input(escape()));
            assert!(
                matches!(scene.store.drain_actions(&mut scene.tree).as_slice(),
                [UiAction::Trigger { source, .. }] if *source == panel)
            );
            assert_eq!(scene.tree.layer_open_generation(panel), Some(opening));
            scene.set("shown", false);
            scene
                .base
                .flush(&mut scene.tree, &mut scene.store, &mut modal)
                .unwrap();
            assert_eq!(scene.tree.layer_open_generation(panel), None);
        }
    }
}

const TOAST: &str = r#"
@fret(1)
style (.card) { width: 140px }
style (.card[data-timer="running"]) { width: 150px }
template Main {
    box { width: 480px; height: 360px
        toast_viewport { key: "deck"; width: 150px; height: 40px
            box @part(item) { key: "card"; class: "card"; height: 40px }
        }
    }
}
"#;

#[test]
fn toast_resumes_between_frames_from_the_input_clock_sample() {
    let mut scene = Scene::new(TOAST);
    let deck = scene.base.control(scene.node("deck")).unwrap();
    scene.step(1, 8 * SECOND);
    scene
        .base
        .push_toast(
            &mut scene.tree,
            deck,
            Toast::new("Ready", Some(Duration::from_secs(1))),
        )
        .unwrap();
    scene.step(2, 8 * SECOND + 100_000_000);
    scene
        .base
        .sample_timer_time(&scene.tree, 8 * SECOND + 400_000_000);
    scene.move_pointer(PointerId::Mouse, scene.point("card"));
    assert_eq!(
        scene.base.toast_presentations(deck).next().unwrap().timer,
        ToastTimer::Paused(Duration::from_millis(600))
    );

    scene.base.sample_timer_time(&scene.tree, 20 * SECOND);
    scene.input(InputEvent::PointerLeave {
        id: PointerId::Mouse,
    });
    for sample in [20 * SECOND, 19 * SECOND] {
        scene.base.sample_timer_time(&scene.tree, sample);
        assert_eq!(
            scene
                .base
                .surface_timer_wake_demand(&scene.tree, scene.root(), sample)
                .demand,
            WakeDemand::OneShotDeadline {
                deadline_ns: 20 * SECOND + 600_000_000
            }
        );
    }
    scene.step(3, 20 * SECOND + 599_999_999);
    assert_eq!(
        scene.base.toast_presentations(deck).next().unwrap().timer,
        ToastTimer::Running(Duration::from_nanos(1))
    );
    scene.step(4, 20 * SECOND + 600_000_000);
    assert_eq!(scene.base.toast_presentations(deck).count(), 0);
}

#[test]
fn a_toast_arriving_after_a_parked_deadline_gets_its_full_timeout() {
    let mut scene = Scene::new(TOAST);
    let deck = scene.base.control(scene.node("deck")).unwrap();
    scene.step(1, 8 * SECOND);
    let timeout = Some(Duration::from_secs(1));
    scene
        .base
        .push_toast(&mut scene.tree, deck, Toast::new("Old", timeout))
        .unwrap();
    scene.base.sample_timer_time(&scene.tree, 20 * SECOND);
    let next = scene
        .base
        .push_toast(&mut scene.tree, deck, Toast::new("New", timeout))
        .unwrap();
    scene.step(2, 20 * SECOND);
    let presentation = scene.base.toast_presentations(deck).next().unwrap();
    assert_eq!(presentation.id, next);
    assert_eq!(
        presentation.timer,
        ToastTimer::Running(Duration::from_secs(1))
    );
    scene.step(3, 21 * SECOND);
    assert_eq!(scene.base.toast_presentations(deck).count(), 0);
}

#[test]
fn toast_wake_deadline_survives_duplicate_frames_and_advances_to_the_next_card() {
    let mut scene = Scene::new(TOAST);
    let deck = scene.base.control(scene.node("deck")).unwrap();
    scene.step(1, 40 * SECOND);
    for message in ["First", "Second"] {
        scene
            .base
            .push_toast(
                &mut scene.tree,
                deck,
                Toast::new(message, Some(Duration::from_secs(1))),
            )
            .unwrap();
    }
    for (epoch, sample, count, deadline) in [
        (1, 45, 2, Some(41)),
        (2, 41, 1, Some(42)),
        (3, 40, 1, Some(42)),
        (4, 42, 0, None),
    ] {
        scene.step(epoch, sample * SECOND);
        assert_eq!(scene.base.toast_presentations(deck).count(), count);
        assert_eq!(
            scene
                .base
                .surface_timer_wake_demand(&scene.tree, scene.root(), sample * SECOND)
                .demand,
            deadline.map_or(WakeDemand::Parked, |seconds| WakeDemand::OneShotDeadline {
                deadline_ns: seconds * SECOND,
            })
        );
    }
}

#[test]
fn edge_panel_swipe_uses_the_dismiss_handler_and_keeps_its_opening_until_accepted() {
    for tag in ["drawer", "sheet"] {
        let mut scene = Scene::new(&DRAWER.replace("drawer", tag));
        scene.set("shown", true);
        scene.flush();
        scene.layout();
        let panel = scene.node("panel");
        let opening = scene.tree.layer_open_generation(panel).unwrap();
        let pointer = PointerId::Touch(1);
        let start = scene.point("handle");
        let end = [start[0], start[1] + 100.0];
        scene.input(PointerPhase::Down(PointerButton::Primary).at(pointer, start));
        scene.move_pointer(pointer, end);
        assert_eq!(
            scene.tree.pointer_capture(pointer).unwrap().target,
            scene.node("handle")
        );
        scene.input(InputEvent::Cancel {
            seat: SeatId(1),
            device: ActiveInputDevice::Gamepad,
        });
        assert_eq!(
            scene.tree.pointer_capture(pointer).unwrap().target,
            scene.node("handle")
        );
        assert!(scene.input(PointerPhase::Up(PointerButton::Primary).at(pointer, end)));
        let actions = scene.store.drain_actions(&mut scene.tree);
        assert!(
            matches!(actions.as_slice(), [UiAction::Trigger { source, .. }] if *source == panel)
        );
        assert_eq!(scene.tree.layer_open_generation(panel), Some(opening));
        scene.advance(500);
        assert!(
            !scene
                .tree
                .pseudo_state(panel)
                .contains(PseudoState::EXITING)
        );

        scene.set("shown", false);
        scene.flush();
        assert_eq!(scene.tree.layer_open_generation(panel), None);
    }
}

#[test]
fn a_rejected_drawer_swipe_recovers_the_current_opening_for_retry() {
    let source = DRAWER
        .replace("open: shown", "open <=> shown")
        .replace("on dismiss => emit dismiss()", "");
    let mut scene = Scene::new(&source);
    scene.set("shown", true);
    scene.flush();
    scene.layout();
    let path = scene.store.path("shown");
    let revision = scene.store.revision(path).unwrap() + 1;
    let panel = scene.node("panel");
    let opening = scene.tree.layer_open_generation(panel).unwrap();
    for accepted in [false, true] {
        let pointer = PointerId::Touch(1);
        let start = scene.point("handle");
        let end = [start[0], start[1] + 100.0];
        scene.input(PointerPhase::Down(PointerButton::Primary).at(pointer, start));
        scene.move_pointer(pointer, end);
        assert!(scene.input(PointerPhase::Up(PointerButton::Primary).at(pointer, end)));
        let actions = scene.store.drain_actions(&mut scene.tree);
        let close = actions
            .iter()
            .find(|action| {
                matches!(
                    action,
                    UiAction::SetPath {
                        source_kind: ChangeSource::Touch,
                        reason: ChangeReason::Drag,
                        phase: EditPhase::Commit,
                        mode: EditMode::Absolute(UiValue::Bool(false)),
                        ..
                    }
                )
            })
            .and_then(|action| scene.base.edit_key_for_action(action))
            .unwrap();
        assert_eq!(scene.tree.layer_open_generation(panel), Some(opening));
        let outcome = if accepted {
            WriteOutcome::Accepted {
                canonical: UiValue::Bool(false),
                revision,
            }
        } else {
            WriteOutcome::Rejected(WriteRejection {
                code: "veto".into(),
                message: "Keep the drawer open".into(),
            })
        };
        assert!(
            scene
                .base
                .acknowledge_write(&mut scene.tree, &mut scene.store, close, outcome)
        );
        assert_eq!(
            scene.tree.layer_open_generation(panel),
            (!accepted).then_some(opening)
        );
        scene.advance(500);
        scene.layout();
    }
}

#[test]
fn another_seats_cancel_does_not_interrupt_a_toast_swipe() {
    let mut scene = Scene::new(TOAST);
    let deck = scene.base.control(scene.node("deck")).unwrap();
    scene
        .base
        .push_toast(&mut scene.tree, deck, Toast::new("Swipe", None))
        .unwrap();
    scene.layout();
    let pointer = PointerId::Mouse;
    let start = scene.point("card");
    let end = [start[0] + 90.0, start[1]];
    scene.input(PointerPhase::Down(PointerButton::Primary).at(pointer, start));
    scene.move_pointer(pointer, end);
    let card = scene.node("card");
    assert_eq!(scene.tree.state_attr(card, "data-swiping"), Some("true"));
    scene.input(InputEvent::Cancel {
        seat: SeatId(1),
        device: ActiveInputDevice::Gamepad,
    });
    scene.input(InputEvent::PointerCancel {
        id: PointerId::Touch(42),
    });
    assert_eq!(scene.tree.state_attr(card, "data-swiping"), Some("true"));
    assert!(scene.input(PointerPhase::Up(PointerButton::Primary).at(pointer, end)));
    assert_eq!(scene.base.toast_presentations(deck).count(), 0);
}

#[test]
fn a_replaced_capture_on_the_same_toast_cannot_complete_the_old_swipe() {
    let mut scene = Scene::new(TOAST);
    let deck = scene.base.control(scene.node("deck")).unwrap();
    scene
        .base
        .push_toast(&mut scene.tree, deck, Toast::new("Keep", None))
        .unwrap();
    scene.layout();
    let pointer = PointerId::Mouse;
    let start = scene.point("card");
    let end = [start[0] + 90.0, start[1]];
    scene.input(PointerPhase::Down(PointerButton::Primary).at(pointer, start));
    scene.move_pointer(pointer, end);
    let previous = scene.tree.controller_capture_token(pointer).unwrap();
    let capture: PointerCapture = scene.tree.pointer_capture(pointer).unwrap();
    assert!(scene.tree.release_pointer_capture(pointer, capture.target));
    assert!(scene.tree.capture_controller_edit_pointer(capture));
    assert_ne!(scene.tree.controller_capture_token(pointer), Some(previous));
    scene.input(PointerPhase::Up(PointerButton::Primary).at(pointer, end));
    assert_eq!(scene.base.toast_presentations(deck).count(), 1);
    assert_eq!(
        scene.tree.state_attr(scene.node("card"), "data-swiping"),
        None
    );
}

#[test]
fn surface_advances_toast_deadlines_before_the_authored_cascade() {
    let mut scene = Scene::new(TOAST);
    let deck = scene.base.control(scene.node("deck")).unwrap();
    scene.step(1, 8 * SECOND);
    scene
        .base
        .push_toast(
            &mut scene.tree,
            deck,
            Toast::new("Ready", Some(Duration::from_secs(1))),
        )
        .unwrap();
    scene.step(2, 8 * SECOND + SECOND / 2);
    let card = scene.node("card");
    assert_eq!(scene.tree.style(card).unwrap().width, Length::Px(150.0));
    assert_eq!(
        scene
            .base
            .surface_timer_wake_demand(&scene.tree, scene.root(), 8 * SECOND + SECOND / 2)
            .demand,
        WakeDemand::OneShotDeadline {
            deadline_ns: 9 * SECOND
        },
    );
    scene.step(3, 9 * SECOND);
    assert_eq!(scene.base.toast_presentations(deck).count(), 0);
    assert_eq!(scene.tree.style(card).unwrap().width, Length::Px(140.0));
}

#[test]
fn disclosure_reopens_from_its_visible_pixels_when_the_natural_extent_changes() {
    let mut scene = Scene::new(
        r#"
        @fret(1)
        extern large: Bool = "large"
        template Main {
            col {
                collapsible {
                    default-open: true; reveal-duration: 160
                    box @part(trigger) { key: "trigger"; height: 30px }
                    col @part(content) {
                        key: "panel"
                        box { height: (large ?? false) ? 160px : 80px }
                    }
                }
                box { key: "after"; height: 32px }
            }
        }
    "#,
    );
    scene.set("large", false);
    scene.flush();
    scene.activate("trigger");
    scene.advance(40);
    scene.layout();
    let panel = scene.node("panel");
    let after = scene.node("after");
    let visible = scene.tree.local_bounds(panel).unwrap().height;
    let following = scene.tree.bounds(after).unwrap().y;
    assert!((0.0..80.0).contains(&visible));

    scene.set("large", true);
    scene.flush();
    scene.activate("trigger");
    scene.layout();
    assert_eq!(scene.tree.local_bounds(panel).unwrap().height, visible);
    assert_eq!(scene.tree.bounds(after).unwrap().y, following);
    scene.advance(20);
    scene.layout();
    let halfway = scene.tree.local_bounds(panel).unwrap().height;
    assert!((visible..160.0).contains(&halfway));
    scene.activate("trigger");
    scene.layout();
    assert!((scene.tree.local_bounds(panel).unwrap().height - halfway).abs() < 0.001);
    scene.activate("trigger");
    scene.layout();
    assert!((scene.tree.local_bounds(panel).unwrap().height - halfway).abs() < 0.001);
    scene.advance(100);
    scene.layout();
    assert_eq!(scene.tree.local_bounds(panel).unwrap().height, 160.0);
}
