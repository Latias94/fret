use std::time::Duration;

use fret_base::{
    BaseRuntime, ControlEvent, ControlId, ControlInput, PortDelta, Toast, UiSurfaceRuntime,
    WriteIssue,
};
use fret_core::{
    ChangeSource, InputEvent, KeyCode, KeyStroke, NodeId, PointerButton, PointerId, SeatId, UiTree,
    input::PointerPhase,
    layout::{LayoutPass, ViewportMetrics},
    paint::PaintCache,
    text::TextLayoutCache,
};
use fret_data::{
    DataStore, UiValue,
    frame::{PublishedBatch, SettlementOutcome, SurfaceFrame},
    parse_blueprint,
    patch::{MountDelta, MountedBlueprint},
};
use fret_render::DrawList;

#[test]
fn computed_request_settles_from_changed_readback() {
    check_computed_readback(
        "on change(next) => { set flag = !next; set other = 1 }",
        true,
    );
}

#[test]
fn computed_request_rejects_an_unrelated_local_write() {
    check_computed_readback("on change(_) => set other = 1", false);
}

#[test]
fn computed_request_publishes_the_canonical_value_once() {
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mut base = BaseRuntime::default();
    let source = r#"@fret(1)
state amount: Number = 4.0
export component Root() {
    drag_number(key: "number", value: amount / 2.0) {
        on change(next) => set amount = next
        text_input(key: "input") as export part input
    }
}"#;
    let mut mount = base
        .mount(
            &mut tree,
            &mut store,
            parse_blueprint(source).unwrap(),
            "Root",
            Default::default(),
        )
        .unwrap();
    let root = mount.root();
    let control = base
        .control(tree.find_by_key(root, "number").unwrap())
        .unwrap();
    let input = tree.find_by_key(root, "input").unwrap();
    assert_eq!(
        base.state(control).unwrap().accepted_value().as_f64(),
        Some(2.0)
    );
    let _ = base.take_delta();
    let key = base
        .handle(
            &mut tree,
            &mut store,
            root,
            ControlInput {
                target: input,
                seat: SeatId::PRIMARY,
                source: ChangeSource::Keyboard,
                event: ControlEvent::Commit(UiValue::F64(8.0)),
            },
        )
        .unwrap();

    let batch = publish(&mut tree, &mut store, &mut base, &mut mount);
    let [receipt] = batch.settlements.as_slice() else {
        panic!("expected one request settlement: {batch:?}");
    };
    assert_eq!(receipt.tx.0, key.tx);
    assert!(matches!(receipt.outcome, SettlementOutcome::Applied { .. }));
    let state = base.state(control).unwrap();
    assert_eq!(state.accepted_value().as_f64(), Some(4.0));
    assert!(state.issue().is_none());
    assert_eq!(state.edit_key(), None);
    let delta = base.take_delta();
    let [
        PortDelta::ValueChanged {
            previous,
            current,
            source,
            ..
        },
    ] = delta.ports.as_slice()
    else {
        panic!("expected one canonical value change: {delta:?}");
    };
    assert_eq!(previous.as_f64(), Some(2.0));
    assert_eq!(current.as_f64(), Some(4.0));
    assert_eq!(*source, ChangeSource::Keyboard);
}

fn check_computed_readback(handler: &str, applied: bool) {
    let source = format!(
        r#"@fret(1)
state flag: Bool = true
state other: Int = 0
export component Root() {{
    row {{
        toggle(key: "toggle", value: !flag) {{
            {handler}
            row(key: "trigger") as export part trigger
        }}
    }}
}}"#
    );
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mut base = BaseRuntime::default();
    let mut mount = base
        .mount(
            &mut tree,
            &mut store,
            parse_blueprint(&source).unwrap(),
            "Root",
            Default::default(),
        )
        .unwrap();
    let root = mount.root();
    let toggle = tree.find_by_key(root, "toggle").unwrap();
    let control = base.control(toggle).unwrap();
    let target = tree.find_by_key(root, "trigger").unwrap();
    let flag = mount.module_local_path(&store, toggle, "flag").unwrap();
    let other = mount.module_local_path(&store, toggle, "other").unwrap();
    assert!(store.set(other, UiValue::I64(2)));
    assert!(store.set(other, UiValue::I64(3)));
    let state = base.state(control).unwrap();
    assert!(state.port().read_path().is_none());
    assert_eq!(state.accepted_value(), &UiValue::Bool(false));
    let key = base
        .handle(
            &mut tree,
            &mut store,
            root,
            ControlInput {
                target,
                seat: SeatId::PRIMARY,
                source: ChangeSource::Keyboard,
                event: ControlEvent::Activate,
            },
        )
        .unwrap();
    let batch = publish(&mut tree, &mut store, &mut base, &mut mount);
    let [receipt] = batch.settlements.as_slice() else {
        panic!("expected one request settlement: {batch:?}");
    };
    assert_eq!(receipt.tx.0, key.tx);
    assert_eq!(receipt.occupant, tree.occupant_id(toggle).unwrap());
    assert!(batch.actions.is_empty());
    assert_eq!(store.get(flag), Some(&UiValue::Bool(!applied)));
    assert_eq!(store.get(other), Some(&UiValue::I64(1)));
    let state = base.state(control).unwrap();
    if applied {
        let revision = store
            .revision(flag)
            .unwrap()
            .max(store.revision(other).unwrap());
        assert!(revision > store.revision(flag).unwrap());
        assert_eq!(receipt.outcome, SettlementOutcome::Applied { revision });
        assert!(state.issue().is_none());
        assert_eq!(state.edit_key(), None);
    } else {
        assert_eq!(receipt.outcome, SettlementOutcome::Rejected);
        assert!(matches!(state.issue(), Some(WriteIssue::Rejected(_))));
        assert_ne!(
            state.edit_key().unwrap(),
            key,
            "retry must use a fresh transaction"
        );
    }
    assert_eq!(state.accepted_value(), &UiValue::Bool(applied));
}

fn publish(
    tree: &mut UiTree,
    store: &mut DataStore,
    base: &mut BaseRuntime,
    mount: &mut MountedBlueprint,
) -> PublishedBatch {
    UiSurfaceRuntime::new(
        SurfaceFrame {
            tree,
            store,
            text: &mut TextLayoutCache::new(),
            paint_cache: &mut PaintCache::default(),
            draw_list: &mut DrawList::default(),
        },
        base,
    )
    .publish([mount], |_, _, _, _| {})
    .unwrap()
}

#[test]
fn resetting_and_unmounting_retires_live_controller_sessions() {
    for reset in [true, false] {
        let mut scene = LifecycleScene::new();

        let capture = scene.control("capture");
        scene.activate("arm");
        assert!(scene.base.input_capture_is_armed(capture));

        let transfer = scene.control("transfer");
        // The armed capture intercepts keys on its own seat only.
        let seat = SeatId(2);
        let slot = scene.node("slot");
        assert!(
            scene
                .tree
                .set_focus_for_seat(scene.mount.root(), seat, slot)
        );
        assert!(scene.send(InputEvent::Confirm {
            seat,
            device: fret_core::ActiveInputDevice::Gamepad,
        }));
        assert_eq!(
            scene.base.slot_transfer_picked_key(transfer),
            Some("source")
        );

        let deck = scene.control("deck");
        assert!(
            scene
                .base
                .push_toast(
                    &mut scene.tree,
                    deck,
                    Toast::new("Live", Some(Duration::from_secs(5)))
                )
                .is_some()
        );
        assert_eq!(scene.base.toast_presentations(deck).count(), 1);

        if reset {
            scene.reset(&["capture", "transfer", "deck"]);
            assert!(!scene.base.input_capture_is_armed(capture));
            assert_eq!(scene.base.slot_transfer_picked_key(transfer), None);
            assert_eq!(scene.base.toast_presentations(deck).count(), 0);
        }

        scene.unmount();
        assert!(
            [capture, transfer, deck]
                .into_iter()
                .all(|id| scene.base.state(id).is_none())
        );
        assert!(!scene.base.input_capture_is_armed(capture));
        assert_eq!(scene.base.slot_transfer_picked_key(transfer), None);
        assert_eq!(scene.base.toast_presentations(deck).count(), 0);

        for (trigger, panel, key) in [
            ("menu-trigger", "menu-content", "menu"),
            ("popup-trigger", "popup-content", "popover"),
        ] {
            let mut scene = LifecycleScene::new();
            let id = scene.control(key);
            scene.activate(trigger);
            let content = scene.node(panel);
            assert!(scene.tree.layers().contains(content), "{key} did not open");
            if reset {
                scene.reset(&[key]);
                assert_eq!(scene.control(key), id);
                assert!(
                    !scene.tree.layers().contains(content),
                    "{key} retained a layer"
                );
            }
            scene.unmount();
            assert!(scene.base.state(id).is_none());
            assert!(!scene.tree.layers().contains(content));
        }
    }
}

#[test]
fn reset_retires_pending_presses_and_preserves_mounted_tabs() {
    let mut scene = LifecycleScene::new();
    let number = scene.control("number");
    let tabs = scene.control("tabs");
    let grip = scene.center("grip");
    assert!(scene.send(PointerPhase::Down(PointerButton::Primary).at(PointerId::Mouse, grip)));
    assert_eq!(
        scene
            .tree
            .pointer_capture(PointerId::Mouse)
            .map(|capture| capture.target),
        Some(scene.node("grip"))
    );
    assert!(scene.base.state(number).unwrap().edit_key().is_none());
    scene.reset(&["number"]);
    assert!(scene.tree.pointer_capture(PointerId::Mouse).is_none());
    scene.send(PointerPhase::Move([20.0, 0.0]).at(PointerId::Mouse, [grip[0] + 20.0, grip[1]]));
    scene.send(PointerPhase::Up(PointerButton::Primary).at(PointerId::Mouse, grip));
    assert!(scene.base.state(number).unwrap().edit_key().is_none());

    scene.send(PointerPhase::Down(PointerButton::Primary).at(PointerId::Mouse, grip));
    scene.send(PointerPhase::Move([20.0, 0.0]).at(PointerId::Mouse, [grip[0] + 20.0, grip[1]]));
    let scrub = scene
        .base
        .state(number)
        .unwrap()
        .edit_key()
        .expect("live scrub");
    scene.reset(&["number"]);
    assert_eq!(scene.base.take_delta().cancelled, [scrub]);
    assert!(scene.base.state(number).unwrap().edit_key().is_none());
    assert!(scene.tree.pointer_capture(PointerId::Mouse).is_none());
    scene.send(PointerPhase::Up(PointerButton::Primary).at(PointerId::Mouse, grip));

    let header = scene.center("tab");
    assert_eq!(
        scene.tree.hit_test(scene.mount.root(), header),
        Some(scene.node("tab"))
    );
    scene.send(PointerPhase::Down(PointerButton::Middle).at(PointerId::Mouse, header));
    scene.reset(&["tabs"]);
    assert_eq!(scene.control("tabs"), tabs);
    assert_eq!(
        scene.base.part_owner(scene.node("tab")).unwrap().control,
        tabs
    );
    scene.send(PointerPhase::Up(PointerButton::Middle).at(PointerId::Mouse, header));
    assert!(
        scene.actions().is_empty(),
        "pre-reset middle press closed a tab"
    );

    scene.send(PointerPhase::Down(PointerButton::Middle).at(PointerId::Mouse, header));
    scene.send(PointerPhase::Up(PointerButton::Middle).at(PointerId::Mouse, header));
    assert!(matches!(
        scene.actions().as_slice(),
        [fret_core::UiAction::Trigger { .. }]
    ));

    // Unmount with new outstanding presses, including one that has yet to become a scrub.
    scene.send(PointerPhase::Down(PointerButton::Middle).at(PointerId::Mouse, header));
    scene.send(PointerPhase::Down(PointerButton::Primary).at(PointerId::Mouse, grip));
    scene.unmount();
    assert!(scene.base.state(number).is_none());
    assert!(scene.base.state(tabs).is_none());
    assert!(scene.tree.pointer_capture(PointerId::Mouse).is_none());
    assert!(scene.actions().is_empty());
}

struct LifecycleScene {
    tree: UiTree,
    store: DataStore,
    base: BaseRuntime,
    mount: MountedBlueprint,
}

impl LifecycleScene {
    fn new() -> Self {
        let mut tree = UiTree::new();
        let mut store = DataStore::new();
        let mut base = BaseRuntime::default();
        let source = r#"@fret(1)
action close_tab(String)
export component Root() {
    col {
        input_capture(key: "capture") {
            button(key: "arm", w: 100px, h: 24px) as export part trigger
        }
        slot_transfer(key: "transfer") {
            row(key: "slot", item_key: "source", w: 100px, h: 24px) as export part slot
        }
        toast_viewport(key: "deck") {
            row(w: 100px, h: 24px) as export part item
        }
        menu(key: "menu") {
            button(key: "menu-trigger", w: 100px, h: 24px) as export part trigger
            col(key: "menu-content") as export part content {
                menu_item(w: 100px, h: 24px)
            }
        }
        popover(key: "popover") {
            button(key: "popup-trigger", w: 100px, h: 24px) as export part trigger
            row(key: "popup-content", w: 100px, h: 24px) as export part content
        }
        tabs(key: "tabs") {
            on close(key) => emit close_tab(key)
            col {
                row as export part strip {
                    row(key: "tab", item_key: "a", w: 100px, h: 24px) as export part tab {
                        row(w: 20px, h: 24px) as export part close
                    }
                }
                row(item_key: "a", w: 100px, h: 24px) as export part panel
            }
        }
        drag_number(key: "number") {
            row {
                row(key: "grip", w: 100px, h: 24px) as export part handle
                text_input(w: 100px, h: 24px) as export part input
            }
        }
    }
}"#;
        let mount = base
            .mount(
                &mut tree,
                &mut store,
                parse_blueprint(source).unwrap(),
                "Root",
                Default::default(),
            )
            .unwrap();
        tree.layout(LayoutPass::new(ViewportMetrics::new([320.0, 280.0])));
        base.sync_layout(&mut tree);
        Self {
            tree,
            store,
            base,
            mount,
        }
    }

    fn node(&self, key: &str) -> NodeId {
        self.tree.find_by_key(self.mount.root(), key).unwrap()
    }

    fn control(&self, key: &str) -> ControlId {
        self.base.control(self.node(key)).unwrap()
    }

    fn center(&self, key: &str) -> [f32; 2] {
        crate::common::center(&self.tree, self.node(key))
    }

    fn activate(&mut self, key: &str) {
        let node = self.node(key);
        assert!(
            self.tree.set_focus_in(self.mount.root(), node),
            "focus {key}"
        );
        let stroke = KeyStroke::logical(KeyCode::Enter, Default::default());
        self.send(InputEvent::KeyDown {
            stroke: stroke.clone(),
            repeat: false,
        });
        self.send(InputEvent::KeyUp { stroke });
        self.base
            .flush(&mut self.tree, &mut self.store, &mut self.mount)
            .unwrap();
    }

    fn send(&mut self, event: InputEvent) -> bool {
        self.base
            .dispatch(
                &mut self.tree,
                &mut self.store,
                self.mount.root(),
                event,
                Default::default(),
            )
            .consumed
    }

    fn reset(&mut self, keys: &[&str]) {
        let sessions_reset = keys.iter().map(|key| self.node(key)).collect();
        self.base.reconcile(
            &mut self.tree,
            &mut self.store,
            &self.mount,
            &MountDelta {
                sessions_reset,
                ..MountDelta::default()
            },
        );
    }

    fn actions(&mut self) -> Vec<fret_core::UiAction> {
        self.store
            .publish_frame(&mut self.tree, [&mut self.mount])
            .unwrap()
            .into_actions()
            .collect()
    }

    fn unmount(&mut self) {
        let root = self.mount.root();
        self.base
            .unmount(&mut self.tree, &mut self.store, &mut self.mount);
        assert_eq!(self.tree.surface_layers(root).count(), 0);
        let frame = self.base.frame_counter() + 1;
        self.base.advance(
            &mut self.tree,
            &mut self.store,
            frame,
            Duration::from_secs(6),
        );
    }
}
