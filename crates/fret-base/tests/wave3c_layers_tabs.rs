use std::time::Duration;

use fret_base::{
    BaseRuntime, ControlEvent, ControlId, ControlInput, DismissAttempt, EditKey, FrameClockSample,
    Toast, ToastTimer, WakeDemand, WriteOutcome, WriteRejection, WriterAuthority,
};
use fret_core::{
    ChangeReason, ChangeSource, EditMode, EditPhase, InputEvent, KeyCode, KeyStroke, NavDirection,
    NodeId, PointerButton, PointerId, PseudoState, SeatId, UiAction, UiTree,
    input::PointerPhase,
    layout::{LayoutPass, ViewportMetrics},
};
use fret_data::{DataStore, UiValue, parse_blueprint, patch::MountedBlueprint};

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

    fn node(&self, key: &str) -> NodeId {
        self.tree.find_by_key(self.root(), key).unwrap()
    }

    fn control(&self, key: &str) -> ControlId {
        self.base.control(self.node(key)).unwrap()
    }

    fn value(&self, control: ControlId) -> &UiValue {
        self.base
            .state(control)
            .unwrap()
            .controlled_value()
            .accepted
    }

    fn layout(&mut self) {
        let pass = || LayoutPass::new(ViewportMetrics::new([480.0, 360.0]));
        self.tree.layout(pass());
        self.base.sync_layout(&mut self.tree);
        self.tree.layout(pass());
    }

    fn flush(&mut self) {
        self.base
            .flush(&mut self.tree, &mut self.store, &mut self.mount)
            .unwrap();
    }

    fn external(&mut self, path: &str, value: bool) {
        let path = self.store.path(path);
        assert!(self.store.set(path, UiValue::Bool(value)));
        self.flush();
        self.layout();
    }

    fn point(&self, key: &str) -> [f32; 2] {
        let bounds = self.tree.visual_bounds(self.node(key)).unwrap();
        [
            bounds.x + bounds.width / 2.0,
            bounds.y + bounds.height / 2.0,
        ]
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

    fn key(&mut self, key: KeyCode) {
        let stroke = KeyStroke::logical(key, Default::default());
        self.input(InputEvent::KeyDown {
            stroke: stroke.clone(),
            repeat: false,
        });
        self.input(InputEvent::KeyUp { stroke });
    }

    fn activate(&mut self, key: &str) -> EditKey {
        let root = self.root();
        let target = self.node(key);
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
            .unwrap()
    }

    fn actions(&mut self) -> Vec<UiAction> {
        self.store.drain_actions(&mut self.tree)
    }

    fn acknowledge(&mut self, key: EditKey, outcome: WriteOutcome) -> bool {
        self.base
            .acknowledge_write(&mut self.tree, &mut self.store, key, outcome)
    }

    fn clock(&mut self, epoch: u64, now: u64) {
        self.base.advance_with_timer_clock(
            &mut self.tree,
            &mut self.store,
            FrameClockSample {
                frame_epoch: epoch,
                dt_seconds: 0.001,
                monotonic_ns: now,
            },
        );
    }

    fn wake(&self, now: u64) -> WakeDemand {
        self.base
            .surface_timer_wake_demand(&self.tree, self.root(), now)
            .demand
    }
}

const DIALOG: &str = r#"
@fret(1)
extern shown: Bool = "shown"
state checked: Bool = false
action dismiss() = "dismiss"
action request(Bool) = "request"
action background() = "background"
template Main {
    box { width: 480px; height: 360px
        button { key: "background"; width: 80px; height: 24px; on click => emit background() }
        dialog { key: "dialog"; open: shown; dismiss-on-backdrop: true
            box @part(content) { key: "panel"; width: 160px; height: 100px
                on dismiss => emit dismiss()
                toggle { key: "option"; value <=> checked
                    box @part(trigger) { key: "inside"; width: 40px; height: 24px }
                }
            }
        }
    }
}
"#;

fn escape_attempt(scene: &mut Scene) -> DismissAttempt {
    let stroke = KeyStroke::logical(KeyCode::Escape, Default::default());
    let root = scene.root();
    assert!(
        scene
            .tree
            .dispatch(
                root,
                InputEvent::KeyDown {
                    stroke: stroke.clone(),
                    repeat: false
                },
                Default::default()
            )
            .consumed
    );
    let _ = scene
        .tree
        .dispatch(root, InputEvent::KeyUp { stroke }, Default::default());
    let mut attempts = scene.tree.drain_dismiss_attempts();
    let attempt = attempts.next().unwrap();
    assert!(attempts.next().is_none());
    attempt
}

#[test]
fn delegated_dismiss_consumes_only_the_current_opening_and_blocks_the_backdrop_click() {
    let mut scene = Scene::new(DIALOG);
    scene.external("shown", true);
    let dialog = scene.control("dialog");
    let panel = scene.node("panel");
    let inside = scene.node("inside");
    let root = scene.root();
    let opening = scene.tree.layer_open_generation(panel).unwrap();
    assert!(scene.tree.set_focus_in(root, inside));
    let backdrop = scene.point("background");
    assert!(scene.input(PointerPhase::Down(PointerButton::Primary).at(PointerId::Mouse, backdrop)));
    assert!(scene.actions().is_empty());
    assert!(scene.tree.has_pending_outside_press(panel));
    assert!(scene.input(PointerPhase::Up(PointerButton::Primary).at(PointerId::Mouse, backdrop)));
    assert!(
        matches!(scene.actions().as_slice(), [UiAction::Trigger { source, .. }] if *source == panel)
    );
    assert_eq!(scene.value(dialog), &UiValue::Bool(true));
    assert_eq!(scene.tree.layer_open_generation(panel), Some(opening));
    assert_eq!(scene.tree.focused(), Some(inside));
    scene.activate("inside");
    scene.flush();
    assert_eq!(scene.value(scene.control("option")), &UiValue::Bool(true));

    let stale = escape_attempt(&mut scene);
    scene.external("shown", false);
    assert_eq!(scene.tree.layer_open_generation(panel), None);
    scene.external("shown", true);
    assert_ne!(scene.tree.layer_open_generation(panel), Some(opening));
    let current = escape_attempt(&mut scene);
    scene
        .base
        .dismiss_attempt(&mut scene.tree, &mut scene.store, stale);
    assert!(scene.actions().is_empty());
    assert!(scene.tree.is_current_dismiss_attempt(current));
    assert!(
        scene
            .base
            .dismiss_attempt(&mut scene.tree, &mut scene.store, current)
    );
    assert!(
        matches!(scene.actions().as_slice(), [UiAction::Trigger { source, .. }] if *source == panel)
    );
    scene
        .base
        .dismiss_attempt(&mut scene.tree, &mut scene.store, current);
    assert!(scene.actions().is_empty());
    assert!(
        scene
            .base
            .overlay_state(&scene.tree, dialog)
            .unwrap()
            .presented
    );
}

#[test]
fn rejected_bool_port_close_leaves_the_focus_and_opening_intact() {
    let source = DIALOG.replace(
        "open: shown",
        "open: shown; on open-change(value) => emit request(value)",
    );
    let mut scene = Scene::new(&source);
    scene.external("shown", true);
    let dialog = scene.control("dialog");
    let panel = scene.node("panel");
    let inside = scene.node("inside");
    let root = scene.root();
    assert!(scene.tree.set_focus_in(root, inside));
    let generation = scene.tree.layer_open_generation(panel).unwrap();
    scene.key(KeyCode::Escape);
    let actions = scene.actions();
    assert!(matches!(
        actions.as_slice(),
        [UiAction::Trigger {
            payload: Some(UiValue::Bool(false)),
            ..
        }]
    ));
    let edit = scene.base.edit_key_for_action(&actions[0]).unwrap();
    assert!(scene.acknowledge(
        edit,
        WriteOutcome::Rejected(WriteRejection {
            code: "busy".into(),
            message: "Save in progress".into(),
        })
    ));
    assert_eq!(scene.value(dialog), &UiValue::Bool(true));
    assert_eq!(scene.tree.layer_open_generation(panel), Some(generation));
    assert_eq!(scene.tree.focused(), Some(inside));
    assert!(scene.actions().is_empty());
    let late_acceptance = WriteOutcome::Accepted {
        canonical: UiValue::Bool(false),
        revision: u64::MAX,
    };
    assert!(!scene.acknowledge(edit, late_acceptance));
}

const TOAST: &str = r#"
@fret(1)
template Main {
    box { width: 480px; height: 360px
        toast_viewport { key: "deck"; width: 150px; height: 40px
            box @part(item) { key: "card"; width: 150px; height: 40px
                box { key: "grab"; width: 40px; height: 40px }
            }
        }
    }
}
"#;

const SECOND: u64 = 1_000_000_000;

#[test]
fn toast_expires_once_at_the_injected_deadline() {
    let mut scene = Scene::new(TOAST);
    let deck = scene.control("deck");
    let card = scene.node("card");
    let toast = scene
        .base
        .push_toast(
            &mut scene.tree,
            deck,
            Toast::new("Ready", Some(Duration::from_secs(1))),
        )
        .unwrap();
    let occupant = scene.tree.occupant_id(card).unwrap();
    scene.clock(1, 8 * SECOND);
    let deadline = 9 * SECOND;
    assert_eq!(
        scene.wake(8 * SECOND),
        WakeDemand::OneShotDeadline {
            deadline_ns: deadline
        }
    );
    scene.clock(2, deadline - 1);
    scene.clock(2, deadline);
    assert_eq!(
        scene.base.toast_presentations(deck).next().unwrap().timer,
        ToastTimer::Running(Duration::from_nanos(1))
    );
    assert_eq!(
        scene.wake(deadline - 1),
        WakeDemand::OneShotDeadline {
            deadline_ns: deadline
        }
    );
    scene.clock(3, deadline);
    assert!(scene.base.toast_presentations(deck).next().is_none());
    assert!(!occupant.is_live_in(&scene.tree));
    let replacement_epoch = scene.tree.occupant_epoch(card).unwrap();
    scene.clock(4, 12 * SECOND);
    assert_eq!(scene.tree.occupant_epoch(card), Some(replacement_epoch));
    assert!(!scene.base.dismiss_toast(&mut scene.tree, deck, toast));
    assert_eq!(scene.wake(12 * SECOND), WakeDemand::Parked);
}

#[test]
fn persistent_suspended_and_hover_paused_toasts_park_their_deadlines() {
    let mut scene = Scene::new(TOAST);
    let deck = scene.control("deck");
    scene.clock(1, 0);
    let persistent = scene
        .base
        .push_toast(&mut scene.tree, deck, Toast::new("Persistent", None))
        .unwrap();
    assert_eq!(scene.wake(0), WakeDemand::Parked);
    assert!(scene.base.dismiss_toast(&mut scene.tree, deck, persistent));
    scene
        .base
        .push_toast(
            &mut scene.tree,
            deck,
            Toast::new("Timed", Some(Duration::from_secs(1))),
        )
        .unwrap();
    scene.layout();
    scene.clock(2, SECOND / 4);
    let point = scene.point("card");
    scene.input(InputEvent::PointerMove {
        id: PointerId::Mouse,
        point,
        delta: [0.0; 2],
    });
    assert_eq!(scene.wake(SECOND / 4), WakeDemand::Parked);
    assert!(
        !scene
            .base
            .surface_has_timed_controls(&scene.tree, scene.root())
    );
    scene.clock(3, 5 * SECOND);
    assert_eq!(
        scene.base.toast_presentations(deck).next().unwrap().timer,
        ToastTimer::Paused(Duration::from_millis(750))
    );
    scene.input(InputEvent::PointerLeave {
        id: PointerId::Mouse,
    });
    assert!(scene.base.set_toast_suspended(&mut scene.tree, deck, true));
    assert_eq!(scene.wake(5 * SECOND), WakeDemand::Parked);
    scene.clock(4, 6 * SECOND);
    assert!(scene.base.set_toast_suspended(&mut scene.tree, deck, false));
    let deadline = 6 * SECOND + 750_000_000;
    assert_eq!(
        scene.wake(6 * SECOND),
        WakeDemand::OneShotDeadline {
            deadline_ns: deadline
        }
    );
    scene.clock(5, deadline);
    assert!(scene.base.toast_presentations(deck).next().is_none());
}

#[test]
fn toast_swipe_cannot_dismiss_after_the_pressed_occupant_retires() {
    let mut scene = Scene::new(TOAST);
    let deck = scene.control("deck");
    scene
        .base
        .push_toast(&mut scene.tree, deck, Toast::new("Keep", None))
        .unwrap();
    scene.layout();
    let pointer = PointerId::Mouse;
    let start = scene.point("grab");
    let end = [start[0] + 60.0, start[1]];
    scene.input(PointerPhase::Down(PointerButton::Primary).at(pointer, start));
    scene.input(InputEvent::PointerMove {
        id: pointer,
        point: end,
        delta: [60.0, 0.0],
    });
    assert_eq!(
        scene.tree.pointer_capture(pointer).unwrap().target,
        scene.node("card")
    );
    scene.tree.retire_occupant(scene.node("grab")).unwrap();
    scene.input(InputEvent::PointerMove {
        id: pointer,
        point: end,
        delta: [0.0; 2],
    });
    assert!(scene.tree.pointer_capture(pointer).is_none());
    scene.input(PointerPhase::Up(PointerButton::Primary).at(pointer, end));
    assert_eq!(scene.base.toast_presentations(deck).count(), 1);
}

const TABS: &str = r#"
@fret(1)
state selected: RowKey = "a"
action select(RowKey) = "select"
action close(RowKey) = "close"
template Main {
    tabs { key: "tabs"; value: selected
        on change(value) => emit select(value)
        on close(tab) => emit close(tab.key)
        box @part(tab) { key: "a"; width: 48px; height: 24px }
        box @part(tab) { key: "b"; width: 48px; height: 24px }
        box @part(tab) { key: "c"; width: 48px; height: 24px }
    }
}
"#;

#[test]
fn queued_automatic_tab_activation_retires_with_its_header() {
    let mut scene = Scene::new(TABS);
    let root = scene.root();
    let tabs = scene.control("tabs");
    let a = scene.node("a");
    let c = scene.node("c");
    assert!(scene.tree.set_focus_in(root, a));
    scene.key(KeyCode::Arrow(NavDirection::Right));
    let actions = scene.actions();
    assert!(
        matches!(actions.as_slice(), [UiAction::Trigger { payload: Some(value), .. }] if value.as_str() == Some("b"))
    );
    let first = scene.base.edit_key_for_action(&actions[0]).unwrap();
    scene.key(KeyCode::Arrow(NavDirection::Right));
    assert_eq!(scene.tree.focused(), Some(c));
    assert!(scene.actions().is_empty());
    assert_eq!(scene.value(tabs).as_str(), Some("a"));
    scene.tree.retire_occupant(c).unwrap();
    assert!(scene.acknowledge(
        first,
        WriteOutcome::Accepted {
            canonical: "b".into(),
            revision: 10
        }
    ));
    assert_eq!(scene.value(tabs).as_str(), Some("b"));
    assert!(scene.actions().is_empty());
}

#[test]
fn two_way_tabs_commit_selection_and_drop_a_retired_middle_press() {
    let mut scene = Scene::new(&TABS.replace("value: selected", "value <=> selected"));
    let tabs = scene.control("tabs");
    scene.activate("b");
    scene.flush();
    assert_eq!(scene.value(tabs).as_str(), Some("b"));
    let path = scene
        .store
        .find_path(&scene.mount.namespace().qualify("selected"))
        .unwrap();
    assert_eq!(scene.store.get(path).and_then(UiValue::as_str), Some("b"));
    scene.layout();
    let point = scene.point("b");
    let pointer = PointerId::Mouse;
    let down = PointerPhase::Down(PointerButton::Middle).at(pointer, point);
    let up = PointerPhase::Up(PointerButton::Middle).at(pointer, point);
    scene.input(down.clone());
    scene.tree.retire_occupant(scene.node("b")).unwrap();
    scene.input(up.clone());
    assert!(scene.actions().is_empty());
    scene.input(down);
    scene.input(up);
    assert!(
        matches!(scene.actions().as_slice(), [UiAction::Trigger { payload: Some(key), .. }] if key.as_str() == Some("b"))
    );
}

const DISCLOSURE: &str = r#"
@fret(1)
extern expanded: Bool = "expanded"
action request(Bool) = "request"
template Main {
    collapsible { key: "fold"; open: expanded; reveal-duration: 0
        on open-change(value) => emit request(value)
        box @part(trigger) { key: "trigger" }
        box @part(content) { key: "content" }
    }
}
"#;

#[test]
fn disclosure_requests_open_and_atomic_two_way_writes_validate_the_trigger_occupant() {
    let mut controlled = Scene::new(DISCLOSURE);
    controlled.external("expanded", false);
    let fold = controlled.control("fold");
    let edit = controlled.activate("trigger");
    assert_eq!(controlled.value(fold), &UiValue::Bool(false));
    assert!(matches!(
        controlled.actions().as_slice(),
        [UiAction::Trigger {
            payload: Some(UiValue::Bool(true)),
            ..
        }]
    ));
    let opened = || WriteOutcome::Accepted {
        canonical: UiValue::Bool(true),
        revision: 10,
    };
    assert!(controlled.acknowledge(edit, opened()));
    assert!(
        controlled
            .tree
            .pseudo_state(controlled.node("content"))
            .contains(PseudoState::OPEN)
    );

    let mut two_way =
        Scene::new(&DISCLOSURE.replace("open: expanded", "open <=> expanded; atomic-change: true"));
    two_way.external("expanded", false);
    let fold = two_way.control("fold");
    let trigger = two_way.node("trigger");
    let root = two_way.tree.occupant_id(two_way.node("fold")).unwrap();
    assert!(matches!(
        two_way
            .base
            .resolve_writer_authority(&two_way.tree, &two_way.store, root),
        WriterAuthority::HostPath(_)
    ));
    let retired = two_way.activate("trigger");
    assert!(matches!(
        two_way.tree.pending_actions(),
        [UiAction::SetPath {
            phase: EditPhase::Commit,
            mode: EditMode::Absolute(UiValue::Bool(true)),
            reason: ChangeReason::TriggerToggle,
            ..
        }]
    ));
    two_way.tree.retire_occupant(trigger).unwrap();
    assert!(two_way.actions().is_empty());
    assert!(!two_way.acknowledge(retired, opened()));
    assert_eq!(two_way.value(fold), &UiValue::Bool(false));
    let current = two_way.activate("trigger");
    assert_ne!(retired, current);
    assert_eq!(two_way.actions().len(), 1);
    assert!(two_way.acknowledge(current, opened()));
    assert_eq!(two_way.value(fold), &UiValue::Bool(true));
}
