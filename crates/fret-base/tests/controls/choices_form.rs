use std::time::Duration;

use fret_base::{
    BaseRuntime, ControlAttachErrorKind, ControlEvent, ControlInput, DraftPhase, WriteIssue,
    WriteOutcome, WriteRejection,
};
use fret_core::{
    ChangeSource, EditMode, EditPhase, InputEvent, InputRoutePolicy, KeyCode, KeyStroke,
    NavDirection, NodeId, PointerButton, PointerId, PseudoState, SeatId, UiAction, UiTree,
    input::{GestureSpec, InputRoutingVerdict, PointerPhase},
    layout::{LayoutPass, ViewportMetrics},
    semantics::{
        Orientation, SemanticActionRequest, SemanticsActions, SemanticsFlags, SemanticsRole,
    },
    text::TextLayoutCache,
};
use fret_data::{DataStore, UiValue, parse_blueprint, patch::MountedBlueprint};

const RACK: &str = r#"
@fret(1)
action strike(String) = "strike"
extern powered: Bool
extern initial_filters: List<String>
extern route: String
action seal() = "seal"
action wrench() = "wrench"
action route_change() = "route_change"
export component SignalRack() {
    col {
        base_button {
            on press => emit strike("signal")
            row(h: 32px) {
                row &lever(key: "lever", w: 88px, h: 32px) as export part trigger
            }
        }
        hold_button(hold_duration: 400ms, cancel_threshold: 6px) {
            on press => emit seal()
            row(
                key: "seal-pad",
                h: 34px,
                w: 100px,
                a11y_label: "Seal",
            ) as export part trigger
        }
        switch &circuit(value <=> powered) {
            row &wire(key: "wire", h: 30px, a11y_label: "Power") as export part trigger
        }
        checkbox &latch(default_value: null) {
            text &lock("Latch", key: "lock", h: 30px) as export part trigger
        }
        checkbox_group &filters(key: "filters", default_value: initial_filters) {
            text("All", key: "all-filters", h: 27px) as export part trigger
            row(h: 28px) {
                text("Lime", key: "lime-chip", item_key: "lime", w: 80px) as export part item
                text("Ash", key: "ash-chip", item_key: "ash", w: 80px) as export part item
                text(
                    "Clay",
                    key: "clay-chip",
                    item_key: "clay",
                    w: 80px,
                    disabled: true,
                ) as export part item
            }
        }
        radio_group &routes(key: "routes", orientation: "horizontal", direction: .rtl, value: route) {
            on change => emit route_change()
            row(h: 34px) {
                text("Canal", key: "canal-pad", item_key: "canal", w: 80px) as export part item
                text("Hill", key: "hill-pad", item_key: "hill", w: 80px, disabled: true) as export part item
                text("Harbor", key: "harbor-pad", item_key: "harbor", w: 80px) as export part item
                text("Forest", key: "forest-pad", item_key: "forest", w: 80px) as export part item
            }
        }
        toggle_group &marks(key: "marks", multiple: true, allow_empty: false) {
            row(h: 34px) {
                text("Pin", key: "pin-pad", item_key: "pin", w: 80px) as export part item
                text("Flag", key: "flag-pad", item_key: "flag", w: 80px) as export part item
            }
        }
        toggle_group &marker(key: "marker") {
            text("Dot", key: "dot-pad", item_key: "dot", h: 27px) as export part item
        }
        toolbar &bench(key: "bench", orientation: "vertical") {
            col {
                button(key: "wrench-pad", value: "Wrench", h: 30px) as export part item {
                    on click => emit wrench()
                }
                button(key: "clamp-pad", value: "Clamp", h: 30px) as export part item
                toggle &lathe(key: "lathe") as export part item {
                    text("Lathe", key: "lathe-pad", h: 30px) as export part trigger
                }
            }
        }
        button(key: "exit-pad", value: "Exit", h: 30px)
    }
}
"#;

const LEDGER: &str = r#"
@fret(1)
action archive() = "archive"
extern frozen: Bool
extern host_error: String?
extern weight: Number
export component LedgerPage() {
    col {
        form &ledger(key: "ledger") {
            on submit => emit archive()
            col {
                fieldset &details(disabled: frozen) {
                    text &heading("Record") as export part label
                    field &origin(key: "origin", required: true, required_message: "Name the origin") {
                        col {
                            text("Origin", key: "origin-label") as export part label
                            text_input(key: "origin-editor", h: 34px, w: 240px) as export part input
                            text("", key: "origin-error", h: 24px) as export part error
                        }
                    }
                    field &destination(required: true) {
                        text_input(key: "destination-editor", h: 34px, w: 240px) as export part input
                        text("", key: "destination-error", h: 24px) as export part error
                    }
                    field &amount(key: "amount", error: host_error) {
                        row as export part input {
                            drag_number &weight(key: "weight", value <=> weight, min: 0, max: 100) {
                                text_input(key: "weight-editor", h: 34px, w: 240px) as export part input
                            }
                        }
                        text("", key: "weight-error", h: 24px) as export part error
                    }
                }
                row(key: "archive-pad", h: 32px, a11y_label: "Archive") as export part trigger
                row &divider(key: "divider", h: 16px)
            }
        }
    }
}
"#;

struct Harness {
    tree: UiTree,
    store: DataStore,
    runtime: BaseRuntime,
    mount: MountedBlueprint,
    text: TextLayoutCache,
}

impl Harness {
    fn new(source: &str, template: &str) -> Self {
        Self::with_externs(source, template, [])
    }

    fn with_externs<'a>(
        source: &str,
        template: &str,
        externs: impl IntoIterator<Item = (&'a str, UiValue)>,
    ) -> Self {
        let mut store = DataStore::new();
        for (path, value) in [
            ("powered", UiValue::Bool(false)),
            ("initial_filters", list(&["lime"])),
            ("route", UiValue::from("canal")),
            ("weight", UiValue::F64(25.0)),
            ("host_error", UiValue::Null),
            ("frozen", UiValue::Bool(false)),
            ("pending", UiValue::Bool(true)),
            ("subject", UiValue::from("")),
        ]
        .into_iter()
        .chain(externs)
        {
            let path = store.path(path);
            let _ = store.set(path, value);
        }
        let (runtime, tree, store, mount) = crate::common::mount(source, template, store);
        let mut ui = Self {
            tree,
            store,
            runtime,
            mount,
            text: TextLayoutCache::new(),
        };
        ui.layout();
        ui
    }

    fn layout(&mut self) {
        self.tree.layout(
            LayoutPass::new(ViewportMetrics::new([360.0, 640.0])).with_text(&mut self.text, 1.0),
        );
    }

    fn node(&self, key: &str) -> NodeId {
        self.mount
            .live_nodes()
            .find(|&node| {
                crate::fixture::matches_key(&self.tree, &self.store, &self.mount, node, key)
                    || self
                        .tree
                        .semantic_node(node)
                        .is_some_and(|semantics| semantics.test_id.as_deref() == Some(key))
            })
            .unwrap()
    }

    fn control(&self, key: &str) -> &fret_base::ControlState {
        self.runtime
            .state(self.runtime.control(self.node(key)).unwrap())
            .unwrap()
    }

    fn focus(&mut self, key: &str) {
        let target = self.node(key);
        assert!(self.tree.set_focus_in(self.mount.root(), target));
    }

    fn dispatch(&mut self, event: InputEvent) -> fret_core::InputResponse {
        self.runtime.dispatch(
            &mut self.tree,
            &mut self.store,
            self.mount.root(),
            event,
            Default::default(),
        )
    }

    fn key(&mut self, key: KeyCode) {
        let _ = self.dispatch(crate::common::key_down(key));
    }

    fn tap_space(&mut self) {
        self.key(KeyCode::Space);
        self.dispatch(InputEvent::KeyUp {
            stroke: KeyStroke::logical(KeyCode::Space, Default::default()),
        });
    }

    fn pointer(&mut self, key: &str, down: bool) -> [f32; 2] {
        let bounds = self.tree.visual_bounds(self.node(key)).unwrap();
        let point = [
            bounds.x + bounds.width / 2.0,
            bounds.y + bounds.height / 2.0,
        ];
        let id = PointerId::Mouse;
        let button = PointerButton::Primary;
        let _ = self.dispatch(if down {
            InputEvent::PointerDown { id, button, point }
        } else {
            InputEvent::PointerUp { id, button, point }
        });
        point
    }

    fn advance(&mut self, frame: u64, millis: u64) {
        self.runtime.advance(
            &mut self.tree,
            &mut self.store,
            frame,
            Duration::from_millis(millis),
        );
    }

    fn action_count(&mut self, name: &str) -> usize {
        self.store
            .publish_frame(&mut self.tree, [])
            .unwrap()
            .into_actions()
            .filter(|action| match action {
                UiAction::Trigger { action, .. } => self
                    .store
                    .action_interner()
                    .resolve(*action)
                    .is_some_and(|resolved| resolved.ends_with(name)),
                _ => false,
            })
            .count()
    }

    fn attr(&self, node: &str, key: &str) -> Option<&str> {
        self.tree.state_attr(self.node(node), key)
    }

    fn semantics(&self, target: &str) -> fret_core::semantics::SemanticsNode {
        self.tree.semantic_node(self.node(target)).unwrap()
    }

    fn activate(&mut self, target: &str) -> Option<fret_base::EditKey> {
        self.send(target, ControlEvent::Activate)
    }

    fn send(&mut self, target: &str, event: ControlEvent) -> Option<fret_base::EditKey> {
        let target = self.node(target);
        self.runtime.handle(
            &mut self.tree,
            &mut self.store,
            self.mount.root(),
            ControlInput {
                target,
                source: ChangeSource::Keyboard,
                seat: SeatId::PRIMARY,
                event,
            },
        )
    }

    fn set(&mut self, path: &str, value: UiValue) {
        let path = self.store.path(path);
        assert!(self.store.set(path, value));
        self.runtime
            .flush(&mut self.tree, &mut self.store, &mut self.mount)
            .unwrap();
        self.layout();
    }
}

fn list(keys: &[&str]) -> UiValue {
    UiValue::from(
        keys.iter()
            .map(|&key| UiValue::from(key))
            .collect::<Vec<_>>(),
    )
}

#[test]
fn trigger_uses_core_press_and_keyboard_activation_once() {
    let mut ui = Harness::new(RACK, "SignalRack");
    ui.pointer("lever", true);
    assert!(
        ui.tree
            .pseudo_state(ui.node("lever"))
            .contains(PseudoState::ACTIVE)
    );
    assert_eq!(ui.action_count("strike"), 0);
    ui.pointer("lever", false);
    assert!(
        !ui.tree
            .pseudo_state(ui.node("lever"))
            .contains(PseudoState::ACTIVE)
    );
    assert_eq!(ui.action_count("strike"), 1);
    ui.focus("lever");
    ui.key(KeyCode::Space);
    assert!(
        ui.tree
            .pseudo_state(ui.node("lever"))
            .contains(PseudoState::ACTIVE)
    );
    assert_eq!(ui.action_count("strike"), 0);
    let _ = ui.dispatch(InputEvent::KeyUp {
        stroke: KeyStroke::logical(KeyCode::Space, Default::default()),
    });
    let mut actions = ui
        .store
        .publish_frame(&mut ui.tree, [])
        .unwrap()
        .into_actions();
    assert!(matches!(actions.next(), Some(UiAction::Trigger {
        payload: Some(UiValue::Str(payload)), ..
    }) if payload.as_ref() == "signal"));
    assert!(actions.next().is_none());
    drop(actions);
    ui.key(KeyCode::Enter);
    assert_eq!(ui.action_count("strike"), 1);
    assert_eq!(ui.semantics("lever").role, SemanticsRole::Button);
    let mut disabled = Harness::new(
        &RACK.replace("base_button {", "base_button(disabled: true) {"),
        "SignalRack",
    );
    disabled.pointer("lever", true);
    disabled.pointer("lever", false);
    assert!(disabled.activate("lever").is_none());
    assert_eq!(disabled.action_count("strike"), 0);
    assert!(
        disabled
            .semantics("lever")
            .flags
            .contains(SemanticsFlags::DISABLED)
    );
}

#[test]
fn loading_button_keeps_focus_and_blocks_pointer_keyboard_and_semantic_activation() {
    let mut ui = Harness::new(
        r#"@fret(1)
action save() = "save"
extern pending: Bool
export component SaveButton() {
    base_button(key: "save", loading: pending, w: 100px, h: 32px) {
        on press => emit save()
    }
}"#,
        "SaveButton",
    );
    ui.set("pending", UiValue::Bool(false));
    ui.focus("save");
    ui.key(KeyCode::Space);
    ui.set("pending", UiValue::Bool(true));
    let button = ui.node("save");
    assert_eq!(ui.tree.focused(), Some(button));
    assert_eq!(ui.attr("save", "data-loading"), Some("true"));
    assert_eq!(ui.semantics("save").properties.unwrap().busy, Some(true));
    assert!(
        ui.semantics("save")
            .flags
            .contains(SemanticsFlags::DISABLED)
    );
    assert!(
        !ui.semantics("save")
            .actions
            .contains(SemanticsActions::ACTIVATE)
    );
    ui.dispatch(InputEvent::KeyUp {
        stroke: KeyStroke::logical(KeyCode::Space, Default::default()),
    });
    ui.key(KeyCode::Enter);
    ui.pointer("save", true);
    ui.pointer("save", false);
    let request = SemanticActionRequest::new(&ui.tree, button, SemanticsActions::ACTIVATE, None);
    assert!(
        !ui.runtime
            .dispatch_semantic_detailed(
                &mut ui.tree,
                &mut ui.store,
                ui.mount.root(),
                SeatId::PRIMARY,
                request,
            )
            .handled
    );
    assert!(ui.activate("save").is_none());
    assert_eq!(ui.action_count("save"), 0);
    assert_eq!(ui.tree.focused(), Some(button));

    ui.set("pending", UiValue::Bool(false));
    assert_eq!(ui.attr("save", "data-loading"), None);
    assert_eq!(
        ui.semantics("save").properties.and_then(|props| props.busy),
        None
    );
    ui.pointer("save", true);
    ui.set("pending", UiValue::Bool(true));
    ui.set("pending", UiValue::Bool(false));
    ui.pointer("save", false);
    assert_eq!(ui.action_count("save"), 0);
    ui.pointer("save", true);
    ui.pointer("save", false);
    assert_eq!(ui.action_count("save"), 1);
}

#[test]
fn automatic_radio_continues_to_the_latest_focused_item_after_receipt() {
    for (reject, move_focus) in [(false, false), (true, false), (false, true)] {
        let mut ui = Harness::new(RACK, "SignalRack");
        ui.focus("canal-pad");
        ui.key(KeyCode::Arrow(NavDirection::Left));
        let pending = ui.control("routes").edit_key().unwrap();
        assert_eq!(ui.control("routes").draft_value(), Some(&"harbor".into()));
        ui.key(KeyCode::Arrow(NavDirection::Left));
        assert_eq!(ui.tree.focused(), Some(ui.node("forest-pad")));
        assert_eq!(ui.control("routes").edit_key(), Some(pending));
        if move_focus {
            ui.focus("wire");
            ui.focus("forest-pad");
        }
        let outcome = if reject {
            WriteOutcome::Rejected(WriteRejection {
                code: "veto".into(),
                message: "Selection vetoed".into(),
            })
        } else {
            WriteOutcome::Accepted {
                canonical: "harbor".into(),
                revision: 1,
            }
        };
        assert!(
            ui.runtime
                .acknowledge_write(&mut ui.tree, &mut ui.store, pending, outcome)
        );
        if move_focus {
            assert_eq!(ui.control("routes").edit_key(), None);
        } else {
            let next = ui.control("routes").edit_key().unwrap();
            assert_ne!(next, pending);
            assert_eq!(
                ui.control("routes").draft_phase(),
                Some(DraftPhase::Settling)
            );
            assert_eq!(ui.control("routes").draft_value(), Some(&"forest".into()));
        }
    }
}

#[test]
fn raw_gamepad_south_holds_for_its_seat_and_releases_without_confirm() {
    let mut ui = Harness::new(RACK, "SignalRack");
    let seat = SeatId(1);
    let target = ui.node("seal-pad");
    assert!(ui.tree.set_focus_for_seat(ui.mount.root(), seat, target));
    let gamepad = |seat, pressed| InputEvent::GamepadButton {
        seat,
        button: KeyCode::GamepadSouth,
        pressed,
        repeat: false,
    };
    assert!(ui.dispatch(gamepad(seat, true)).consumed);
    assert_eq!(ui.attr("seal-pad", "data-state"), Some("holding"));
    ui.advance(1, 50);
    ui.dispatch(gamepad(seat, false));
    assert_eq!(ui.attr("seal-pad", "data-state"), Some("idle"));
    assert_eq!(ui.action_count("seal"), 0);

    assert!(ui.dispatch(gamepad(seat, true)).consumed);
    for frame in 2..=8 {
        ui.advance(frame, 50);
    }
    assert_eq!(ui.action_count("seal"), 0);
    ui.dispatch(gamepad(SeatId::PRIMARY, false));
    ui.advance(9, 50);
    assert_eq!(ui.attr("seal-pad", "data-state"), Some("complete"));
    let actions: Vec<_> = ui
        .store
        .publish_frame(&mut ui.tree, [])
        .unwrap()
        .into_actions()
        .collect();
    assert!(
        matches!(actions.as_slice(), [UiAction::Trigger { source_kind: ChangeSource::Gamepad, seat: origin, .. }] if *origin == seat)
    );
    ui.dispatch(gamepad(seat, false));
    assert_eq!(ui.attr("seal-pad", "data-state"), Some("idle"));
    assert_eq!(ui.action_count("seal"), 0);
}

#[test]
fn hold_tracks_caller_time_and_cancels_early_release_escape_and_pointer_travel() {
    let mut ui = Harness::new(RACK, "SignalRack");
    ui.pointer("seal-pad", true);
    ui.advance(1, 100);
    let progress: f32 = ui
        .attr("seal-pad", "data-progress")
        .unwrap()
        .parse()
        .unwrap();
    assert!((progress - 0.125).abs() < f32::EPSILON);
    ui.pointer("seal-pad", false);
    ui.advance(2, 400);
    assert_eq!(ui.attr("seal-pad", "data-state"), Some("idle"));
    assert_eq!(ui.action_count("seal"), 0);

    let [x, y] = ui.pointer("seal-pad", true);
    let _ = ui.dispatch(InputEvent::PointerMove {
        id: PointerId::Mouse,
        point: [x + 8.0, y],
        delta: [8.0, 0.0],
    });
    ui.pointer("seal-pad", false);
    ui.advance(3, 400);
    assert_eq!(ui.action_count("seal"), 0);

    ui.pointer("seal-pad", true);
    let _ = ui.dispatch(InputEvent::PointerLeave {
        id: PointerId::Mouse,
    });
    ui.advance(4, 400);
    assert_eq!(ui.attr("seal-pad", "data-state"), Some("idle"));
    assert_eq!(ui.action_count("seal"), 0);
    ui.pointer("seal-pad", false);

    ui.focus("seal-pad");
    ui.key(KeyCode::Space);
    ui.key(KeyCode::Escape);
    ui.advance(5, 400);
    assert_eq!(ui.action_count("seal"), 0);
    ui.key(KeyCode::Space);
    ui.advance(6, 399);
    assert_eq!(ui.action_count("seal"), 0);
    assert_eq!(ui.attr("seal-pad", "data-state"), Some("holding"));
    for frame in 7..=13 {
        ui.advance(frame, 50);
    }
    assert_eq!(ui.attr("seal-pad", "data-state"), Some("complete"));
    ui.advance(14, 400);
    let _ = ui.dispatch(InputEvent::KeyUp {
        stroke: KeyStroke::logical(KeyCode::Space, Default::default()),
    });
    assert_eq!(ui.action_count("seal"), 1);
    assert_eq!(ui.attr("seal-pad", "data-state"), Some("idle"));

    ui.pointer("seal-pad", true);
    for frame in 15..=22 {
        ui.advance(frame, 50);
    }
    ui.pointer("seal-pad", false);
    assert_eq!(ui.action_count("seal"), 1);
    assert_eq!(ui.attr("seal-pad", "data-state"), Some("idle"));
}

#[test]
fn pointer_hold_uses_the_arena_deadline_and_emits_once() {
    let mut ui = Harness::new(RACK, "SignalRack");
    ui.pointer("seal-pad", true);
    let deadline = ui.tree.next_gesture_deadline().unwrap();
    assert_eq!(deadline, 400_000_000);
    assert!(ui.tree.advance_gestures(deadline - 1).is_empty());
    ui.advance(1, 0);
    assert_eq!(ui.action_count("seal"), 0);
    let events = ui.tree.advance_gestures(deadline);
    assert!(events.iter().any(|event| {
        matches!(
            event.spec,
            GestureSpec::Hold {
                min_duration_ms: 400
            }
        )
    }));
    ui.advance(2, 0);
    assert_eq!(ui.action_count("seal"), 1);
    ui.pointer("seal-pad", false);
    ui.advance(3, 400);
    assert_eq!(ui.action_count("seal"), 0);
}

#[test]
fn secondary_press_retires_the_hold_before_context_input() {
    let mut ui = Harness::new(RACK, "SignalRack");
    let point = ui.pointer("seal-pad", true);
    let pointer = PointerId::Mouse;
    let primary = PointerButton::Primary;
    let secondary = PointerButton::Secondary;
    let deadline = ui.tree.next_gesture_deadline().unwrap();

    let cancel = ui.dispatch(PointerPhase::Down(secondary).at(pointer, point));
    assert_eq!(cancel.verdict, InputRoutingVerdict::CleanupOnly);
    assert!(cancel.consumed);
    assert!(ui.tree.pointer_capture(pointer).is_none());
    assert!(ui.tree.next_gesture_deadline().is_none());
    ui.dispatch(PointerPhase::Up(secondary).at(pointer, point));
    ui.dispatch(PointerPhase::Up(primary).at(pointer, point));
    assert!(ui.tree.advance_gestures(deadline).is_empty());
    ui.advance(1, 0);
    assert_eq!(ui.action_count("seal"), 0);

    ui.pointer("seal-pad", true);
    let deadline = ui.tree.next_gesture_deadline().unwrap();
    let _ = ui.tree.advance_gestures(deadline);
    ui.advance(2, 0);
    assert_eq!(ui.action_count("seal"), 1);
}

#[test]
fn wrapped_choices_activate_on_their_single_root_trigger() {
    let mut ui = Harness::new(
        r#"@fret(1)
action activated()
export component Checkbox() wraps headless::Checkbox {
    row(key: "check", w: 120dp, h: 32dp) as export part trigger {
        on click => emit activated()
        text("Check", selectable: false)
    }
}
export component Switch() wraps headless::Switch {
    row(key: "switch", w: 120dp, h: 32dp) as export part trigger {
        on click => emit activated()
        text("Switch", selectable: false)
    }
}
export component Toggle() wraps headless::Toggle {
    row(key: "toggle", w: 120dp, h: 32dp) as export part trigger {
        on click => emit activated()
        text("Toggle", selectable: false)
    }
}
export component Page() {
    col {
        Checkbox()
        Switch()
        Toggle()
    }
}
"#,
        "Page",
    );
    for (key, role) in [
        ("check", SemanticsRole::CheckBox),
        ("switch", SemanticsRole::Switch),
        ("toggle", SemanticsRole::Button),
    ] {
        let node = ui.node(key);
        assert_eq!(ui.mount.self_part(node), Some("trigger"));
        assert_eq!(
            ui.control(key).part(fret_base::PartId("trigger")),
            Some(node)
        );
        assert_eq!(ui.semantics(key).role, role);
        assert!(
            ui.semantics(key)
                .actions
                .contains(SemanticsActions::ACTIVATE)
        );
        assert_eq!(ui.control(key).accepted_value(), &UiValue::Bool(false));

        ui.pointer(key, true);
        ui.pointer(key, false);
        assert_eq!(ui.tree.focused(), Some(node));
        assert_eq!(ui.control(key).accepted_value(), &UiValue::Bool(true));
        assert!(ui.tree.pseudo_state(node).contains(PseudoState::CHECKED));
        assert_eq!(ui.semantics(key).role, role);
        assert_eq!(ui.action_count("activated"), 1);

        ui.tap_space();
        assert_eq!(ui.control(key).accepted_value(), &UiValue::Bool(false));
        assert!(!ui.tree.pseudo_state(node).contains(PseudoState::CHECKED));
        assert_eq!(ui.semantics(key).role, role);
        assert_eq!(ui.action_count("activated"), 1);
    }
}

#[test]
fn settings_switch_writes_back_and_survives_reload() {
    let source = include_str!("../../../../examples/settings-starter/ui/settings.fret");
    let mut store = DataStore::new();
    let show_details = store.key::<bool>("settings.show_details");
    assert!(store.set_typed(show_details, false));
    let (mut runtime, mut tree, mut store, mut mount) =
        crate::common::mount(source, "Settings", store);
    let surface = mount.root();
    let toggle = tree.find_by_key(surface, "details-toggle").unwrap();
    let status = tree.find_by_key(surface, "details-status").unwrap();
    let heading = tree.find_by_key(surface, "settings-heading").unwrap();
    let layout = || LayoutPass::new(ViewportMetrics::new([420.0, 260.0]));
    tree.layout(layout());
    let id = runtime.control(toggle).unwrap();
    assert_eq!(
        runtime
            .state(id)
            .unwrap()
            .part(fret_base::PartId("trigger")),
        Some(toggle)
    );
    assert_eq!(
        tree.text_content(status).unwrap().as_str(),
        "Connection details are hidden"
    );
    assert!(tree.set_focus_in(surface, toggle));
    let stroke = KeyStroke::logical(KeyCode::Space, Default::default());
    for event in [
        InputEvent::KeyDown {
            stroke: stroke.clone(),
            repeat: false,
        },
        InputEvent::KeyUp { stroke },
    ] {
        assert!(
            runtime
                .dispatch(&mut tree, &mut store, surface, event, Default::default())
                .consumed
        );
    }
    assert_eq!(store.get_typed(show_details), Some(false));
    let actions: Vec<_> = store
        .publish_frame(&mut tree, [&mut mount])
        .unwrap()
        .into_actions()
        .collect();
    let [
        UiAction::SetPath {
            path: begin_path,
            mode: EditMode::Absolute(UiValue::Bool(false)),
            phase: EditPhase::Begin,
            tx: begin_tx,
            ..
        },
        action @ UiAction::SetPath {
            path,
            mode: EditMode::Absolute(UiValue::Bool(true)),
            phase: EditPhase::Commit,
            tx,
            ..
        },
    ] = actions.as_slice()
    else {
        panic!("expected a begun and committed settings edit, got {actions:?}");
    };
    assert_eq!(begin_path, path);
    assert_eq!(begin_tx, tx);
    assert_eq!(*path, show_details.id());
    let edit = runtime.edit_key_for_action(action).unwrap();
    assert!(store.set_typed(show_details, true));
    let revision = store.revision(*path).unwrap();
    assert!(runtime.acknowledge_write(
        &mut tree,
        &mut store,
        edit,
        WriteOutcome::Accepted {
            canonical: UiValue::Bool(true),
            revision,
        }
    ));
    runtime.flush(&mut tree, &mut store, &mut mount).unwrap();
    assert_eq!(
        tree.text_content(status).unwrap().as_str(),
        "Connection: online"
    );

    runtime
        .reload(
            &mut tree,
            &mut store,
            &mut mount,
            parse_blueprint(&source.replace("\"Settings\"", "\"Network settings\"")).unwrap(),
        )
        .unwrap();
    tree.layout(layout());
    assert_eq!(
        tree.text_content(heading).unwrap().as_str(),
        "Network settings"
    );
    assert_eq!(tree.focused(), Some(toggle));
    assert_eq!(runtime.control(toggle), Some(id));
    assert_eq!(
        runtime.state(id).unwrap().accepted_value(),
        &UiValue::Bool(true)
    );
    assert_eq!(
        tree.text_content(status).unwrap().as_str(),
        "Connection: online"
    );
}

#[test]
fn verified_bundle_activates_single_root_controls() {
    use fret_base::{CONTROL_TAGS, PartId};
    use fret_data::runtime::{BundleMountOptions, FretBundle};

    let bundle = FretBundle::compile_single_module(
        r#"@fret(1)
action clicked()
action held()
action switched()
component Button() wraps headless::Button {
    row(key: "button", w: 120dp, h: 32dp) as part trigger {
        on press => emit clicked()
        text("Button", selectable: false)
    }
}
component HoldButton() wraps headless::HoldButton {
    row(key: "hold", w: 120dp, h: 32dp, hold_duration: 100ms) as part trigger {
        on press => emit held()
        text("Hold", selectable: false)
    }
}
component Switch() wraps headless::Switch {
    row(key: "switch", w: 120dp, h: 32dp) as part trigger {
        on click => emit switched()
        text("Switch", selectable: false)
    }
}
export component Page() {
    col {
        Button()
        HoldButton()
        Switch()
    }
}
"#,
    )
    .unwrap();
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mut runtime = BaseRuntime::default();
    let mount = bundle
        .mount(
            "Page",
            &mut tree,
            &mut store,
            BundleMountOptions {
                actions: &["clicked", "held", "switched"],
                tags: CONTROL_TAGS,
                ..Default::default()
            },
        )
        .unwrap();
    runtime
        .attach_bundle(&mut tree, &mut store, &mount)
        .unwrap();
    tree.layout(LayoutPass::new(ViewportMetrics::new([160.0, 120.0])));
    let surface = mount.root();
    for (key, action, role) in [
        ("button", "clicked", SemanticsRole::Button),
        ("hold", "held", SemanticsRole::Button),
        ("switch", "switched", SemanticsRole::Switch),
    ] {
        let node = tree.find_by_key(surface, key).unwrap();
        let control = runtime.state(runtime.control(node).unwrap()).unwrap();
        assert_eq!(mount.live_self_part(node), Some("trigger"));
        assert_eq!(control.part(PartId("trigger")), Some(node));
        assert_eq!(tree.semantic_node(node).unwrap().role, role);
        let [down, up] = crate::common::click_events(crate::common::center(&tree, node));
        runtime.dispatch(&mut tree, &mut store, surface, down, Default::default());
        assert_eq!(tree.focused(), Some(node));
        if key == "hold" {
            assert_eq!(tree.state_attr(node, "data-state"), Some("holding"));
            let deadline = tree.next_gesture_deadline().unwrap();
            let _ = tree.advance_gestures(deadline);
            runtime.advance(&mut tree, &mut store, 1, Duration::ZERO);
        }
        runtime.dispatch(&mut tree, &mut store, surface, up, Default::default());
        if role == SemanticsRole::Switch {
            assert!(tree.pseudo_state(node).contains(PseudoState::CHECKED));
        }
        let actions: Vec<_> = store
            .publish_frame(&mut tree, [])
            .unwrap()
            .into_actions()
            .collect();
        assert!(
            matches!(actions.as_slice(), [UiAction::Trigger { source, action: id, .. }]
                if *source == node && store.action_interner().resolve(*id) == Some(action)),
            "{key}: {actions:?}"
        );
    }
}

#[test]
fn touch_switch_yields_vertical_pan_and_uses_inherited_direction() {
    let source = r#"@fret(1)
export component SwitchPage() {
    scroll_view &viewport(key: "viewport", direction: .@DIRECTION@, axis: .y, w: 180px, h: 150px) {
        col(w: 180px, h: 400px, pad_top: 35px) {
            switch &switch(key: "switch", default_value: false) {
                row(key: "switch-trigger", w: 180px, h: 40px) as export part trigger
            }
        }
    }
}"#;
    let pointer = PointerId::Touch(1);
    let button = PointerButton::Primary;
    for (direction, toward_on) in [("ltr", 25.0), ("rtl", -25.0)] {
        let mut ui = Harness::new(&source.replace("@DIRECTION@", direction), "SwitchPage");
        let viewport = ui.node("viewport");
        let bounds = ui.tree.visual_bounds(ui.node("switch-trigger")).unwrap();
        let start = [
            bounds.x + bounds.width * 0.5,
            bounds.y + bounds.height * 0.5,
        ];
        let pan = [start[0], start[1] - 25.0];
        ui.dispatch(PointerPhase::Down(button).at(pointer, start));
        ui.dispatch(PointerPhase::Move([0.0, -25.0]).at(pointer, pan));
        assert_eq!(ui.tree.pointer_capture(pointer).unwrap().target, viewport);
        ui.dispatch(PointerPhase::Up(button).at(pointer, pan));
        assert_eq!(ui.control("switch").accepted_value(), &UiValue::Bool(false));
        assert!(ui.tree.set_scroll_offset(viewport, [0.0; 2]));
        ui.layout();

        for (dx, expected) in [(-toward_on, false), (toward_on, true), (-toward_on, false)] {
            let end = [start[0] + dx, start[1]];
            ui.dispatch(PointerPhase::Down(button).at(pointer, start));
            ui.dispatch(PointerPhase::Move([dx, 0.0]).at(pointer, end));
            let gesture = ui
                .tree
                .pointer_gesture(ui.mount.root(), pointer, button)
                .unwrap();
            assert!(matches!(
                ui.tree
                    .gesture_arena()
                    .winner_registration(gesture)
                    .unwrap()
                    .spec,
                GestureSpec::AxisDrag { .. }
            ));
            ui.dispatch(PointerPhase::Up(button).at(pointer, end));
            assert_eq!(
                ui.control("switch").accepted_value(),
                &UiValue::Bool(expected)
            );
            assert_eq!(ui.tree.scroll_offset(viewport), [0.0; 2]);
        }
    }
}

#[test]
fn switch_receipts_and_checkbox_group_project_only_accepted_state() {
    let mut ui = Harness::new(RACK, "SignalRack");
    assert_eq!(ui.semantics("wire").role, SemanticsRole::Switch);
    assert!(
        ui.send("wire", ControlEvent::Commit(UiValue::Null))
            .is_none()
    );
    let node = ui.node("wire");
    let request = SemanticActionRequest::new(&ui.tree, node, SemanticsActions::ACTIVATE, None);
    let write = ui
        .runtime
        .dispatch_semantic(
            &mut ui.tree,
            &mut ui.store,
            ui.mount.root(),
            SeatId::PRIMARY,
            request,
        )
        .unwrap();
    assert_eq!(ui.attr("wire", "data-state"), Some("off"));
    assert!(ui.runtime.acknowledge_write(
        &mut ui.tree,
        &mut ui.store,
        write,
        WriteOutcome::Accepted {
            canonical: UiValue::Bool(true),
            revision: 2
        }
    ));
    assert_eq!(ui.attr("wire", "data-state"), Some("on"));
    let flags = ui.semantics("wire").flags;
    assert!(flags.contains(SemanticsFlags::CHECKED));
    assert!(!flags.contains(SemanticsFlags::MIXED));

    assert!(ui.semantics("lock").flags.contains(SemanticsFlags::MIXED));
    ui.activate("lock").unwrap();
    assert!(ui.semantics("lock").flags.contains(SemanticsFlags::CHECKED));
    assert!(
        ui.semantics("all-filters")
            .flags
            .contains(SemanticsFlags::MIXED)
    );
    ui.activate("all-filters").unwrap();
    assert_eq!(
        ui.control("filters").accepted_value(),
        &list(&["lime", "ash"])
    );
    assert!(
        ui.semantics("all-filters")
            .flags
            .contains(SemanticsFlags::CHECKED)
    );
    assert!(ui.activate("clay-chip").is_none());
    ui.activate("ash-chip").unwrap();
    assert!(
        ui.semantics("all-filters")
            .flags
            .contains(SemanticsFlags::MIXED)
    );
    ui.activate("all-filters").unwrap();
    ui.activate("all-filters").unwrap();
    assert_eq!(ui.control("filters").accepted_value(), &list(&[]));
}

#[test]
fn roving_groups_skip_disabled_items_and_toolbar_remembers_focus() {
    let mut ui = Harness::new(RACK, "SignalRack");
    ui.focus("canal-pad");
    ui.key(KeyCode::Arrow(NavDirection::Right));
    assert_eq!(ui.tree.focused(), Some(ui.node("forest-pad")));
    assert_eq!(
        ui.semantics("routes").orientation,
        Some(Orientation::Horizontal)
    );
    assert_eq!(ui.semantics("forest-pad").role, SemanticsRole::RadioButton);
    assert!(
        ui.semantics("canal-pad")
            .flags
            .contains(SemanticsFlags::CHECKED)
    );
    assert_eq!(ui.action_count("route_change"), 1);
    ui.set("route", UiValue::from("forest"));
    assert!(
        ui.semantics("forest-pad")
            .flags
            .contains(SemanticsFlags::CHECKED)
    );
    ui.focus("canal-pad");
    ui.key(KeyCode::Arrow(NavDirection::Down));
    assert_eq!(ui.tree.focused(), Some(ui.node("harbor-pad")));
    assert_eq!(ui.action_count("route_change"), 1);
    ui.set("route", UiValue::from("harbor"));
    ui.key(KeyCode::Tab);
    assert_eq!(ui.tree.focused(), Some(ui.node("pin-pad")));
    ui.tap_space();
    ui.tap_space();
    assert_eq!(ui.control("marks").accepted_value(), &list(&["pin"]));
    ui.key(KeyCode::Arrow(NavDirection::Right));
    assert_eq!(ui.tree.focused(), Some(ui.node("flag-pad")));
    assert_eq!(ui.control("marks").accepted_value(), &list(&["pin"]));
    ui.tap_space();
    assert_eq!(
        ui.control("marks").accepted_value(),
        &list(&["pin", "flag"])
    );
    ui.focus("pin-pad");
    ui.tap_space();
    assert_eq!(ui.control("marks").accepted_value(), &list(&["flag"]));
    ui.tap_space();
    assert_eq!(
        ui.control("marks").accepted_value(),
        &list(&["pin", "flag"])
    );
    ui.key(KeyCode::Tab);
    assert_eq!(ui.tree.focused(), Some(ui.node("dot-pad")));
    ui.tap_space();
    assert_eq!(ui.control("marker").accepted_value(), &UiValue::from("dot"));
    ui.tap_space();
    assert_eq!(ui.control("marker").accepted_value(), &UiValue::Null);
    ui.key(KeyCode::Tab);
    assert_eq!(ui.tree.focused(), Some(ui.node("wrench-pad")));
    ui.key(KeyCode::Enter);
    assert_eq!(ui.action_count("wrench"), 1);
    ui.key(KeyCode::Arrow(NavDirection::Down));
    assert_eq!(ui.tree.focused(), Some(ui.node("clamp-pad")));
    ui.key(KeyCode::Arrow(NavDirection::Down));
    assert_eq!(ui.tree.focused(), Some(ui.node("lathe-pad")));
    ui.tap_space();
    assert_eq!(ui.control("lathe").accepted_value(), &UiValue::Bool(true));
    ui.key(KeyCode::Arrow(NavDirection::Up));
    assert_eq!(ui.tree.focused(), Some(ui.node("clamp-pad")));
    ui.key(KeyCode::Tab);
    assert_eq!(ui.tree.focused(), Some(ui.node("exit-pad")));
    ui.key(KeyCode::Tab);
    ui.focus("dot-pad");
    ui.key(KeyCode::Tab);
    assert_eq!(ui.tree.focused(), Some(ui.node("clamp-pad")));
    assert_eq!(ui.semantics("bench").role, SemanticsRole::Toolbar);
}

#[test]
fn toggle_group_publishes_typed_keys_in_authored_order() {
    let source = RACK
        .replace(
            "export component SignalRack()",
            r#"action mark((u64, String))
extern selected_marks: List<String>
component MarkGroup(selected: List<String>) wraps headless::ToggleGroup {
    event change((u64, String))
    toggle_group(key: "marks", multiple: true, allow_empty: false, value: selected) { slot }
}
export component SignalRack()"#,
        )
        .replace(
            r#"toggle_group &marks(key: "marks", multiple: true, allow_empty: false) {"#,
            "MarkGroup(selected: selected_marks) { on change(value) => emit mark(value)",
        )
        .replace("item_key: \"pin\"", "item_key: 1u64")
        .replace("item_key: \"flag\"", "item_key: \"1\"");
    let initial = list(&["1"]);
    let mut ui =
        Harness::with_externs(&source, "SignalRack", [("selected_marks", initial.clone())]);
    assert_eq!(ui.control("marks").accepted_value(), &initial);
    let key = ui.activate("pin-pad").unwrap();
    let batch = ui
        .store
        .publish_frame(&mut ui.tree, [&mut ui.mount])
        .unwrap();
    let [request] = batch.actions.as_slice() else {
        panic!("expected one toggle request, got {:?}", batch.actions);
    };
    assert_eq!(request.edit_phase(), Some(EditPhase::Commit));
    assert_eq!(ui.runtime.edit_key_for_action(&request.action), Some(key));
    assert!(
        matches!(
            &request.action,
            UiAction::Trigger { action, payload: Some(selection), .. }
                if ui.store.action_interner().resolve(*action) == Some("mark")
                    && selection.as_list() == Some(&[UiValue::U64(1), "1".into()])
        ),
        "{request:?}"
    );
    assert_eq!(ui.control("marks").accepted_value(), &initial);
}

#[test]
fn disabling_or_removing_a_selected_item_recovers_within_its_roving_group() {
    for (target, fallback) in [("canal-pad", "forest-pad"), ("pin-pad", "flag-pad")] {
        for remove in [false, true] {
            let mut ui = Harness::new(RACK, "SignalRack");
            ui.focus(target);
            assert!(ui.semantics(target).flags.contains(SemanticsFlags::CHECKED));
            let selected = ui.node(target);
            if remove {
                assert!(ui.tree.remove_subtree(selected));
            } else {
                ui.tree
                    .set_pseudo_state(selected, PseudoState::DISABLED, true);
            }
            let mut remaining = vec![ui.node(fallback)];
            if target == "canal-pad" {
                remaining.push(ui.node("harbor-pad"));
            }
            assert!(
                ui.tree
                    .focused()
                    .is_some_and(|focus| remaining.contains(&focus))
            );
        }
    }
}

#[test]
fn read_only_select_all_reflects_selection_and_keeps_activation_disabled() {
    let source = RACK.replace("default_value: initial_filters", "value: initial_filters");
    let mut ui = Harness::new(&source, "SignalRack");
    assert!(
        ui.semantics("all-filters")
            .flags
            .contains(SemanticsFlags::MIXED)
    );
    ui.set("initial_filters", list(&["lime", "ash"]));
    let all = ui.semantics("all-filters");
    assert!(all.flags.contains(SemanticsFlags::CHECKED));
    assert!(!all.actions.contains(SemanticsActions::ACTIVATE));
}

#[test]
fn radio_and_segmented_items_project_set_positions_in_authored_order() {
    let ui = Harness::new(RACK, "SignalRack");
    for (target, index, count) in [
        ("canal-pad", 1, 4),
        ("hill-pad", 2, 4),
        ("forest-pad", 4, 4),
        ("pin-pad", 1, 2),
        ("flag-pad", 2, 2),
    ] {
        let node = ui.semantics(target);
        assert_eq!(
            (node.position_in_set, node.size_of_set),
            (Some(index), Some(count))
        );
    }
}

#[test]
fn choice_space_arms_on_down_and_cancels_even_when_focus_returns_before_up() {
    let source = RACK.replace("value <=> powered", "default_value: powered");
    let mut ui = Harness::new(&source, "SignalRack");
    for (target, other) in [
        ("wire", "lock"),
        ("lock", "wire"),
        ("forest-pad", "wire"),
        ("lathe-pad", "wire"),
    ] {
        ui.focus(target);
        let node = ui.node(target);
        let before = ui.semantics(target).flags;
        let stroke = KeyStroke::logical(KeyCode::Space, Default::default());
        assert!(
            ui.dispatch(InputEvent::KeyDown {
                stroke: stroke.clone(),
                repeat: false
            })
            .consumed
        );
        assert!(ui.tree.pseudo_state(node).contains(PseudoState::ACTIVE));
        assert_eq!(ui.semantics(target).flags, before);
        ui.focus(other);
        assert!(!ui.tree.pseudo_state(node).contains(PseudoState::ACTIVE));
        ui.focus(target);
        ui.dispatch(InputEvent::KeyUp {
            stroke: stroke.clone(),
        });
        assert_eq!(ui.semantics(target).flags, before);
        ui.dispatch(InputEvent::KeyDown {
            stroke: stroke.clone(),
            repeat: false,
        });
        ui.dispatch(InputEvent::KeyDown {
            stroke: stroke.clone(),
            repeat: true,
        });
        assert_eq!(ui.semantics(target).flags, before);
        assert!(ui.dispatch(InputEvent::KeyUp { stroke }).consumed);
        assert!(!ui.tree.pseudo_state(node).contains(PseudoState::ACTIVE));
        if target == "forest-pad" {
            assert_eq!(ui.action_count("route_change"), 1);
        } else if target == "lathe-pad" {
            assert_eq!(ui.control("lathe").accepted_value(), &UiValue::Bool(true));
        } else {
            assert!(ui.semantics(target).flags.contains(SemanticsFlags::CHECKED));
        }
    }
}

#[test]
fn losing_edit_eligibility_retires_space_even_if_restored_before_release() {
    let mut ui = Harness::new(RACK, "SignalRack");
    let node = ui.node("lock");
    ui.focus("lock");
    ui.key(KeyCode::Space);
    assert!(ui.tree.pseudo_state(node).contains(PseudoState::ACTIVE));
    ui.tree.set_pseudo_state(node, PseudoState::READ_ONLY, true);
    assert!(!ui.tree.pseudo_state(node).contains(PseudoState::ACTIVE));
    ui.tree
        .set_pseudo_state(node, PseudoState::READ_ONLY, false);
    ui.dispatch(InputEvent::KeyUp {
        stroke: KeyStroke::logical(KeyCode::Space, Default::default()),
    });
    assert!(ui.semantics("lock").flags.contains(SemanticsFlags::MIXED));
}

#[test]
fn field_validates_on_submit_and_tracks_focus_touch_and_fill_independently() {
    let mut ui = Harness::new(LEDGER, "LedgerPage");
    assert_eq!(ui.attr("origin", "data-invalid"), None);
    ui.focus("origin-editor");
    ui.key(KeyCode::Tab);
    assert_eq!(ui.attr("origin", "data-touched"), Some("true"));
    assert_eq!(ui.attr("origin", "data-dirty"), None);
    assert_eq!(ui.attr("origin", "data-error"), None);
    assert!(ui.activate("archive-pad").is_none());
    assert_eq!(ui.action_count("archive"), 0);
    assert_eq!(ui.tree.focused(), Some(ui.node("origin-editor")));
    assert_eq!(ui.attr("origin", "data-error-code"), Some("valueMissing"));
    assert_eq!(ui.attr("origin", "data-focused"), Some("true"));
    assert_eq!(ui.attr("ledger", "data-valid"), Some("false"));
    let input = ui.semantics("origin-editor");
    assert_eq!(input.labelled_by, Some(ui.node("origin-label")));
    assert_eq!(input.described_by, Some(ui.node("origin-error")));
    assert!(input.flags.contains(SemanticsFlags::INVALID));

    let _ = ui.dispatch(InputEvent::ImePreedit {
        text: "名".into(),
        selection_utf16: None,
    });
    assert_eq!(ui.attr("origin", "data-filled"), None);
    assert_eq!(ui.attr("origin", "data-dirty"), None);
    assert_eq!(ui.attr("origin", "data-error-code"), Some("valueMissing"));
    ui.key(KeyCode::Enter);
    assert_eq!(ui.action_count("archive"), 0);
    let _ = ui.dispatch(InputEvent::TextCommit("名".into()));
    assert_eq!(ui.attr("origin", "data-filled"), Some("true"));
    assert_eq!(ui.attr("origin", "data-dirty"), Some("true"));
    assert_eq!(ui.attr("origin", "data-valid"), Some("true"));
    assert_eq!(ui.attr("origin", "data-error"), None);
    ui.key(KeyCode::Enter);
    assert_eq!(ui.tree.focused(), Some(ui.node("destination-editor")));
    let _ = ui.dispatch(InputEvent::TextCommit("South".into()));
    ui.key(KeyCode::Enter);
    assert_eq!(ui.action_count("archive"), 1);
    assert_eq!(ui.semantics("ledger").role, SemanticsRole::Form);
}

#[test]
fn disabled_fieldset_preserves_host_errors_and_excludes_disabled_fields_from_submit() {
    let mut ui = Harness::new(LEDGER, "LedgerPage");
    ui.set("host_error", UiValue::from("Weight unavailable"));
    ui.set("frozen", UiValue::Bool(true));
    assert_eq!(ui.attr("amount", "data-disabled"), Some("true"));
    assert_eq!(ui.attr("amount", "data-error"), Some("Weight unavailable"));
    assert!(
        ui.semantics("amount")
            .flags
            .contains(SemanticsFlags::DISABLED | SemanticsFlags::INVALID)
    );
    ui.pointer("divider", true);
    ui.pointer("divider", false);
    assert_eq!(ui.action_count("archive"), 0);
    ui.activate("archive-pad").unwrap();
    assert_eq!(ui.action_count("archive"), 1);
    ui.set("frozen", UiValue::Bool(false));
    assert!(ui.activate("archive-pad").is_none());
    assert_eq!(ui.tree.focused(), Some(ui.node("origin-editor")));
}

#[test]
fn standalone_field_shows_required_error_after_user_clears_text() {
    let source = r#"
@fret(1)
export component Ticket() {
    field &subject(key: "subject", required: true) {
        text_input(key: "subject-input", w: 180px, h: 34px) as export part input
        text("", key: "subject-error") as export part error
    }
}
"#;
    let mut ui = Harness::new(source, "Ticket");
    ui.focus("subject-input");
    assert_eq!(ui.attr("subject", "data-valid"), None);
    let _ = ui.dispatch(InputEvent::TextCommit("X".into()));
    assert_eq!(ui.attr("subject", "data-valid"), Some("true"));
    ui.key(KeyCode::Backspace);
    assert_eq!(ui.attr("subject", "data-filled"), None);
    assert_eq!(ui.attr("subject", "data-dirty"), None);
    assert_eq!(ui.attr("subject", "data-touched"), None);
    assert_eq!(ui.attr("subject", "data-error-code"), Some("valueMissing"));
    assert!(
        ui.semantics("subject-input")
            .flags
            .contains(SemanticsFlags::INVALID)
    );
}

const TEXT_FIELD: &str = r#"
@fret(1)
action rename(String) = "rename"
extern subject: String
component SubjectField() wraps headless::Field {
    event change(String)
    field &subject(key: "subject", @PORT@, required: true) {
        text_input(key: "subject-input", w: 180px, h: 34px, select_all_on_focus: true) as export part input
        text(key: "subject-error") as export part error
    }
}
export component Ticket() {
    SubjectField { @HANDLER@ }
}
"#;

#[test]
fn local_and_host_text_fields_use_the_same_draft_and_commit_path() {
    for (port, local) in [
        (r#"default_value: "Initial""#, true),
        (r#"value <=> subject using .enter"#, false),
    ] {
        let mut ui = Harness::new(
            &TEXT_FIELD.replace("@PORT@", port).replace("@HANDLER@", ""),
            "Ticket",
        );
        if !local {
            ui.set("subject", "Initial".into());
        }
        ui.focus("subject-input");
        assert!(
            ui.dispatch(InputEvent::TextCommit("Proposal".into()))
                .consumed
        );
        let state = ui.control("subject");
        assert_eq!(state.accepted_value().as_str(), Some("Initial"));
        assert_eq!(
            state.draft_value().and_then(UiValue::as_str),
            Some("Proposal")
        );
        let edit = state.edit_key().unwrap();
        ui.key(KeyCode::Enter);
        let actions = ui
            .store
            .publish_frame(&mut ui.tree, [])
            .unwrap()
            .into_actions()
            .collect::<Vec<_>>();
        if local {
            assert!(actions.is_empty());
            assert_eq!(
                ui.control("subject").accepted_value().as_str(),
                Some("Proposal")
            );
        } else {
            assert!(matches!(actions.as_slice(), [
                UiAction::SetPath { phase: EditPhase::Begin, tx, .. },
                UiAction::SetPath { phase: EditPhase::Live, tx: live_tx, mode: EditMode::Absolute(live), .. },
                commit @ UiAction::SetPath { phase: EditPhase::Commit, tx: commit_tx, mode: EditMode::Absolute(text), .. },
            ] if tx == live_tx && tx == commit_tx && live == text && text.as_str() == Some("Proposal") && ui.runtime.edit_key_for_action(commit) == Some(edit)));
            assert!(ui.runtime.acknowledge_write(
                &mut ui.tree,
                &mut ui.store,
                edit,
                WriteOutcome::Accepted {
                    canonical: "Canonical".into(),
                    revision: 9
                },
            ));
            assert!(
                matches!(ui.tree.text_content(ui.node("subject-input")), Some(fret_core::text::TextContent::Plain(text)) if text == "Canonical")
            );
            ui.set("subject", "Canonical".into());
            assert_eq!(
                ui.control("subject").change_source(),
                ChangeSource::Keyboard
            );
        }
        assert!(ui.control("subject").draft_value().is_none());
    }
}

#[test]
fn controlled_text_rejection_restores_the_submitted_draft_and_reason() {
    let source = TEXT_FIELD
        .replace("@PORT@", "value: subject")
        .replace("@HANDLER@", "on change(v) => emit rename(v)");
    let mut ui = Harness::new(&source, "Ticket");
    ui.set("subject", "Initial".into());
    ui.focus("subject-input");
    let input = ui.node("subject-input");
    assert!(
        ui.dispatch(InputEvent::ImePreedit {
            text: "草稿".into(),
            selection_utf16: None
        })
        .consumed
    );
    ui.key(KeyCode::Enter);
    assert!(ui.tree.pending_actions().is_empty());
    assert!(ui.dispatch(InputEvent::TextCommit("草稿".into())).consumed);
    ui.key(KeyCode::Enter);
    let [begin, live, commit] = ui
        .store
        .publish_frame(&mut ui.tree, [&mut ui.mount])
        .unwrap()
        .actions
        .try_into()
        .unwrap();
    assert_eq!(begin.edit_phase(), Some(EditPhase::Begin));
    assert_eq!(live.edit_phase(), Some(EditPhase::Live));
    assert_eq!(commit.edit_phase(), Some(EditPhase::Commit));
    let edit = ui.runtime.edit_key_for_action(&commit.action).unwrap();
    assert_eq!(ui.runtime.edit_key_for_action(&begin.action), Some(edit));
    assert_eq!(ui.runtime.edit_key_for_action(&live.action), Some(edit));
    assert!(
        matches!(commit.action, UiAction::Trigger { payload: Some(value), source_kind: ChangeSource::Keyboard, .. } if value.as_str() == Some("草稿"))
    );
    ui.advance(1, 0);
    assert_eq!(ui.control("subject").edit_key(), Some(edit));
    assert_eq!(
        ui.control("subject").draft_phase(),
        Some(DraftPhase::AwaitingReceipt)
    );
    assert_eq!(ui.tree.text_edit(input).unwrap().draft(), "Initial");
    let rejection = WriteRejection {
        code: "duplicate".into(),
        message: "Title already used".into(),
    };
    assert!(ui.runtime.acknowledge_write(
        &mut ui.tree,
        &mut ui.store,
        edit,
        WriteOutcome::Rejected(rejection.clone()),
    ));
    assert_eq!(
        ui.control("subject").issue(),
        Some(&WriteIssue::Rejected(rejection))
    );
    assert_eq!(ui.attr("subject", "data-error-code"), Some("duplicate"));
    assert_eq!(ui.tree.text_edit(input).unwrap().draft(), "草稿");
    assert_eq!(ui.tree.focused(), Some(input));
}

#[test]
fn candidate_confirmation_in_the_same_frame_does_not_submit_the_form() {
    let source = LEDGER.replace("required: true", "required: false");
    for (end, key) in [
        (InputEvent::TextCommit("東京".into()), KeyCode::Enter),
        (
            InputEvent::ImePreedit {
                text: "".into(),
                selection_utf16: None,
            },
            KeyCode::Escape,
        ),
    ] {
        let mut ui = Harness::new(&source, "LedgerPage");
        ui.focus("origin-editor");
        let device = ui.tree.active_input_device();
        assert!(
            ui.dispatch(InputEvent::ImePreedit {
                text: "東京".into(),
                selection_utf16: None,
            })
            .consumed
        );
        assert!(ui.dispatch(end).consumed);
        let stroke = KeyStroke::logical(key, Default::default());
        let response = ui.dispatch(InputEvent::KeyDown {
            stroke: stroke.clone(),
            repeat: false,
        });
        assert!(response.ime_owned && response.consumed);
        assert_eq!(ui.tree.active_input_device(), device);
        assert!(ui.dispatch(InputEvent::KeyUp { stroke }).ime_owned);
        assert!(
            ui.store
                .publish_frame(&mut ui.tree, [])
                .unwrap()
                .actions
                .is_empty()
        );
        assert_eq!(ui.tree.focused(), Some(ui.node("origin-editor")));
    }
}

#[test]
fn nested_write_rejection_displays_inline_without_retiring_draft_or_focus() {
    let mut ui = Harness::new(LEDGER, "LedgerPage");
    ui.focus("weight-editor");
    let draft = UiValue::F64(83.0);
    let key = ui
        .send("weight-editor", ControlEvent::Commit(draft.clone()))
        .unwrap();
    let rejection = WriteRejection {
        code: "read_only_record".into(),
        message: "This record is locked".into(),
    };
    assert!(ui.runtime.acknowledge_write(
        &mut ui.tree,
        &mut ui.store,
        key,
        WriteOutcome::Rejected(rejection)
    ));
    assert_eq!(ui.control("weight").draft_value(), Some(&draft));
    assert_eq!(ui.control("weight").accepted_value(), &UiValue::F64(25.0));
    assert_eq!(ui.tree.focused(), Some(ui.node("weight-editor")));
    assert_eq!(
        ui.attr("amount", "data-error-code"),
        Some("read_only_record")
    );
    assert_eq!(
        ui.attr("amount", "data-error"),
        Some("This record is locked")
    );
    assert!(
        matches!(ui.tree.text_content(ui.node("weight-error")), Some(fret_core::text::TextContent::Plain(text)) if text == "This record is locked")
    );
}

#[test]
fn enter_confirms_the_field_before_the_form_can_submit() {
    let source = LEDGER.replace("required: true", "required: false");
    let mut ui = Harness::new(&source, "LedgerPage");
    ui.focus("weight-editor");
    let editor = ui.node("weight-editor");
    assert!(ui.tree.set_text_selection_utf16(editor, [0, 2]));
    assert!(ui.dispatch(InputEvent::TextCommit("42".into())).consumed);
    assert_eq!(
        ui.control("weight").draft_phase(),
        Some(DraftPhase::Editing)
    );
    assert!(ui.activate("archive-pad").is_none());
    ui.key(KeyCode::Enter);
    let actions = ui
        .store
        .publish_frame(&mut ui.tree, [])
        .unwrap()
        .into_actions()
        .collect::<Vec<_>>();
    let [
        UiAction::SetPath {
            phase: EditPhase::Begin,
            ..
        },
        commit @ UiAction::SetPath {
            phase: EditPhase::Commit,
            mode: EditMode::Absolute(UiValue::F64(42.0)),
            ..
        },
    ] = actions.as_slice()
    else {
        panic!("expected only the field's write actions, got {actions:?}");
    };
    let key = ui.runtime.edit_key_for_action(commit).unwrap();
    assert!(ui.activate("archive-pad").is_none());
    ui.advance(1, 0);
    assert_eq!(
        ui.control("weight").draft_phase(),
        Some(DraftPhase::AwaitingReceipt)
    );
    ui.key(KeyCode::Enter);
    assert!(ui.activate("archive-pad").is_none());
    assert!(ui.tree.pending_actions().is_empty());
    assert!(ui.runtime.acknowledge_write(
        &mut ui.tree,
        &mut ui.store,
        key,
        WriteOutcome::Accepted {
            canonical: UiValue::F64(42.0),
            revision: 2
        },
    ));
    assert_eq!(ui.control("weight").accepted_value(), &UiValue::F64(42.0));
    ui.key(KeyCode::Enter);
    assert_eq!(ui.action_count("archive"), 1);

    let source = source.replace("value <=> weight", "default_value: 25");
    let mut ui = Harness::new(&source, "LedgerPage");
    ui.focus("weight-editor");
    let editor = ui.node("weight-editor");
    assert!(ui.tree.set_text_selection_utf16(editor, [0, 2]));
    assert!(ui.dispatch(InputEvent::TextCommit("42".into())).consumed);
    ui.key(KeyCode::Enter);
    assert_eq!(ui.control("weight").accepted_value(), &UiValue::F64(42.0));
    assert_eq!(ui.action_count("archive"), 0);
}

#[test]
fn enter_reaches_the_form_only_when_core_routes_a_ui_default() {
    let mut ui = Harness::new(
        &LEDGER.replace("required: true", "required: false"),
        "LedgerPage",
    );
    ui.focus("origin-editor");
    let editor = ui.node("origin-editor");
    let enter = || InputEvent::KeyDown {
        stroke: KeyStroke::logical(KeyCode::Enter, Default::default()),
        repeat: false,
    };
    assert!(
        ui.tree
            .set_active_stack_scope(editor, Some(InputRoutePolicy::EngineOnly))
            .is_some()
    );
    let response = ui.dispatch(enter());
    assert_eq!(response.verdict, InputRoutingVerdict::PassToEngine);
    assert!(!response.consumed);
    assert_eq!(ui.action_count("archive"), 0);

    ui.tree.set_active_stack_scope(editor, None);
    ui.dispatch(InputEvent::WindowFocus(false));
    let response = ui.dispatch(enter());
    assert_eq!(response.verdict, InputRoutingVerdict::CleanupOnly);
    assert_eq!(ui.action_count("archive"), 0);

    ui.dispatch(InputEvent::WindowFocus(true));
    ui.focus("origin-editor");
    assert_eq!(
        ui.dispatch(enter()).verdict,
        InputRoutingVerdict::ControlDefault
    );
    assert_eq!(ui.action_count("archive"), 1);
}

#[test]
fn invalid_part_cardinality_rejects_the_replacement_skin_without_detaching_live_parts() {
    let mut ui = Harness::new(LEDGER, "LedgerPage");
    ui.focus("origin-editor");
    let editor = ui.node("origin-editor");
    let source = LEDGER.replace(
        r#"text_input(key: "origin-editor", h: 34px, w: 240px) as export part input"#,
        r#"text_input(key: "origin-editor", h: 34px, w: 240px) as export part decoration"#,
    );
    let error = ui
        .runtime
        .reload(
            &mut ui.tree,
            &mut ui.store,
            &mut ui.mount,
            parse_blueprint(&source).unwrap(),
        )
        .unwrap_err();
    let error = error.control_attachment().unwrap();
    assert_eq!(error.tag, "field");
    assert_eq!(error.part, "input");
    assert!(matches!(
        error.kind,
        ControlAttachErrorKind::Missing {
            minimum: 1,
            actual: 0
        }
    ));
    assert_eq!(ui.tree.focused(), Some(editor));
    assert_eq!(ui.node("origin-editor"), editor);

    let source = LEDGER.replace(
        r#"text("Origin", key: "origin-label") as export part label"#,
        r#"text("Duplicate") as export part label
                            text("Origin", key: "origin-label") as export part label"#,
    );
    let error = ui
        .runtime
        .reload(
            &mut ui.tree,
            &mut ui.store,
            &mut ui.mount,
            parse_blueprint(&source).unwrap(),
        )
        .unwrap_err();
    let error = error.control_attachment().unwrap();
    assert_eq!(error.tag, "field");
    assert_eq!(error.part, "label");
    assert!(matches!(
        error.kind,
        ControlAttachErrorKind::Duplicate {
            maximum: 1,
            actual: 2
        }
    ));
    assert_eq!(ui.tree.focused(), Some(editor));
    assert_eq!(ui.node("origin-editor"), editor);
}
