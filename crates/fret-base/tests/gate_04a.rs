use fret_base::{
    BaseRuntime, CONTROL_TAGS, ControlAttachErrorKind, ControlEvent, ControlId, ControlInput,
    DraftPhase, EditKey, OverlayOpenState, PartDelta, PartId, PortDelta, PortMode, WriteIssue,
    WriteOutcome, WriteRejection,
};
use fret_core::{
    ActiveInputDevice, ChangeReason, ChangeSource, EditMode, EditPhase, FocusMode, InputEvent,
    KeyCode, KeyStroke, NavDirection, NodeId, NodeKind, NodeStyle, PointerButton, PointerId,
    PseudoState, SeatId, UiAction, UiTree,
    behaviors::{DismissReason, Layer, LayerKind, PlacementTarget},
    layout::{LayoutPass, Length, ViewportMetrics},
    semantics::{SemanticActionRequest, SemanticsActions, SemanticsFlags, SemanticsRole},
    text::TextLayoutCache,
};
use fret_data::{
    DataStore, PathPrivacy, UiValue, parse_blueprint,
    patch::{MountOptions, MountedBlueprint},
};

const SKIN: &str = r#"
@fret(1)

action choose_reed(Bool) = "choose_reed"
action choose_folio(Value) = "choose_folio"
action choose_etch(Value) = "choose_etch"
style (.reed:checked) {
    opacity: 0.8
}
template PaperMachine {
    box &paper {
        key: "paper"
        width: 280px
        height: 220px
        flex-direction: "column"
        toggle &relay {
            key: "relay"
            @TOGGLE@
            disabled: muted
            box &cradle {
                key: "cradle"
                height: 28px
                text &reed @part(trigger) {
                    key: "reed"
                    value: "Relay"
                    class: "reed"
                    aria-label: "Relay"
                }
            }
        }
        tabs &folios {
            key: "folios"
            @TABS@
            box &spine @part(strip) {
                flex-direction: "row"
                height: 28px
                box &amber @part(tab) {
                    key: "amber"
                    item-key: "ink"
                    class: "leaf"
                    width: 80px
                    text {
                        value: "Ink"
                    }
                }
                box &alder @part(tab) {
                    key: "alder"
                    item-key: "wax"
                    class: "leaf"
                    width: 80px
                    text {
                        value: "Wax"
                    }
                }
            }
            box &reservoir {
                box &inkwell @part(panel) {
                    key: "inkwell"
                    item-key: "ink"
                    display: panel_style
                    height: 28px
                    text &quill {
                        value: "Inkwell"
                        focusable: true
                    }
                }
                box &seal @part(panel) {
                    key: "seal"
                    item-key: "wax"
                    height: 28px
                    text &stamp {
                        value: "Seal"
                    }
                }
            }
        }
        drag_number &caliper {
            test-id: "caliper"
            @NUMBER@
            min: 0
            max: 100
            step: 2
            box &pocket {
                height: 32px
                text_input &etch @part(input) {
                    test-id: "etch"
                    class: "etched"
                    aria-label: "Gauge"
                    width: 100px
                }
                box &rail @part(handle) {
                    key: "rail"
                    class: "grip"
                    width: 40px
                    height: 30px
                }
            }
        }
        box &ornament {
            key: "ornament"
            opacity: ornament
            height: 10px
        }
    }
}
"#;

const TWO_WAY: [&str; 3] = [
    r#"value <=> remote_relay"#,
    r#"value <=> remote_folios"#,
    r#"value <=> remote_caliper"#,
];
const CONTROLLED: [&str; 3] = [
    r#"value: remote_relay; on change(v) => emit choose_reed(v)"#,
    r#"value: remote_folios; on change(v) => emit choose_folio(v)"#,
    r#"value: remote_caliper; on change(v) => emit choose_etch(v)"#,
];
const LOCAL: [&str; 3] = [
    "default-value: false",
    r#"default-value: "ink""#,
    "default-value: 10",
];
const HOST_PATHS: [&str; 3] = ["remote_relay", "remote_folios", "remote_caliper"];
const ROOTS: [&str; 3] = ["relay", "folios", "caliper"];
const TARGETS: [&str; 3] = ["reed", "alder", "etch"];

fn defaults() -> [UiValue; 3] {
    [
        UiValue::Bool(false),
        UiValue::from("ink"),
        UiValue::F64(10.0),
    ]
}

fn proposed() -> [UiValue; 3] {
    [
        UiValue::Bool(true),
        UiValue::from("wax"),
        UiValue::F64(70.0),
    ]
}

fn skin(ports: [&str; 3]) -> String {
    SKIN.replace("@TOGGLE@", ports[0])
        .replace("@TABS@", ports[1])
        .replace("@NUMBER@", ports[2])
}

struct Harness {
    tree: UiTree,
    store: DataStore,
    runtime: BaseRuntime,
    mount: MountedBlueprint,
    text: TextLayoutCache,
}

impl Harness {
    fn new(source: &str, values: [UiValue; 3]) -> Self {
        let mut tree = UiTree::new();
        let mut store = DataStore::new();
        for (path, value) in HOST_PATHS.into_iter().zip(values).chain([
            ("muted", UiValue::Bool(false)),
            ("ornament", UiValue::F64(1.0)),
            ("panel_style", UiValue::from("flex")),
        ]) {
            let path = store.path(path);
            let _ = store.set(path, value);
        }
        let mut runtime = BaseRuntime::default();
        let mount = runtime
            .mount(
                &mut tree,
                &mut store,
                parse_blueprint(source).unwrap(),
                "PaperMachine",
                Default::default(),
            )
            .unwrap();
        let mut harness = Self {
            tree,
            store,
            runtime,
            mount,
            text: TextLayoutCache::new(),
        };
        harness.layout();
        harness
    }

    fn layout(&mut self) {
        self.tree.layout(
            LayoutPass::new(ViewportMetrics::new([280.0, 220.0])).with_text(&mut self.text, 1.0),
        );
    }

    fn root(&self) -> NodeId {
        self.mount.root()
    }

    fn node(&self, key: &str) -> NodeId {
        self.mount
            .live_nodes()
            .find(|&node| {
                self.tree.key(node) == Some(key)
                    || self
                        .tree
                        .semantic_node(node)
                        .is_some_and(|semantics| semantics.test_id.as_deref() == Some(key))
            })
            .unwrap()
    }

    fn control(&self, name: &str) -> ControlId {
        self.runtime.control(self.node(name)).unwrap()
    }

    fn state(&self, control: &str) -> &fret_base::ControlState {
        self.runtime.state(self.control(control)).unwrap()
    }

    fn reload(&mut self, source: &str) -> Result<(), fret_data::BlueprintError> {
        self.runtime.reload(
            &mut self.tree,
            &mut self.store,
            &mut self.mount,
            parse_blueprint(source).unwrap(),
        )
    }

    fn flush(&mut self) {
        self.runtime
            .flush(&mut self.tree, &mut self.store, &mut self.mount)
            .unwrap();
    }

    fn set(&mut self, path: &str, value: UiValue) {
        let path = self.store.path(path);
        assert!(self.store.set(path, value));
    }

    fn focus(&mut self, target: &str, seat: SeatId) {
        let root = self.root();
        let target = self.node(target);
        assert!(self.tree.set_focus_for_seat(root, seat, target));
    }

    fn input(
        &mut self,
        target: &str,
        source: ChangeSource,
        seat: SeatId,
        event: ControlEvent,
    ) -> Option<EditKey> {
        let root = self.root();
        let target = self.node(target);
        self.runtime.handle(
            &mut self.tree,
            &mut self.store,
            root,
            ControlInput {
                target,
                source,
                seat,
                event,
            },
        )
    }

    fn commit(&mut self, target: &str, value: UiValue) -> EditKey {
        self.input(
            target,
            ChangeSource::Keyboard,
            SeatId::PRIMARY,
            ControlEvent::Commit(value),
        )
        .unwrap()
    }

    fn dispatch(&mut self, event: InputEvent) -> fret_core::InputResponse {
        let root = self.root();
        self.runtime.dispatch(
            &mut self.tree,
            &mut self.store,
            root,
            event,
            Default::default(),
        )
    }

    fn acknowledge(&mut self, key: EditKey, outcome: WriteOutcome) -> bool {
        self.runtime
            .acknowledge_write(&mut self.tree, &mut self.store, key, outcome)
    }

    fn text(&self) -> &str {
        match self.tree.kind(self.node("etch")).unwrap() {
            NodeKind::Text(text) => text,
            kind => panic!("expected text input, got {kind:?}"),
        }
    }

    fn type_number(&mut self, text: &str) {
        self.focus("etch", SeatId::PRIMARY);
        let node = self.node("etch");
        let length = self
            .tree
            .text_edit(node)
            .unwrap()
            .draft()
            .encode_utf16()
            .count();
        let _ = self.tree.set_text_selection_utf16(node, [0, length]);
        assert!(self.dispatch(InputEvent::TextCommit(text.into())).consumed);
    }
}

fn key(key: KeyCode) -> InputEvent {
    InputEvent::KeyDown {
        stroke: KeyStroke::logical(key, Default::default()),
        repeat: false,
    }
}

#[test]
fn invalid_candidates_preserve_the_previous_mount_focus_and_part_index() {
    let source = skin(TWO_WAY);
    let mut ui = Harness::new(&source, defaults());
    ui.type_number("38");
    let editor = ui.node("etch");
    let draft = ui.state("caliper").edit_key();
    let tree_len = ui.tree.len();
    let initial = ROOTS.map(|root| ui.control(root));
    let _ = ui.runtime.take_delta();
    for (part, candidate) in [
        ("trigger", source.replace("@part(trigger)", "@part(trim)")),
        ("tab", source.replace("@part(tab)", "@part(trim)")),
        ("input", source.replace("@part(input)", "@part(trim)")),
    ] {
        let error = ui
            .reload(&candidate)
            .unwrap_err()
            .control_attachment()
            .unwrap();
        assert_eq!(error.part, part);
        assert!(matches!(
            error.kind,
            ControlAttachErrorKind::Missing {
                minimum: 1,
                actual: 0
            }
        ));
    }
    ui.set("extra_part", UiValue::Bool(true));
    for (part, placement) in [
        ("trigger", "text &reed @part(trigger)"),
        ("strip", "box &spine @part(strip)"),
        ("handle", "box &rail @part(handle)"),
    ] {
        let line = source
            .lines()
            .find(|line| line.contains(placement))
            .unwrap();
        let candidate = source.replace(
            line,
            &format!("if (extra_part) {{ box &excess @part({part}) }}\n{line}"),
        );
        let error = ui
            .reload(&candidate)
            .unwrap_err()
            .control_attachment()
            .unwrap();
        assert_eq!(error.part, part);
        assert!(matches!(
            error.kind,
            ControlAttachErrorKind::Duplicate {
                maximum: 1,
                actual: 2
            }
        ));
    }
    let duplicate = source.replace(
        "box &rail @part(handle)",
        "box @part(handle)\n                box &rail @part(handle)",
    );
    let error = parse_blueprint(&duplicate)
        .unwrap()
        .compile(fret_base::CONTROL_TAGS)
        .unwrap_err();
    assert!(matches!(
        error.control_attachment().unwrap().kind,
        ControlAttachErrorKind::Duplicate { .. }
    ));
    assert_eq!(ui.tree.len(), tree_len);
    assert_eq!(ROOTS.map(|root| ui.control(root)), initial);
    assert_eq!(ui.tree.focused(), Some(editor));
    assert_eq!(ui.state("caliper").edit_key(), draft);
    assert_eq!(ui.text(), "38");
    assert!(ui.runtime.take_delta().parts.is_empty());
}

#[test]
fn controlled_toggle_keeps_the_physical_pointer_seat_through_settlement() {
    let mut ui = Harness::new(&skin(CONTROLLED), defaults());
    let seat = SeatId(2);
    let device = fret_core::InputDeviceId(9);
    let root = ui.root();
    let target = ui.node("reed");
    let bounds = ui.tree.visual_bounds(target).unwrap();
    let point = [
        bounds.x + bounds.width / 2.0,
        bounds.y + bounds.height / 2.0,
    ];
    ui.tree.set_pointer_device_seat(device, seat);
    let _ = ui.tree.drain_actions().count();
    for event in [
        InputEvent::PointerDown {
            id: PointerId::Mouse,
            button: PointerButton::Primary,
            point,
        },
        InputEvent::PointerUp {
            id: PointerId::Mouse,
            button: PointerButton::Primary,
            point,
        },
    ] {
        assert!(
            ui.runtime
                .dispatch_for_pointer(
                    &mut ui.tree,
                    &mut ui.store,
                    root,
                    event,
                    Default::default(),
                    (Some(device), None),
                )
                .consumed
        );
    }
    let edit = ui.state("relay").edit_key().expect("controlled proposal");
    assert_eq!(edit.seat, seat);
    let actions = ui
        .store
        .publish_frame(&mut ui.tree, [])
        .unwrap()
        .into_actions()
        .collect::<Vec<_>>();
    let [
        action @ UiAction::Trigger {
            payload: Some(UiValue::Bool(true)),
            source_kind: ChangeSource::Mouse,
            seat: owner,
            ..
        },
    ] = actions.as_slice()
    else {
        panic!("expected a single toggle proposal, got {actions:?}");
    };
    assert_eq!(*owner, seat);
    assert_eq!(ui.runtime.edit_key_for_action(action), Some(edit));
    let path = ui.state("relay").port().read_path().unwrap();
    let accepted = WriteOutcome::Accepted {
        canonical: UiValue::Bool(true),
        revision: ui.store.revision(path).unwrap() + 1,
    };
    assert!(!ui.acknowledge(
        EditKey {
            seat: SeatId::PRIMARY,
            ..edit
        },
        accepted.clone()
    ));
    assert!(ui.acknowledge(edit, accepted));
    assert_eq!(ui.state("relay").accepted_value(), &UiValue::Bool(true));
}

#[test]
fn null_bindings_keep_the_authored_mode_and_local_targets_commit_atomically() {
    for (ports, mode) in [
        (TWO_WAY, PortMode::TwoWay),
        (CONTROLLED, PortMode::Controlled),
    ] {
        let ui = Harness::new(&skin(ports), std::array::from_fn(|_| UiValue::Null));
        for name in ROOTS {
            assert_eq!(ui.state(name).port().mode(), mode);
        }
    }

    let source = skin([
        r#"value <=> memory_relay"#,
        r#"value <=> memory_folio"#,
        r#"value <=> memory_caliper"#,
    ]).replace("template PaperMachine {", "template PaperMachine {\n    state memory_relay: Bool = false\n    state memory_folio: String = \"ink\"\n    state memory_caliper: Number = 10.0");
    let mut ui = Harness::new(&source, defaults());
    for (index, value) in proposed().into_iter().enumerate() {
        ui.commit(TARGETS[index], value.clone());
        ui.flush();
        let state = ui.state(ROOTS[index]);
        assert_eq!(state.accepted_value(), &value);
        assert_eq!(
            ui.store.get(state.port().read_path().unwrap()),
            Some(&value)
        );
    }
    assert!(
        ui.store
            .publish_frame(&mut ui.tree, [])
            .unwrap()
            .actions
            .is_empty()
    );
    ui.flush();
    for root in ROOTS {
        assert_eq!(ui.state(root).change_source(), ChangeSource::Keyboard);
    }

    let number_path = ui.state("caliper").port().read_path().unwrap();
    ui.commit("etch", UiValue::F64(40.0));
    ui.flush();
    let draft = ui
        .input(
            "etch",
            ChangeSource::Keyboard,
            SeatId::PRIMARY,
            ControlEvent::Preview(UiValue::F64(45.0)),
        )
        .unwrap();
    assert!(ui.store.set(number_path, UiValue::F64(70.0)));
    ui.flush();
    let state = ui.state("caliper");
    assert_eq!(state.edit_key(), Some(draft));
    assert_eq!(state.draft_value(), Some(&UiValue::F64(45.0)));
    assert_eq!(state.accepted_value(), &UiValue::F64(70.0));
    assert!(matches!(
        state.issue(),
        Some(WriteIssue::Conflict {
            current: UiValue::F64(70.0),
            ..
        })
    ));
}

#[test]
fn rejection_keeps_each_draft_focus_and_accepted_side_effects() {
    let mut ui = Harness::new(&skin(TWO_WAY), defaults());
    let values = proposed();
    let accepted = defaults();
    let reject = WriteRejection {
        code: "locked".into(),
        message: "The document is locked".into(),
    };
    for (index, target) in TARGETS.into_iter().enumerate() {
        ui.focus(target, SeatId::PRIMARY);
        let key = if target == "etch" {
            ui.type_number("0070");
            assert!(ui.dispatch(key(KeyCode::Enter)).consumed);
            ui.state("caliper").edit_key().unwrap()
        } else {
            ui.commit(target, values[index].clone())
        };
        let actions = ui
            .store
            .publish_frame(&mut ui.tree, [])
            .unwrap()
            .into_actions()
            .collect::<Vec<_>>();
        assert!(actions.iter().any(|action| matches!(
            action,
            UiAction::SetPath {
                phase: EditPhase::Commit,
                ..
            }
        ) && ui.runtime.edit_key_for_action(action)
            == Some(key)));
        assert!(ui.acknowledge(key, WriteOutcome::Rejected(reject.clone())));
        assert!(!ui.acknowledge(key, WriteOutcome::Rejected(reject.clone())));
        let state = ui.state(ROOTS[index]);
        assert_eq!(state.accepted_value(), &accepted[index]);
        assert_eq!(state.draft_value(), Some(&values[index]));
        assert_eq!(state.issue(), Some(&WriteIssue::Rejected(reject.clone())));
        let node = ui.node(target);
        assert_eq!(ui.tree.focused(), Some(node));
        assert!(ui.tree.pseudo_state(node).contains(PseudoState::INVALID));
        assert_eq!(ui.tree.state_attr(node, "data-invalid"), Some("true"));
        assert!(
            ui.tree
                .semantic_flags(node)
                .contains(SemanticsFlags::INVALID)
        );
    }
    assert_eq!(ui.text(), "0070");
    assert!(ui.tree.eligibility(ui.node("inkwell")).is_painted());
    assert!(!ui.tree.eligibility(ui.node("seal")).is_painted());
    assert!(ui.mount.is_live_node(ui.node("seal")));
    assert!(
        !ui.tree
            .pseudo_state(ui.node("reed"))
            .contains(PseudoState::CHECKED)
    );
}

#[test]
fn identical_acceptance_and_canonical_values_publish_without_old_readback() {
    let mut ui = Harness::new(&skin(TWO_WAY), defaults());
    let canonical = [
        UiValue::Bool(true),
        UiValue::from("wax"),
        UiValue::F64(42.0),
    ];
    for (index, value) in proposed().into_iter().enumerate() {
        let proposal = ui.commit(TARGETS[index], value);
        assert!(ui.acknowledge(
            proposal,
            WriteOutcome::Accepted {
                canonical: canonical[index].clone(),
                revision: 17
            }
        ));
        ui.flush();
        assert_eq!(ui.state(ROOTS[index]).displayed_value(), &canonical[index]);
        assert_eq!(ui.state(ROOTS[index]).revision(), 17);
        assert!(ui.state(ROOTS[index]).draft_value().is_none());
        ui.set(HOST_PATHS[index], canonical[index].clone());
        ui.flush();
        let identical = ui.commit(TARGETS[index], canonical[index].clone());
        assert!(ui.acknowledge(
            identical,
            WriteOutcome::Accepted {
                canonical: canonical[index].clone(),
                revision: 18
            }
        ));
        assert_eq!(ui.state(ROOTS[index]).revision(), 18);
        assert!(ui.state(ROOTS[index]).draft_value().is_none());
    }
    assert_eq!(ui.text(), "42");
    assert!(!ui.tree.eligibility(ui.node("inkwell")).is_painted());
    assert!(ui.tree.eligibility(ui.node("seal")).is_painted());
}

#[test]
fn controlled_proposals_survive_submission_and_attribute_flush_echoes() {
    let mut ui = Harness::new(&skin(CONTROLLED), defaults());
    let _ = ui.runtime.take_delta();
    for (index, value) in proposed().into_iter().enumerate() {
        let edit = ui
            .input(
                TARGETS[index],
                ChangeSource::Agent,
                SeatId(3),
                ControlEvent::Commit(value.clone()),
            )
            .unwrap();
        let action = ui
            .store
            .publish_frame(&mut ui.tree, [])
            .unwrap()
            .into_actions()
            .last()
            .unwrap();
        assert!(
            matches!(&action, UiAction::Trigger { payload: Some(payload), source_kind: ChangeSource::Agent, seat: SeatId(3), .. } if payload == &value)
        );
        assert_eq!(ui.runtime.edit_key_for_action(&action), Some(edit));
        ui.runtime.tick(&mut ui.tree, 0);
        ui.flush();
        let state = ui.state(ROOTS[index]);
        assert_eq!(state.draft_phase(), Some(DraftPhase::Settling));
        assert_eq!(state.displayed_value(), &value);
        assert_ne!(state.accepted_value(), &value);
        ui.set(HOST_PATHS[index], value.clone());
        ui.store.flush(&mut ui.tree);
        ui.flush();
        assert_eq!(ui.state(ROOTS[index]).accepted_value(), &value);
        assert_eq!(ui.state(ROOTS[index]).change_source(), ChangeSource::Agent);
        assert!(ui.state(ROOTS[index]).issue().is_none());
        assert!(
            ui.runtime
                .take_delta()
                .ports
                .iter()
                .any(|delta| matches!(delta,
            PortDelta::ValueChanged { control, current, source: ChangeSource::Agent, .. }
            if *control == edit.control && current == &value))
        );
    }
    ui.commit("reed", UiValue::Bool(false));
    ui.runtime.tick(&mut ui.tree, 1);
    assert_eq!(
        ui.state("relay").draft_phase(),
        Some(DraftPhase::AwaitingReceipt)
    );
    assert_eq!(ui.state("relay").draft_value(), Some(&UiValue::Bool(false)));
}

#[test]
fn an_echo_can_arrive_during_a_new_draft_but_foreign_changes_conflict() {
    let mut ui = Harness::new(&skin(TWO_WAY), defaults());
    let values = proposed();
    let foreign = [UiValue::Null, UiValue::from("ink"), UiValue::F64(17.0)];
    for (index, target) in TARGETS.into_iter().enumerate() {
        let edit = ui.commit(target, values[index].clone());
        let path = ui.state(ROOTS[index]).port().read_path().unwrap();
        let revision = ui.store.revision(path).unwrap() + 1;
        assert!(ui.acknowledge(
            edit,
            WriteOutcome::Accepted {
                canonical: values[index].clone(),
                revision
            }
        ));
        let draft = ui
            .input(
                target,
                ChangeSource::Gamepad,
                SeatId(2),
                ControlEvent::Preview(defaults()[index].clone()),
            )
            .unwrap();
        ui.set(HOST_PATHS[index], values[index].clone());
        ui.flush();
        assert_eq!(ui.state(ROOTS[index]).edit_key(), Some(draft));
        assert_eq!(
            ui.state(ROOTS[index]).change_source(),
            ChangeSource::Keyboard
        );
        assert!(ui.state(ROOTS[index]).issue().is_none());
        ui.set(HOST_PATHS[index], foreign[index].clone());
        ui.flush();
        let state = ui.state(ROOTS[index]);
        assert!(
            matches!(state.issue(), Some(WriteIssue::Conflict { current, .. }) if current == &foreign[index])
        );
        assert_eq!(state.draft_value(), Some(&defaults()[index]));
        assert_eq!(state.accepted_value(), &foreign[index]);
    }
}

#[test]
fn same_value_store_update_cannot_accept_a_pending_two_way_tab_edit() {
    let mut ui = Harness::new(&skin(TWO_WAY), defaults());
    let edit = ui.commit("alder", UiValue::from("wax"));
    ui.set("remote_folios", UiValue::from("wax"));
    ui.flush();
    assert_eq!(ui.state("folios").edit_key(), Some(edit));
    assert_eq!(ui.state("folios").draft_phase(), Some(DraftPhase::Settling));
    assert_eq!(ui.state("folios").accepted_value(), &UiValue::from("ink"));
    assert!(ui.tree.eligibility(ui.node("inkwell")).is_painted());
    assert!(!ui.tree.eligibility(ui.node("seal")).is_painted());
    let rejection = WriteRejection {
        code: "locked".into(),
        message: "Selection is locked".into(),
    };
    assert!(ui.acknowledge(edit, WriteOutcome::Rejected(rejection.clone())));
    assert_eq!(
        ui.state("folios").issue(),
        Some(&WriteIssue::Rejected(rejection))
    );
    assert_eq!(ui.state("folios").draft_phase(), Some(DraftPhase::Editing));
    assert!(!ui.tree.eligibility(ui.node("seal")).is_painted());
}

#[test]
fn late_receipt_retires_the_draft_without_overwriting_a_newer_readback() {
    let mut ui = Harness::new(&skin(TWO_WAY), defaults());
    let edit = ui.commit("etch", UiValue::F64(11.0));
    let path = ui.state("caliper").port().read_path().unwrap();
    ui.set("remote_caliper", UiValue::F64(11.0));
    let late_revision = ui.store.revision(path).unwrap();
    ui.set("remote_caliper", UiValue::F64(12.0));
    let latest_revision = ui.store.revision(path).unwrap();
    ui.flush();
    assert_eq!(ui.state("caliper").accepted_value(), &UiValue::F64(12.0));

    let receipt = WriteOutcome::Accepted {
        canonical: UiValue::F64(11.0),
        revision: late_revision,
    };
    let stale = EditKey {
        generation: edit.generation.wrapping_add(1),
        ..edit
    };
    assert!(!ui.acknowledge(stale, receipt.clone()));
    assert_eq!(ui.state("caliper").edit_key(), Some(edit));
    ui.runtime.take_delta();
    assert!(ui.acknowledge(edit, receipt));
    ui.flush();
    let state = ui.state("caliper");
    assert_eq!(state.accepted_value(), &UiValue::F64(12.0));
    assert_eq!(state.revision(), latest_revision);
    assert_eq!(state.reason(), fret_base::ChangeReason::External);
    assert_eq!(state.edit_key(), None);
    assert!(state.issue().is_none());
    assert!(ui.runtime.take_delta().ports.is_empty());
    ui.set("remote_caliper", UiValue::F64(11.0));
    ui.flush();
    assert_eq!(ui.state("caliper").accepted_value(), &UiValue::F64(11.0));
}

#[test]
fn conflict_retry_begins_at_the_latest_authoritative_number() {
    for newer_readback in [false, true] {
        let mut ui = Harness::new(&skin(TWO_WAY), defaults());
        let proposed = UiValue::F64(30.0);
        let edit = ui.commit("etch", proposed.clone());
        let path = ui.state("caliper").port().read_path().unwrap();
        ui.store
            .publish_frame(&mut ui.tree, [&mut ui.mount])
            .unwrap();
        let current = UiValue::F64(20.0);
        let conflict_revision = ui.store.revision(path).unwrap() + u64::from(!newer_readback);
        let (accepted, revision) = if newer_readback {
            // A matching two-way readback has been observed but still awaits the receipt.
            assert!(ui.store.set(path, proposed.clone()));
            ui.flush();
            assert_eq!(ui.state("caliper").accepted_value(), &UiValue::F64(10.0));
            (proposed.clone(), ui.store.revision(path).unwrap())
        } else {
            (current.clone(), conflict_revision)
        };
        let conflict = WriteOutcome::Conflict {
            current,
            revision: conflict_revision,
        };
        assert!(ui.acknowledge(edit, conflict.clone()));
        assert!(!ui.acknowledge(edit, conflict));
        let state = ui.state("caliper");
        let retry = state.edit_key().unwrap();
        assert_ne!(retry.tx, edit.tx);
        assert_eq!(state.draft_phase(), Some(DraftPhase::Editing));
        assert_eq!(state.accepted_value(), &accepted);
        assert_eq!(state.draft_value(), Some(&proposed));
        assert_eq!(
            state.issue(),
            Some(&WriteIssue::Conflict {
                current: accepted.clone(),
                revision,
            })
        );

        assert_eq!(ui.commit("etch", proposed.clone()), retry);
        let actions: Vec<_> = ui
            .store
            .publish_frame(&mut ui.tree, [&mut ui.mount])
            .unwrap()
            .into_actions()
            .collect();
        let [
            UiAction::SetPath {
                phase: EditPhase::Begin,
                mode: EditMode::Absolute(baseline),
                tx: begin,
                ..
            },
            UiAction::SetPath {
                phase: EditPhase::Commit,
                mode: EditMode::Absolute(value),
                tx: commit,
                ..
            },
        ] = actions.as_slice()
        else {
            panic!("expected retry Begin and Commit, got {actions:?}");
        };
        assert_eq!((begin.0, commit.0), (retry.tx, retry.tx));
        assert_eq!(baseline, &accepted);
        assert_eq!(value, &proposed);
    }
}

#[test]
fn compatible_reload_refreshes_only_unedited_local_defaults() {
    let mut ui = Harness::new(&skin(LOCAL), defaults());
    let number = ui.node("caliper");
    let source = skin(LOCAL).replace("default-value: 10", "default-value: 12");
    ui.reload(&source).unwrap();
    assert_eq!(ui.node("caliper"), number);
    assert_eq!(ui.text(), "12");
    ui.commit("etch", UiValue::F64(25.0));
    let source = source.replace("default-value: 12", "default-value: 16");
    ui.reload(&source).unwrap();
    assert_eq!(ui.node("caliper"), number);
    assert_eq!(ui.state("caliper").accepted_value(), &UiValue::F64(25.0));
    ui.runtime
        .hard_reset_mount_state(&mut ui.tree, &mut ui.store, &mut ui.mount)
        .unwrap();
    assert_eq!(ui.text(), "16");
}

#[test]
fn back_to_back_receipts_preserve_attribution_until_each_readback() {
    let mut ui = Harness::new(&skin(TWO_WAY), defaults());
    let path = ui.state("caliper").port().read_path().unwrap();
    let first = ui.store.revision(path).unwrap() + 1;
    for (number, source, revision) in [
        (20.0, ChangeSource::Keyboard, first),
        (30.0, ChangeSource::Gamepad, first + 1),
    ] {
        let canonical = UiValue::F64(number);
        let edit = ui
            .input(
                "etch",
                source,
                SeatId::PRIMARY,
                ControlEvent::Commit(canonical.clone()),
            )
            .unwrap();
        assert!(ui.acknowledge(
            edit,
            WriteOutcome::Accepted {
                canonical,
                revision
            }
        ));
    }
    let draft = ui
        .input(
            "etch",
            ChangeSource::Agent,
            SeatId::PRIMARY,
            ControlEvent::Preview(UiValue::F64(35.0)),
        )
        .unwrap();
    let _ = ui.runtime.take_delta();
    for number in [20.0, 30.0] {
        ui.set("remote_caliper", UiValue::F64(number));
        ui.flush();
        let state = ui.state("caliper");
        assert_eq!(state.accepted_value(), &UiValue::F64(30.0));
        assert_eq!(state.revision(), first + 1);
        assert_eq!(state.change_source(), ChangeSource::Gamepad);
        assert_eq!(state.edit_key(), Some(draft));
        assert!(state.issue().is_none());
        assert!(ui.runtime.take_delta().ports.is_empty());
    }
    ui.set("remote_caliper", UiValue::F64(20.0));
    ui.flush();
    assert_eq!(
        ui.state("caliper").change_source(),
        ChangeSource::Programmatic
    );
    assert!(matches!(
        ui.state("caliper").issue(),
        Some(WriteIssue::Conflict { .. })
    ));
}

#[test]
fn older_non_echo_readback_cannot_rewind_an_accepted_revision() {
    let mut ui = Harness::new(&skin(TWO_WAY), defaults());
    let path = ui.state("caliper").port().read_path().unwrap();
    let revision = ui.store.revision(path).unwrap() + 2;
    let canonical = UiValue::F64(30.0);
    let edit = ui.commit("etch", canonical.clone());
    assert!(ui.acknowledge(
        edit,
        WriteOutcome::Accepted {
            canonical: canonical.clone(),
            revision
        }
    ));
    for number in [20.0, 30.0] {
        ui.set("remote_caliper", UiValue::F64(number));
        ui.flush();
        assert_eq!(ui.state("caliper").accepted_value(), &canonical);
        assert_eq!(ui.state("caliper").revision(), revision);
        assert_eq!(ui.state("caliper").change_source(), ChangeSource::Keyboard);
    }
}

#[test]
fn unversioned_receipt_does_not_swallow_a_later_independent_value() {
    let mut ui = Harness::new(&skin(CONTROLLED), defaults());
    for (revision, number) in [(1, 20.0), (2, 30.0)] {
        let canonical = UiValue::F64(number);
        let key = ui.commit("etch", canonical.clone());
        assert!(ui.acknowledge(
            key,
            WriteOutcome::Accepted {
                canonical,
                revision
            }
        ));
    }
    ui.set("remote_caliper", UiValue::F64(20.0));
    ui.flush();
    assert_eq!(ui.state("caliper").accepted_value(), &UiValue::F64(20.0));
    assert!(ui.runtime.take_delta().ports.iter().any(|delta| matches!(
        delta,
        PortDelta::ValueChanged {
            current: UiValue::F64(20.0),
            reason: ChangeReason::External,
            ..
        }
    )));
}

#[test]
fn rebind_and_unmount_drop_undrained_host_commits() {
    for unmount in [false, true] {
        let mut ui = Harness::new(&skin(TWO_WAY), defaults());
        let edit = ui.commit("etch", UiValue::F64(30.0));
        assert!(ui.tree.pending_actions().iter().any(|action| matches!(
            action,
            UiAction::SetPath {
                phase: EditPhase::Commit,
                ..
            }
        )));
        if unmount {
            ui.runtime
                .unmount(&mut ui.tree, &mut ui.store, &mut ui.mount);
        } else {
            ui.reload(&skin(TWO_WAY).replace("<=> remote_caliper", "<=> alternate"))
                .unwrap();
        }
        let actions = ui
            .store
            .publish_frame(&mut ui.tree, [])
            .unwrap()
            .into_actions()
            .collect::<Vec<_>>();
        assert!(
            matches!(actions.as_slice(), [UiAction::SetPath { tx, phase: EditPhase::Cancel, reason: ChangeReason::Programmatic, .. }] if tx.0 == edit.tx)
        );
    }
}

#[test]
fn pooled_local_port_reads_the_new_rows_default_after_recycle() {
    let mut ui = Harness::new(&skin(LOCAL), defaults());
    let module = parse_blueprint(
        r#"
        @fret(1)

        template Row {
            state checked: Bool = false
            toggle &row_toggle {
                key: "row_toggle"
                default-value: checked
                box &row_trigger @part(trigger) {
                    key: "row_trigger"
                    width: 20px
                    height: 20px
                }
            }
        }
    "#,
    )
    .unwrap()
    .compile(CONTROL_TAGS)
    .unwrap();
    let mut pool = fret_data::VirtualRowPool::new(module, "Row", 1, ["checked"]);
    let container = ui.node("paper");
    pool.reconcile(
        &mut ui.tree,
        &mut ui.store,
        container,
        [("old", &[false.into()][..])],
    )
    .unwrap();
    let row = pool.row_mount(&"old").unwrap();
    ui.runtime.attach(&mut ui.tree, &mut ui.store, row).unwrap();
    row.take_delta(&mut ui.store);
    let root = ui.tree.find_by_key(row.root(), "row_toggle").unwrap();
    let target = ui.tree.find_by_key(root, "row_trigger").unwrap();
    let id = ui.runtime.control(root).unwrap();
    let surface = ui.root();
    assert!(
        ui.runtime
            .handle(
                &mut ui.tree,
                &mut ui.store,
                surface,
                ControlInput {
                    target,
                    seat: SeatId::PRIMARY,
                    source: ChangeSource::Keyboard,
                    event: ControlEvent::Activate
                }
            )
            .is_some()
    );
    assert_eq!(
        ui.runtime.state(id).unwrap().accepted_value(),
        &UiValue::Bool(true)
    );
    pool.reconcile(
        &mut ui.tree,
        &mut ui.store,
        container,
        [("new", &[false.into()][..])],
    )
    .unwrap();
    let row = pool.row_mount(&"new").unwrap();
    let delta = row.take_delta(&mut ui.store);
    assert!(delta.sessions_reset.contains(&root));
    ui.runtime
        .reconcile(&mut ui.tree, &mut ui.store, row, &delta);
    assert_eq!(ui.runtime.control(root), Some(id));
    assert_eq!(
        ui.runtime.state(id).unwrap().accepted_value(),
        &UiValue::Bool(false)
    );
}

#[test]
fn a_local_number_port_clears_cached_value_and_editing_when_made_secret() {
    let source = skin([LOCAL[0], LOCAL[1], r#"value <=> memory_caliper"#]).replace(
        "template PaperMachine {",
        "template PaperMachine {\n    state memory_caliper: Number = 10.0",
    );
    let mut ui = Harness::new(&source, defaults());
    let path = ui.state("caliper").port().read_path().unwrap();
    ui.type_number("0070");
    let edit = ui.state("caliper").edit_key().unwrap();
    assert_eq!(ui.text(), "0070");
    assert!(ui.store.set_privacy(path, PathPrivacy::Secret));
    assert!(ui.store.set(path, UiValue::F64(85.0)));
    ui.flush();
    assert_eq!(ui.store.get(path), Some(&UiValue::F64(85.0)));
    assert_eq!(ui.store.public_value(path), None);
    assert_eq!(ui.state("caliper").accepted_value(), &UiValue::Null);
    assert_eq!(ui.state("caliper").draft_text(), None);
    assert_eq!(ui.text(), "");
    assert_eq!(ui.tree.text_edit(ui.node("etch")).unwrap().draft(), "");
    assert_eq!(ui.runtime.take_delta().cancelled, [edit]);
    assert!(ui.store.set(path, UiValue::F64(91.0)));
    ui.flush();
    assert_eq!(ui.text(), "");
}

#[test]
fn number_text_settles_one_frame_and_restores_on_late_rejection() {
    let mut ui = Harness::new(&skin(TWO_WAY), defaults());
    ui.type_number("0070");
    assert!(ui.dispatch(key(KeyCode::Enter)).consumed);
    let edit = ui.state("caliper").edit_key().unwrap();
    let rejection = WriteRejection {
        code: "locked".into(),
        message: "Number is locked".into(),
    };
    ui.runtime.tick(&mut ui.tree, 0);
    assert_eq!(
        ui.state("caliper").draft_phase(),
        Some(DraftPhase::Settling)
    );
    assert_eq!(ui.text(), "0070");
    ui.runtime.tick(&mut ui.tree, 1);
    assert_eq!(
        ui.state("caliper").draft_phase(),
        Some(DraftPhase::AwaitingReceipt)
    );
    assert_eq!(ui.state("caliper").draft_text(), Some("0070"));
    assert_eq!(ui.text(), "10");
    assert_eq!(ui.tree.text_edit(ui.node("etch")).unwrap().draft(), "10");
    assert!(ui.acknowledge(edit, WriteOutcome::Rejected(rejection.clone())));
    let state = ui.state("caliper");
    assert_eq!(state.draft_phase(), Some(DraftPhase::Editing));
    assert_eq!(state.issue(), Some(&WriteIssue::Rejected(rejection)));
    assert_ne!(state.edit_key(), Some(edit));
    assert_eq!(ui.text(), "0070");
}

#[test]
fn focused_numeric_drafts_survive_controlled_updates_and_commit_on_blur() {
    let mut ui = Harness::new(&skin(CONTROLLED), defaults());
    for (text, observed) in [("-", 19.0), ("0.", 20.0), ("0.0", 21.0)] {
        ui.type_number(text);
        ui.set("remote_caliper", UiValue::F64(observed));
        ui.flush();
        assert_eq!(
            ui.state("caliper").accepted_value(),
            &UiValue::F64(observed)
        );
        assert_eq!(ui.state("caliper").draft_text(), Some(text));
        assert_eq!(ui.text(), text);
        assert_eq!(ui.tree.text_edit(ui.node("etch")).unwrap().draft(), text);
    }
    let bounds = ui.tree.visual_bounds(ui.node("reed")).unwrap();
    ui.dispatch(InputEvent::PointerDown {
        id: PointerId::Mouse,
        point: [bounds.x + 2.0, bounds.y + 2.0],
        button: PointerButton::Primary,
    });
    assert_ne!(ui.tree.focused(), Some(ui.node("etch")));
    let batch = ui
        .store
        .publish_frame(&mut ui.tree, [&mut ui.mount])
        .unwrap();
    assert!(matches!(
        batch
            .actions
            .iter()
            .filter(|action| action.edit_phase() == Some(EditPhase::Commit))
            .map(|action| &action.action)
            .collect::<Vec<_>>()
            .as_slice(),
        [UiAction::Trigger {
            payload: Some(UiValue::F64(0.0)),
            ..
        }]
    ));
}

#[test]
fn late_controlled_receipt_can_settle_the_original_edit_after_an_external_change() {
    let mut ui = Harness::new(&skin(CONTROLLED), defaults());
    ui.type_number("0070");
    assert!(ui.dispatch(key(KeyCode::Enter)).consumed);
    let batch = ui
        .store
        .publish_frame(&mut ui.tree, [&mut ui.mount])
        .unwrap();
    let [action]: [_; 1] = batch
        .actions
        .iter()
        .filter(|action| action.edit_phase() == Some(EditPhase::Commit))
        .collect::<Vec<_>>()
        .try_into()
        .unwrap();
    let edit = ui.runtime.edit_key_for_action(&action.action).unwrap();
    ui.runtime.tick(&mut ui.tree, 1);
    assert_eq!(ui.text(), "10");

    ui.set("remote_caliper", UiValue::F64(19.0));
    ui.flush();
    ui.runtime.tick(&mut ui.tree, 2);
    let state = ui.state("caliper");
    assert_eq!(state.edit_key(), Some(edit));
    assert_eq!(state.draft_phase(), Some(DraftPhase::AwaitingReceipt));
    assert_eq!(state.draft_text(), Some("0070"));
    assert_eq!(ui.text(), "19");
    assert!(matches!(
        state.issue(),
        Some(WriteIssue::Conflict {
            current: UiValue::F64(19.0),
            ..
        })
    ));

    let outcome = WriteOutcome::Accepted {
        canonical: UiValue::F64(42.0),
        revision: 8,
    };
    assert!(ui.acknowledge(edit, outcome.clone()));
    assert_eq!(ui.text(), "42");
    assert_eq!(ui.state("caliper").change_source(), ChangeSource::Keyboard);
    assert!(ui.state("caliper").issue().is_none());
    assert!(ui.state("caliper").edit_key().is_none());

    ui.type_number("56");
    let next = ui.state("caliper").edit_key().unwrap();
    assert_ne!(edit, next);
    assert!(!ui.acknowledge(edit, outcome));
    assert_eq!(ui.state("caliper").edit_key(), Some(next));
    assert_eq!(ui.text(), "56");
}

#[test]
fn canonical_echo_at_a_different_store_revision_keeps_the_receipt_attribution() {
    let mut ui = Harness::new(&skin(TWO_WAY), defaults());
    ui.type_number("0070");
    assert!(ui.dispatch(key(KeyCode::Enter)).consumed);
    let edit = ui.state("caliper").edit_key().unwrap();
    assert!(ui.acknowledge(
        edit,
        WriteOutcome::Accepted {
            canonical: UiValue::F64(42.0),
            revision: 17,
        }
    ));
    ui.runtime.tick(&mut ui.tree, 1);
    ui.flush();
    assert_eq!(ui.text(), "42");
    ui.type_number("50");
    let next = ui.state("caliper").edit_key().unwrap();
    let _ = ui.runtime.take_delta();
    ui.set("remote_caliper", UiValue::F64(42.0));
    ui.flush();
    let state = ui.state("caliper");
    assert_eq!(state.edit_key(), Some(next));
    assert_eq!(state.revision(), 17);
    assert_eq!(state.change_source(), ChangeSource::Keyboard);
    assert!(state.issue().is_none());
    assert_eq!(ui.text(), "50");
    assert!(ui.runtime.take_delta().ports.is_empty());
}

#[test]
fn cancelling_a_mount_retires_its_queued_request_and_receipt_only() {
    let source = skin(CONTROLLED);
    let mut ui = Harness::new(&source, defaults());
    let other_mount = ui
        .runtime
        .mount(
            &mut ui.tree,
            &mut ui.store,
            parse_blueprint(&source).unwrap(),
            "PaperMachine",
            Default::default(),
        )
        .unwrap();
    let other_trigger = ui.tree.find_by_key(other_mount.root(), "reed").unwrap();
    let abandoned = ui.commit("reed", UiValue::Bool(true));
    let retained = ui
        .runtime
        .handle(
            &mut ui.tree,
            &mut ui.store,
            other_mount.root(),
            ControlInput {
                target: other_trigger,
                source: ChangeSource::Gamepad,
                seat: SeatId(2),
                event: ControlEvent::Commit(UiValue::Bool(true)),
            },
        )
        .unwrap();
    ui.focus("etch", SeatId::PRIMARY);
    let input = ui.node("etch");
    assert!(
        ui.dispatch(InputEvent::ImePreedit {
            text: "87".into(),
            selection_utf16: None,
        })
        .consumed
    );
    assert!(ui.tree.marked_range_utf16(input).is_some());
    assert!(ui.state("caliper").edit_key().is_none());
    let _ = ui.runtime.take_delta();
    ui.runtime.cancel_mount_edits(&mut ui.tree, &ui.mount);
    assert!(ui.state("relay").edit_key().is_none());
    assert!(ui.tree.marked_range_utf16(input).is_none());
    assert!(!ui.tree.is_text_editing(input));
    assert_eq!(ui.text(), "10");
    assert_eq!(
        ui.runtime.state(retained.control).unwrap().edit_key(),
        Some(retained)
    );
    assert_eq!(ui.runtime.take_delta().cancelled, [abandoned]);
    let [request] = ui
        .store
        .publish_frame(&mut ui.tree, [])
        .unwrap()
        .into_actions()
        .collect::<Vec<_>>()
        .try_into()
        .unwrap();
    assert_eq!(ui.runtime.edit_key_for_action(&request), Some(retained));
    let receipt = WriteOutcome::Accepted {
        canonical: UiValue::Bool(true),
        revision: 2,
    };
    assert!(!ui.acknowledge(abandoned, receipt.clone()));
    assert!(ui.acknowledge(retained, receipt));
    assert_eq!(ui.state("relay").accepted_value(), &UiValue::Bool(false));
}

#[test]
fn hard_reset_restores_implicit_control_defaults_from_the_current_mount() {
    let mut ports = LOCAL;
    ports[2] = r#"default-value: remote_caliper"#;
    let mut ui = Harness::new(&skin(ports), defaults());
    ui.commit("reed", UiValue::Bool(true));
    ui.commit("etch", 70.0.into());
    assert_eq!(ui.state("relay").accepted_value(), &true.into());
    assert_eq!(ui.text(), "70");

    ui.set("remote_caliper", 42.0.into());
    ui.runtime
        .hard_reset_mount_state(&mut ui.tree, &mut ui.store, &mut ui.mount)
        .unwrap();
    ui.flush();
    assert_eq!(ui.state("relay").accepted_value(), &false.into());
    assert_eq!(ui.text(), "42");
    assert!(
        ui.store
            .publish_frame(&mut ui.tree, [])
            .unwrap()
            .actions
            .is_empty()
    );
}

#[test]
fn seats_own_independent_transactions_and_a_competing_seat_cannot_replace_one() {
    let mut ui = Harness::new(&skin(TWO_WAY), defaults());
    let seat_a = SeatId(4);
    let seat_b = SeatId(7);
    ui.focus("reed", seat_a);
    ui.focus("alder", seat_b);
    let confirm = |seat| InputEvent::Confirm {
        device: ActiveInputDevice::Gamepad,
        seat,
    };
    assert!(ui.dispatch(confirm(seat_a)).consumed);
    assert!(ui.dispatch(confirm(seat_b)).consumed);
    let a = ui.state("relay").edit_key().unwrap();
    let b = ui.state("folios").edit_key().unwrap();
    assert_eq!((a.seat, b.seat), (seat_a, seat_b));
    assert_ne!(a.tx, b.tx);
    assert!(
        ui.input(
            "reed",
            ChangeSource::Gamepad,
            seat_b,
            ControlEvent::Activate
        )
        .is_none()
    );
    assert!(!ui.acknowledge(
        EditKey { seat: seat_b, ..a },
        WriteOutcome::Accepted {
            canonical: UiValue::Bool(true),
            revision: 1
        }
    ));
    assert!(ui.acknowledge(
        b,
        WriteOutcome::Accepted {
            canonical: UiValue::from("wax"),
            revision: 1
        }
    ));
    assert_eq!(ui.state("relay").edit_key(), Some(a));
}

#[test]
fn drag_number_protects_ime_preedit_and_submits_a_relative_scrub() {
    let mut ui = Harness::new(&skin(TWO_WAY), defaults());
    ui.type_number("3");
    let edit = ui.state("caliper").edit_key().unwrap();
    let editor = ui.node("etch");
    let bounds = ui.tree.bounds(ui.node("rail")).unwrap();
    let point = [bounds.x + 3.0, bounds.y + 3.0];
    let press = InputEvent::PointerDown {
        id: PointerId::Mouse,
        point,
        button: PointerButton::Primary,
    };
    let _ = ui
        .store
        .publish_frame(&mut ui.tree, [])
        .unwrap()
        .into_actions()
        .collect::<Vec<_>>();
    assert!(
        ui.dispatch(InputEvent::ImePreedit {
            text: "９".into(),
            selection_utf16: None
        })
        .consumed
    );
    assert!(ui.tree.marked_range_utf16(editor).is_some());
    assert!(ui.dispatch(key(KeyCode::Enter)).consumed);
    assert!(ui.dispatch(press.clone()).consumed);
    assert!(ui.tree.marked_range_utf16(editor).is_some());
    assert!(
        ui.store
            .publish_frame(&mut ui.tree, [])
            .unwrap()
            .actions
            .is_empty()
    );
    assert_eq!(ui.state("caliper").edit_key(), Some(edit));
    assert!(
        ui.dispatch(InputEvent::ImePreedit {
            text: "".into(),
            selection_utf16: None
        })
        .consumed
    );
    assert!(ui.tree.marked_range_utf16(editor).is_none());
    assert!(ui.dispatch(InputEvent::TextCommit("9".into())).consumed);
    ui.tree.finish_ime_key_sequence(ui.root());
    assert_eq!(ui.text(), "39");
    assert!(ui.dispatch(key(KeyCode::Enter)).consumed);
    assert!(ui.tree.pending_actions().iter().any(|action| matches!(
        action,
        UiAction::SetPath {
            phase: EditPhase::Commit,
            reason: ChangeReason::ImeCommit,
            ..
        }
    )));
    assert!(ui.acknowledge(
        edit,
        WriteOutcome::Accepted {
            canonical: UiValue::F64(39.0),
            revision: 1
        }
    ));
    let _ = ui
        .store
        .publish_frame(&mut ui.tree, [])
        .unwrap()
        .into_actions()
        .collect::<Vec<_>>();
    assert!(ui.dispatch(press).consumed);
    assert!(
        ui.dispatch(InputEvent::PointerMove {
            id: PointerId::Mouse,
            point: [point[0] + 5.0, point[1]],
            delta: [5.0, 0.0]
        })
        .consumed
    );
    assert_eq!(ui.tree.state_attr(editor, "data-scrubbing"), Some("true"));
    assert_eq!(ui.text(), "49");
    assert!(
        ui.dispatch(InputEvent::PointerUp {
            id: PointerId::Mouse,
            point,
            button: PointerButton::Primary
        })
        .consumed
    );
    let scrub = ui.state("caliper").edit_key().unwrap();
    let actions = ui
        .store
        .publish_frame(&mut ui.tree, [])
        .unwrap()
        .into_actions()
        .collect::<Vec<_>>();
    let phases: Vec<_> = actions
        .iter()
        .filter_map(|action| match action {
            UiAction::SetPath {
                mode: EditMode::RelativeDelta(delta),
                phase,
                reason: fret_core::ChangeReason::Drag,
                source_kind: ChangeSource::Mouse,
                tx,
                ..
            } if tx.0 == scrub.tx => Some((*phase, *delta)),
            _ => None,
        })
        .collect();
    assert_eq!(
        phases,
        [
            (EditPhase::Begin, 0.0),
            (EditPhase::Live, 10.0),
            (EditPhase::Commit, 10.0),
        ]
    );
    assert_eq!(ui.state("caliper").accepted_value(), &UiValue::F64(39.0));
}

#[test]
fn compatible_reload_preserves_values_and_only_swapped_port_is_cancelled() {
    let source = skin([LOCAL[0], TWO_WAY[1], TWO_WAY[2]]);
    let mut ui = Harness::new(&source, defaults());
    ui.commit("reed", UiValue::Bool(true));
    let tab = ui
        .input(
            "alder",
            ChangeSource::Gamepad,
            SeatId(2),
            ControlEvent::Preview(UiValue::from("wax")),
        )
        .unwrap();
    ui.type_number("63");
    let number = ui.state("caliper").edit_key().unwrap();
    let editor = ui.node("etch");
    let _ = ui.runtime.take_delta();
    let _ = ui
        .store
        .publish_frame(&mut ui.tree, [])
        .unwrap()
        .into_actions()
        .collect::<Vec<_>>();
    let compatible = source
        .replace("default-value: false", "default-value: true")
        .replace("class: \"etched\"", "class: \"etched-revised\"");
    ui.reload(&compatible).unwrap();
    assert_eq!(ui.state("caliper").edit_key(), Some(number));
    assert_eq!(ui.tree.focused(), Some(editor));
    assert_eq!(ui.text(), "63");
    assert!(ui.runtime.take_delta().cancelled.is_empty());
    let swapped = compatible.replace("<=> remote_caliper", "<=> replacement_gauge");
    ui.set("replacement_gauge", UiValue::F64(81.0));
    ui.reload(&swapped).unwrap();
    let delta = ui.runtime.take_delta();
    assert_eq!(delta.cancelled, [number]);
    assert!(delta.ports.iter().any(|delta| matches!(delta, PortDelta::PathChanged { control, .. } if *control == number.control)));
    let actions = ui
        .store
        .publish_frame(&mut ui.tree, [])
        .unwrap()
        .into_actions()
        .collect::<Vec<_>>();
    assert!(
        matches!(actions.as_slice(), [UiAction::SetPath { path, tx, phase: EditPhase::Cancel, .. }] if ui.store.resolve_path(*path) == Some("remote_caliper") && tx.0 == number.tx)
    );
    assert_eq!(ui.state("folios").edit_key(), Some(tab));
    assert_eq!(ui.state("relay").accepted_value(), &UiValue::Bool(true));
    assert_eq!(ui.text(), "81");
    assert!(!ui.acknowledge(
        number,
        WriteOutcome::Accepted {
            canonical: UiValue::F64(63.0),
            revision: 7
        }
    ));
    ui.flush();
    assert!(ui.runtime.take_delta().cancelled.is_empty());
    assert!(
        ui.store
            .publish_frame(&mut ui.tree, [])
            .unwrap()
            .actions
            .is_empty()
    );
}

#[test]
fn part_deltas_use_the_reverse_index_and_ignore_unrelated_properties() {
    let source = skin(LOCAL);
    let mut ui = Harness::new(&source, defaults());
    let init = ui.runtime.take_delta();
    assert!(init.parts.iter().any(
        |delta| matches!(delta, PartDelta::Added(part) if part.owner.part == PartId("trigger"))
    ));
    ui.set("ornament", UiValue::F64(0.5));
    ui.flush();
    let delta = ui.runtime.take_delta();
    assert_eq!(delta.part_nodes_visited, 0);
    assert!(delta.parts.is_empty() && delta.ports.is_empty());

    let from = ui.node("reed");
    let next = source
        .replace("@part(trigger)", "@part(trim)")
        .replace("box &cradle {", "box &cradle @part(trigger) {")
        .replace("@part(handle)", "@part(trim)");
    ui.reload(&next).unwrap();
    let delta = ui.runtime.take_delta();
    let to = ui.node("cradle");
    assert!(delta.parts.iter().any(|delta| matches!(delta, PartDelta::Retargeted { previous, current } if previous.node == from && current.node == to)));
    assert!(delta.parts.iter().any(
        |delta| matches!(delta, PartDelta::Removed(part) if part.owner.part == PartId("handle"))
    ));
    assert_eq!(ui.runtime.part_owner(from), None);
    assert_eq!(
        ui.runtime.part_owner(to).unwrap().control,
        ui.control("relay")
    );
    assert!(delta.part_nodes_visited <= 3);

    ui.reload(&next.replace("default-value: 10", TWO_WAY[2]))
        .unwrap();
    assert!(ui.runtime.take_delta().ports.iter().any(|delta| matches!(
        delta,
        PortDelta::ModeChanged {
            previous: PortMode::Local,
            current: PortMode::TwoWay,
            ..
        }
    )));
}

#[test]
fn independent_skin_projects_roles_selection_numeric_range_and_focus() {
    let source = skin(LOCAL).replace(
        "aria-label: \"Relay\"",
        "aria-label: \"Relay\"; checked: true",
    );
    let mut ui = Harness::new(&source, defaults());
    assert!(
        !ui.tree
            .pseudo_state(ui.node("reed"))
            .contains(PseudoState::CHECKED)
    );
    ui.focus("reed", SeatId::PRIMARY);
    assert!(ui.dispatch(key(KeyCode::Enter)).consumed);
    ui.focus("amber", SeatId::PRIMARY);
    assert!(
        ui.dispatch(key(KeyCode::Arrow(NavDirection::Right)))
            .consumed
    );
    let selected = ui.node("alder");
    assert_eq!(ui.tree.focused(), Some(selected));
    let editor = ui.node("etch");
    let request = SemanticActionRequest::new(&ui.tree, editor, SemanticsActions::INCREMENT, None);
    let root = ui.root();
    assert!(
        ui.runtime
            .dispatch_semantic(&mut ui.tree, &mut ui.store, root, SeatId::PRIMARY, request)
            .is_some()
    );
    ui.flush();
    ui.layout();
    let toggle = ui.node("reed");
    let panel = ui.node("seal");
    let toggle = ui.tree.semantic_node(toggle).unwrap();
    assert_eq!(toggle.role, SemanticsRole::Button);
    assert_eq!(toggle.pressed, Some(true));
    assert!(toggle.flags.contains(SemanticsFlags::CHECKED));
    let tab = ui.tree.semantic_node(selected).unwrap();
    assert_eq!(tab.role, SemanticsRole::Tab);
    assert!(tab.flags.contains(SemanticsFlags::SELECTED));
    assert_eq!(tab.controls.as_slice(), &[panel]);
    assert_eq!(
        ui.tree.semantic_node(panel).unwrap().role,
        SemanticsRole::TabPanel
    );
    assert!(!ui.tree.eligibility(ui.node("inkwell")).is_painted());
    let editor = ui.tree.semantic_node(editor).unwrap();
    assert_eq!(editor.role, SemanticsRole::SpinButton);
    let numeric = editor.numeric.unwrap();
    assert_eq!(
        (numeric.value, numeric.min, numeric.max, numeric.step),
        (12.0, 0.0, 100.0, 2.0)
    );
    assert_eq!(ui.tree.focused(), Some(selected));
}

#[test]
fn overlay_retirement_preserves_intent_and_only_an_accepted_attempt_dismisses() {
    let mut ui = Harness::new(&skin(LOCAL), defaults());
    let root = ui.root();
    let overlay = ui.node("ornament");
    ui.tree
        .open_layer(
            root,
            Layer::new(overlay, LayerKind::Modal).with(|layer| layer.dismiss_on_escape = true),
        )
        .unwrap();
    let mut state = OverlayOpenState::default();
    state.set_requested_open(true);
    state.set_presented(true);
    let _ = ui.dispatch(key(KeyCode::Escape));
    let attempt = ui.tree.drain_dismiss_attempts().next().unwrap();
    assert!(state.resolve_dismissal(&mut ui.tree, attempt, false));
    assert!(state.requested_open && state.presented);
    state.retire();
    assert!(state.requested_open && !state.presented);
    assert!(ui.tree.drain_dismiss_attempts().next().is_none());
    state.set_presented(true);
    let _ = ui.dispatch(key(KeyCode::Escape));
    let attempt = ui.tree.drain_dismiss_attempts().next().unwrap();
    assert!(state.resolve_dismissal(&mut ui.tree, attempt, true));
    assert!(!state.requested_open && !state.presented);
}

#[test]
fn attach_consumes_the_baseline_before_immediate_unmount() {
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mut runtime = BaseRuntime::default();
    let mut mount = parse_blueprint(&skin(TWO_WAY))
        .unwrap()
        .compile(CONTROL_TAGS)
        .unwrap()
        .mount(
            &mut tree,
            &mut store,
            "PaperMachine",
            MountOptions {
                track_changes: true,
                ..Default::default()
            },
        )
        .unwrap();
    runtime.attach(&mut tree, &mut store, &mount).unwrap();
    let node = |key| {
        mount
            .live_nodes()
            .find(|&node| tree.key(node) == Some(key))
            .unwrap()
    };
    let folios = node("folios");
    let tab = node("alder");
    let control = runtime.control(folios).unwrap();
    assert_eq!(runtime.part_owner(tab).unwrap().control, control);
    let edit = runtime
        .handle(
            &mut tree,
            &mut store,
            mount.root(),
            ControlInput {
                target: tab,
                seat: SeatId::PRIMARY,
                source: ChangeSource::Keyboard,
                event: ControlEvent::Commit(UiValue::from("wax")),
            },
        )
        .unwrap();
    let _ = runtime.take_delta();
    runtime.unmount(&mut tree, &mut store, &mut mount);
    assert!(runtime.control(folios).is_none());
    assert!(runtime.state(control).is_none());
    assert!(runtime.part_owner(tab).is_none());
    assert_eq!(runtime.take_delta().cancelled, [edit]);
    assert!(!runtime.acknowledge_write(
        &mut tree,
        &mut store,
        edit,
        WriteOutcome::Accepted {
            canonical: UiValue::from("wax"),
            revision: 1
        }
    ));
}

#[test]
fn detaching_the_number_handle_cancels_the_scrub_before_pointer_up() {
    let source = skin(TWO_WAY);
    for detach_part in [true, false] {
        let mut ui = Harness::new(&source, defaults());
        let handle = ui.node("rail");
        let bounds = ui.tree.bounds(handle).unwrap();
        let point = [bounds.x + 3.0, bounds.y + 3.0];
        assert!(
            ui.dispatch(InputEvent::PointerDown {
                id: PointerId::Mouse,
                point,
                button: PointerButton::Primary
            })
            .consumed
        );
        assert!(ui.state("caliper").edit_key().is_none());
        let distance = ui.tree.gesture_slop(PointerId::Mouse) + 1.0;
        let point = [point[0] + distance, point[1]];
        ui.dispatch(InputEvent::PointerMove {
            id: PointerId::Mouse,
            point,
            delta: [distance, 0.0],
        });
        let edit = ui.state("caliper").edit_key().unwrap();
        assert_eq!(
            ui.tree.pointer_capture(PointerId::Mouse).unwrap().target,
            handle
        );
        assert_eq!(ui.text(), "20");
        if detach_part {
            ui.reload(&source.replace("@part(handle)", "@part(grip)"))
                .unwrap();
            assert!(ui.runtime.part_owner(handle).is_none());
            assert!(ui.state("caliper").edit_key().is_none());
        } else {
            assert!(ui.tree.release_pointer_capture(PointerId::Mouse, handle));
        }
        assert!(ui.tree.pointer_capture(PointerId::Mouse).is_none());
        ui.dispatch(InputEvent::PointerUp {
            id: PointerId::Mouse,
            point,
            button: PointerButton::Primary,
        });
        assert!(ui.state("caliper").edit_key().is_none());
        assert_eq!(ui.runtime.take_delta().cancelled, [edit]);
        assert_eq!(ui.text(), "10");
        let phases: Vec<_> = ui
            .store
            .publish_frame(&mut ui.tree, [])
            .unwrap()
            .into_actions()
            .filter_map(|action| match action {
                UiAction::SetPath { phase, tx, .. } if tx.0 == edit.tx => Some(phase),
                _ => None,
            })
            .collect();
        assert_eq!(phases, [EditPhase::Cancel]);
    }
}

#[test]
fn reload_rejects_a_controller_root_projecting_as_an_outer_part() {
    let source = skin(LOCAL);
    let mut ui = Harness::new(&source, defaults());
    let tab = ui.node("alder");
    let owner = ui.runtime.part_owner(tab).unwrap();
    let _ = ui.runtime.take_delta();
    let candidate = source
        .replace("box &alder @part(tab)", "toggle &alder @part(tab)")
        .replace(
            "text {\n                        value: \"Wax\"",
            "text @part(trigger) {\n                        value: \"Wax\"",
        );
    let error = ui
        .reload(&candidate)
        .unwrap_err()
        .control_attachment()
        .unwrap();
    assert_eq!((error.tag, error.part), ("tabs", "tab"));
    assert_eq!(
        error.kind,
        ControlAttachErrorKind::ProjectionConflict {
            controller: "toggle"
        }
    );
    assert_eq!(ui.node("alder"), tab);
    assert_eq!(ui.runtime.part_owner(tab), Some(owner));
    assert!(ui.runtime.control(tab).is_none());
    assert_eq!(ui.tree.semantic_node(tab).unwrap().role, SemanticsRole::Tab);
    assert!(ui.runtime.take_delta().parts.is_empty());
}

#[test]
fn a_hidden_tab_panel_tracks_renamed_item_keys() {
    let mut ui = Harness::new(&skin(LOCAL), defaults());
    ui.set("second_key", UiValue::from("wax"));
    ui.reload(&skin(LOCAL).replace("item-key: \"wax\"", "item-key: second_key"))
        .unwrap();
    let panel = ui.node("seal");
    assert!(!ui.tree.eligibility(panel).is_painted());
    ui.set("second_key", UiValue::from("linen"));
    ui.flush();
    assert_eq!(
        ui.mount.active_prop(&ui.store, panel, "item-key"),
        Some(UiValue::from("linen"))
    );
    assert!(
        ui.input(
            "alder",
            ChangeSource::Keyboard,
            SeatId::PRIMARY,
            ControlEvent::Activate
        )
        .is_some()
    );
    assert_eq!(ui.state("folios").accepted_value(), &UiValue::from("linen"));
    assert!(ui.tree.eligibility(panel).is_painted());
}

#[test]
fn managed_nonmodal_dismissal_keeps_layers_and_focus_until_accepted() {
    for kind in [
        LayerKind::Popover,
        LayerKind::Menu,
        LayerKind::HoverCard,
        LayerKind::Tooltip,
    ] {
        let mut tree = UiTree::new();
        let sized = |width, height, focus_mode| {
            NodeStyle::default().with(|style| {
                style.width = Length::Px(width);
                style.height = Length::Px(height);
                style.focus_mode = focus_mode;
            })
        };
        let root = tree.spawn(NodeKind::Box, sized(280.0, 220.0, FocusMode::None));
        let anchor = tree
            .spawn_child(root, NodeKind::Box, sized(50.0, 35.0, FocusMode::All))
            .unwrap();
        let overlay = tree.spawn(NodeKind::Box, sized(100.0, 40.0, FocusMode::None));
        let focused = tree
            .spawn_child(overlay, NodeKind::Box, sized(60.0, 25.0, FocusMode::All))
            .unwrap();
        let viewport = ViewportMetrics::new([280.0, 220.0]);
        tree.layout(LayoutPass::new(viewport));
        assert!(tree.set_focus_for_seat(root, SeatId::PRIMARY, anchor));
        let mut state = OverlayOpenState::default();
        state.set_requested_open(true);
        let layer = Layer::new(overlay, kind).with(|layer| {
            layer.anchor = Some(anchor);
            layer.placement_target = Some(PlacementTarget::Anchor(anchor));
            layer.hide_when_detached = true;
            layer.dismiss_on_escape = true;
            layer.dismiss_on_backdrop = true;
            layer.click_through_dismiss = true;
            layer.initial_focus = Some(focused);
        });
        state.present(&mut tree, root, layer).unwrap();
        tree.layout(LayoutPass::new(viewport));
        assert!(tree.layers().contains(overlay), "{kind:?}");
        let before = tree.focused();
        assert_eq!(
            before,
            Some(if kind == LayerKind::Tooltip {
                anchor
            } else {
                focused
            }),
            "{kind:?}"
        );
        assert!(
            tree.dispatch(root, key(KeyCode::Escape), Default::default())
                .consumed,
            "{kind:?}"
        );
        let attempt = tree.drain_dismiss_attempts().next().unwrap();
        assert_eq!(
            (attempt.root, attempt.reason),
            (overlay, DismissReason::Escape)
        );
        assert!(state.resolve_dismissal(&mut tree, attempt, false));
        assert!(state.requested_open && state.presented && tree.layers().contains(overlay));
        assert_eq!(tree.focused(), before);
        let point = [270.0, 210.0];
        assert!(
            tree.dispatch(
                root,
                InputEvent::PointerDown {
                    id: PointerId::Mouse,
                    point,
                    button: PointerButton::Primary
                },
                Default::default()
            )
            .consumed
        );
        assert!(tree.drain_dismiss_attempts().next().is_none());
        let _ = tree.dispatch(
            root,
            InputEvent::PointerUp {
                id: PointerId::Mouse,
                point,
                button: PointerButton::Primary,
            },
            Default::default(),
        );
        let attempt = tree.drain_dismiss_attempts().next().unwrap();
        assert_eq!(
            (attempt.root, attempt.reason),
            (overlay, DismissReason::PointerDownOutside)
        );
        assert!(tree.layers().contains(overlay));
        assert_eq!(tree.focused(), before);
        assert!(state.resolve_dismissal(&mut tree, attempt, true));
        assert!(!state.requested_open && !state.presented && !tree.layers().contains(overlay));
        assert_eq!(tree.focused(), Some(anchor));

        state.set_requested_open(true);
        state.present(&mut tree, root, layer).unwrap();
        assert!(tree.remove_subtree(anchor));
        tree.layout(LayoutPass::new(viewport));
        assert!(!tree.layers().contains(overlay));
        assert!(tree.drain_dismiss_attempts().next().is_none());
        state.retire();
        assert!(state.requested_open && !state.presented);
    }
}

#[test]
fn flushing_a_removed_root_retires_controls_before_broadcasting_the_final_delta() {
    let mut ui = Harness::new(&skin(TWO_WAY), defaults());
    let number = ui.node("caliper");
    let editor = ui.node("etch");
    let control = ui.control("caliper");
    let _ = ui.mount.take_delta(&mut ui.store);
    assert!(ui.tree.remove_subtree(ui.root()));
    let mut delivered = Vec::new();
    ui.runtime
        .flush_with_mount_deltas(
            &mut ui.tree,
            &mut ui.store,
            &mut ui.mount,
            |_, _, _, delta| {
                delivered.extend_from_slice(&delta.removed);
            },
        )
        .unwrap();
    assert!(delivered.contains(&number) && delivered.contains(&editor));
    assert!(ui.runtime.control(number).is_none());
    assert!(ui.runtime.state(control).is_none());
    assert!(ui.runtime.part_owner(editor).is_none());
    ui.flush();
}

#[test]
fn drag_number_formats_units_and_steps_through_pointer_keyboard_and_scrub() {
    let source = skin(LOCAL)
        .replace("default-value: 10", "default-value: 10.0")
        .replace("min: 0\n            max: 100\n            step: 2", "min: 0\n            max: 100\n            step: 2\n            precision: 2\n            unit: \"mm\"\n            hide-scrub-cursor: true")
        .replace("box &rail @part(handle)", "button &less @part(decrease) { key: \"less\"; width: 24px; height: 30px }\n                button &more @part(increase) { key: \"more\"; width: 24px; height: 30px }\n                box &rail @part(handle)");
    let mut ui = Harness::new(&source, defaults());
    assert_eq!(ui.text(), "10.00 mm");
    let center = |ui: &Harness, key| {
        let rect = ui.tree.bounds(ui.node(key)).unwrap();
        [rect.x + rect.width / 2.0, rect.y + rect.height / 2.0]
    };
    let id = PointerId::Mouse;
    let button = PointerButton::Primary;
    let point = center(&ui, "more");
    ui.dispatch(InputEvent::PointerDown { id, button, point });
    ui.dispatch(InputEvent::PointerUp { id, button, point });
    assert_eq!(ui.text(), "12.00 mm");

    ui.focus("less", SeatId::PRIMARY);
    ui.dispatch(key(KeyCode::Enter));
    assert_eq!(ui.text(), "10.00 mm");
    ui.focus("etch", SeatId::PRIMARY);
    ui.dispatch(key(KeyCode::Arrow(NavDirection::Down)));
    assert_eq!(ui.text(), "8.00 mm");
    ui.type_number("1.234 + 2 mm");
    ui.dispatch(key(KeyCode::Enter));
    assert_eq!(ui.text(), "3.23 mm");
    assert_eq!(ui.state("caliper").accepted_value(), &UiValue::F64(3.234));

    ui.layout();
    let point = center(&ui, "rail");
    ui.dispatch(InputEvent::PointerDown { id, button, point });
    assert!(!ui.tree.pointer_lock_hides_cursor(id));
    let distance = ui.tree.gesture_slop(id) + 1.0;
    ui.dispatch(InputEvent::PointerMove {
        id,
        point: [point[0] + distance, point[1]],
        delta: [distance, 0.0],
    });
    assert!(ui.tree.pointer_lock_hides_cursor(id));
    ui.dispatch(InputEvent::PointerCancel { id });
    assert!(!ui.tree.pointer_lock_hides_cursor(id));
}
