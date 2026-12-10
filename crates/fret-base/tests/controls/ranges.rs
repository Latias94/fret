use std::time::Duration;

use fret_base::{
    BaseRuntime, CONTROL_TAGS, ControlAttachErrorKind, ControlState, PartId, WriteOutcome,
    WriteRejection,
};
use fret_core::{
    ActiveInputDevice, CursorIcon, EditMode, EditPhase, InputDeviceId, InputEvent,
    InputRoutingVerdict, KeyCode, Modifiers, NavDirection, NodeId, PhysicalSequenceId,
    PointerButton, PointerId, PseudoState, ScrollPhase, ScrollSample, ScrollSourceId, SeatId,
    Transform2d, UiAction, UiTree,
    input::{CaptureIntercept, CaptureRule, InputOrigin, PointerPhase, PointerSequenceKey},
    layout::{LayoutPass, Length, ViewportMetrics},
    semantics::{Orientation, SemanticActionRequest, SemanticsActions, SemanticsRole},
    text::TextLayoutCache,
};
use fret_data::{
    DataStore, UiValue, parse_blueprint,
    patch::{MountOptions, MountedBlueprint},
};

const SLIDER: &str = r#"
@fret(1)

template Orrery {
    box &case {
        key: "case"
        width: 320px
        height: 110px
        slider &beam {
            key: "beam"
            class: "calibrated"
            value <=> channels
            min: 0
            max: 100
            step: 5
            collision: "@COLLISION@"
            min-steps-between-values: 2
            width: 300px
            height: 40px
            box &bracket {
                width: 300px
                height: 40px
                box &groove @part(track) {
                    key: "groove"
                    width: 300px
                    height: 24px
                    box &band @part(fill) {
                        key: "band"
                        pointer-filter: "ignore-tree"
                    }
                    box @part(thumb) {
                        id: "peg-a"
                        width: 12px
                        height: 18px
                        aria-label: "First collar"
                    }
                    box @part(thumb) {
                        id: "peg-b"
                        width: 12px
                        height: 18px
                        aria-label: "Second collar"
                    }
                    box @part(thumb) {
                        id: "peg-c"
                        width: 12px
                        height: 18px
                        aria-label: "Third collar"
                    }
                }
            }
        }
    }
}
"#;

const SPLIT: &str = r#"
@fret(1)

template Orrery {
    box &case {
        key: "case"
        width: 320px
        height: 110px
        split_pane &hinge {
            key: "hinge"
            default-value: 0.5
            reset-ratio: 0.6
            min-first: 90
            min-second: 60
            max-second: 210
            width: 310px
            height: 90px
            box @part(first) {
                id: "bay-west"
                box {
                    id: "wheel-set"
                    width: 70px
                    height: 22px
                }
            }
            box &spindle @part(handle) {
                key: "spindle"
                class: "divider"
                width: 10px
                aria-label: "Resize bays"
            }
            box @part(second) {
                id: "bay-east"
                box &drive {
                    width: 36px
                    height: 16px
                }
            }
        }
    }
}
"#;

const SCROLL: &str = r#"
@fret(1)

template Orrery {
    box &case {
        key: "case"
        width: 320px
        height: 220px
        flex-direction: "column"
        scroll_area &porthole {
            key: "porthole"
            width: 280px
            height: 140px
            min-thumb-length: 20
            scroll_view &shelf @part(viewport) {
                key: "shelf"
                scroll-axis: "both"
                width: 280px
                height: 140px
                box &chart {
                    key: "chart"
                    width: 560px
                    height: 420px
                    flex-shrink: 0
                }
            }
            box &longitude @part(horizontal-track) {
                height: 12px
                box @part(horizontal-thumb) {
                    id: "longitude-grip"
                    height: 8px
                    aria-label: "Longitude"
                }
            }
            box &latitude @part(vertical-track) {
                key: "latitude"
                width: 12px
                box @part(vertical-thumb) {
                    id: "latitude-grip"
                    width: 8px
                    aria-label: "Latitude"
                }
            }
        }
        scroll_bar &strip {
            key: "strip"
            default-value: 40
            content-size: 500
            viewport-size: 100
            orientation: "horizontal"
            width: 250px
            height: 24px
            box &rail @part(track) {
                key: "rail"
                width: 250px
                height: 16px
                box &carriage @part(thumb) {
                    key: "carriage"
                    height: 12px
                    aria-label: "Virtual offset"
                }
            }
        }
    }
}
"#;

const NUMBER: &str = r#"
@fret(1)

action inspect_scale() = "inspect_scale"
template Orrery {
    scroll_view &case {
        test-id: "case"
        scroll-axis: "vertical"
        width: 320px
        height: 180px
        box &panel {
            flex-direction: "column"
            height: 480px
            width: 300px
            flex-shrink: 0
            drag_number &caliper {
                test-id: "caliper"
                @VALUE@
                @LIMITS@
                drag-speed: 1
                step: 2
                snap-step: 5
                width: 280px
                height: 44px
                box &bracket {
                    width: 280px
                    height: 44px
                    text_input &dial @part(input) {
                        test-id: "dial"
                        class: "inscription"
                        width: 100px
                        height: 40px
                        aria-label: "Caliper reading"
                    }
                    box &knurl @part(handle) {
                        test-id: "knurl"
                        width: 72px
                        height: 40px
                        on context_menu => emit inspect_scale()
                    }
                }
            }
        }
    }
}
"#;

const BOUNDS: &str = "min: 0; max: 300; soft-min: 10; soft-max: 80";

struct Surface {
    tree: UiTree,
    store: DataStore,
    runtime: BaseRuntime,
    mount: MountedBlueprint,
    text: TextLayoutCache,
}

impl Surface {
    fn new(source: &str, paths: &[(&str, UiValue)]) -> Self {
        let mut store = DataStore::new();
        for (name, value) in paths {
            let path = store.path(name);
            let _ = store.set(path, value.clone());
        }
        let (runtime, tree, store, mount) = crate::common::mount(source, "Orrery", store);
        let mut surface = Self {
            tree,
            store,
            runtime,
            mount,
            text: TextLayoutCache::new(),
        };
        surface.layout();
        surface
    }

    fn layout(&mut self) {
        self.tree.layout(
            LayoutPass::new(ViewportMetrics::new([320.0, 220.0])).with_text(&mut self.text, 1.0),
        );
        self.runtime.sync_range_layout(&mut self.tree);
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

    fn state(&self, key: &str) -> &ControlState {
        self.runtime
            .state(self.runtime.control(self.node(key)).unwrap())
            .unwrap()
    }

    fn focus(&mut self, key: &str) {
        let node = self.node(key);
        assert!(
            self.tree
                .set_focus_for_seat(self.mount.root(), SeatId::PRIMARY, node)
        );
    }

    fn dispatch(&mut self, event: InputEvent) -> bool {
        self.runtime
            .dispatch(
                &mut self.tree,
                &mut self.store,
                self.mount.root(),
                event,
                Default::default(),
            )
            .consumed
    }

    fn pointer(&mut self, button: PointerButton, point: [f32; 2], down: bool) -> bool {
        let id = PointerId::Mouse;
        self.dispatch(if down {
            InputEvent::PointerDown { id, point, button }
        } else {
            InputEvent::PointerUp { id, point, button }
        })
    }

    fn motion(&mut self, from: [f32; 2], to: [f32; 2]) -> bool {
        self.dispatch(InputEvent::PointerMove {
            id: PointerId::Mouse,
            point: to,
            delta: [to[0] - from[0], to[1] - from[1]],
        })
    }

    fn key(&mut self, key: KeyCode, modifiers: Modifiers) -> bool {
        self.dispatch(crate::common::modified_key_down(key, modifiers))
    }

    fn center(&self, key: &str) -> [f32; 2] {
        crate::common::center(&self.tree, self.node(key))
    }

    fn type_number(&mut self, input: &str) {
        self.focus("dial");
        let editor = self.node("dial");
        if !self.tree.is_text_editing(editor) {
            self.tree.set_text_editing(editor, true);
        }
        let len = self
            .tree
            .text_edit(editor)
            .unwrap()
            .draft()
            .encode_utf16()
            .count();
        let _ = self.tree.set_text_selection_utf16(editor, [0, len]);
        assert!(
            self.dispatch(InputEvent::TextCommit(input.into())),
            "{input}"
        );
    }

    fn actions(&mut self) -> Vec<UiAction> {
        self.store
            .publish_frame(&mut self.tree, [])
            .unwrap()
            .into_actions()
            .collect::<Vec<_>>()
    }

    fn semantic(&mut self, key: &str, action: SemanticsActions, value: Option<f64>) -> bool {
        let target = self.node(key);
        let request = SemanticActionRequest::new(&self.tree, target, action, value);
        self.runtime
            .dispatch_semantic(
                &mut self.tree,
                &mut self.store,
                self.mount.root(),
                SeatId::PRIMARY,
                request,
            )
            .is_some()
    }
}

fn values(numbers: &[f64]) -> UiValue {
    UiValue::List(numbers.iter().copied().map(UiValue::F64).collect())
}

fn near(actual: f64, expected: f64) {
    assert!(
        (actual - expected).abs() < 1.0e-5,
        "expected {expected}, got {actual}"
    );
}

#[test]
fn slider_projects_the_canonical_receipt_before_store_readback() {
    let mut ui = Surface::new(
        &SLIDER.replace("@COLLISION@", "none"),
        &[("channels", values(&[20.0, 50.0, 80.0]))],
    );
    assert!(ui.semantic("peg-a", SemanticsActions::SET_VALUE, Some(30.0)));
    let edit = ui.state("beam").edit_key().unwrap();
    assert_eq!(
        ui.state("beam").displayed_value(),
        &values(&[30.0, 50.0, 80.0])
    );
    let canonical = values(&[25.0, 50.0, 80.0]);
    assert!(ui.runtime.acknowledge_write(
        &mut ui.tree,
        &mut ui.store,
        edit,
        WriteOutcome::Accepted {
            canonical: canonical.clone(),
            revision: 7
        },
    ));
    ui.runtime.tick(&mut ui.tree, 1);
    ui.runtime
        .flush(&mut ui.tree, &mut ui.store, &mut ui.mount)
        .unwrap();
    assert_eq!(ui.state("beam").displayed_value(), &canonical);
    assert_eq!(
        ui.tree
            .semantic_node(ui.node("peg-a"))
            .unwrap()
            .numeric
            .unwrap()
            .value,
        25.0
    );
    let _ = ui.runtime.take_delta();
    let channels = ui.store.path("channels");
    assert!(ui.store.set(channels, canonical));
    ui.runtime
        .flush(&mut ui.tree, &mut ui.store, &mut ui.mount)
        .unwrap();
    assert!(ui.runtime.take_delta().ports.is_empty());
    assert_eq!(ui.state("beam").revision(), 7);
}

#[test]
fn slider_collision_modes_keep_the_gap_and_one_host_transaction() {
    for (mode, expected, active) in [
        ("none", [40.0, 50.0, 80.0], "peg-a"),
        ("push", [65.0, 75.0, 85.0], "peg-a"),
        ("swap", [50.0, 65.0, 80.0], "peg-b"),
    ] {
        let initial = values(&[20.0, 50.0, 80.0]);
        let mut ui = Surface::new(
            &SLIDER.replace("@COLLISION@", mode),
            &[("channels", initial.clone())],
        );
        let first = ui
            .tree
            .semantic_node(ui.node("peg-a"))
            .unwrap()
            .numeric
            .unwrap();
        assert_eq!(
            first.max,
            match mode {
                "none" => 40.0,
                "push" => 80.0,
                _ => 100.0,
            }
        );
        let from = ui.center("peg-a");
        let rail = ui.tree.bounds(ui.node("groove")).unwrap();
        let to = [rail.x + 6.0 + (rail.width - 12.0) * 0.65, from[1]];
        assert!(ui.pointer(PointerButton::Primary, from, true));
        let key = ui.state("beam").edit_key().unwrap();
        assert!(ui.motion(from, to));
        assert_eq!(
            ui.state("beam").draft_value(),
            Some(&values(&expected)),
            "{mode}"
        );
        assert_eq!(ui.state("beam").accepted_value(), &initial);
        assert_eq!(ui.tree.focused(), Some(ui.node("peg-a")));
        assert_eq!(
            ui.tree.pointer_capture(PointerId::Mouse).unwrap().target,
            ui.node(active)
        );
        assert!(ui.pointer(PointerButton::Primary, to, false));
        assert_eq!(ui.tree.focused(), Some(ui.node("peg-a")));
        let actions = ui.actions();
        assert!(
            matches!(actions.as_slice(), [
            UiAction::SetPath { phase: EditPhase::Begin, tx: begin, .. },
            UiAction::SetPath { phase: EditPhase::Live, tx: live, mode: EditMode::Absolute(preview), .. },
            UiAction::SetPath { phase: EditPhase::Commit, tx: commit, mode: EditMode::Absolute(value), .. },
        ] if begin.0 == key.tx && live == begin && commit == begin && preview == &values(&expected) && value == &values(&expected)),
            "{mode}: {actions:?}"
        );
        let canonical = values(&expected);
        assert!(
            ui.runtime.acknowledge_write(
                &mut ui.tree,
                &mut ui.store,
                key,
                WriteOutcome::Accepted {
                    canonical: canonical.clone(),
                    revision: 7,
                }
            ),
            "{mode}"
        );
        assert_eq!(ui.state("beam").accepted_value(), &canonical);
        assert_eq!(ui.tree.focused(), Some(ui.node(active)));
    }
}

#[test]
fn slider_stationary_release_revalidates_a_live_domain_change() {
    let source = SLIDER
        .replace("@COLLISION@", "none")
        .replace("max: 100", "max: limit");
    let mut ui = Surface::new(
        &source,
        &[
            ("channels", values(&[20.0, 50.0, 80.0])),
            ("limit", 100.0.into()),
        ],
    );
    let from = ui.center("peg-c");
    let rail = ui.tree.bounds(ui.node("groove")).unwrap();
    let to = [rail.x + 6.0 + (rail.width - 12.0) * 0.9, from[1]];
    assert!(ui.pointer(PointerButton::Primary, from, true));
    assert!(ui.motion(from, to));
    assert_eq!(
        ui.state("beam").draft_value(),
        Some(&values(&[20.0, 50.0, 90.0]))
    );

    let limit = ui.store.path("limit");
    assert!(ui.store.set(limit, 40.0.into()));
    ui.runtime
        .flush(&mut ui.tree, &mut ui.store, &mut ui.mount)
        .unwrap();
    ui.layout();
    assert!(ui.pointer(PointerButton::Primary, to, false));
    assert!(ui.actions().into_iter().any(|action| matches!(action,
        UiAction::SetPath { phase: EditPhase::Commit, mode: EditMode::Absolute(value), .. }
            if value == values(&[20.0, 30.0, 40.0])
    )));
}

#[test]
fn slider_swap_holds_capture_at_a_repeated_snapped_boundary() {
    let source = SLIDER.replace("@COLLISION@", "swap");
    let mut ui = Surface::new(&source, &[("channels", values(&[20.0, 80.0, 100.0]))]);
    let mut from = ui.center("peg-a");
    let rail = ui.tree.bounds(ui.node("groove")).unwrap();
    assert!(ui.pointer(PointerButton::Primary, from, true));
    for (fraction, active, expected) in [
        (0.81, "peg-b", [80.0, 90.0, 100.0]),
        (0.82, "peg-b", [80.0, 90.0, 100.0]),
        (0.822, "peg-b", [80.0, 90.0, 100.0]),
        (0.75, "peg-a", [70.0, 80.0, 100.0]),
    ] {
        let to = [rail.x + 6.0 + (rail.width - 12.0) * fraction, from[1]];
        assert!(ui.motion(from, to));
        assert_eq!(ui.state("beam").draft_value(), Some(&values(&expected)));
        assert_eq!(
            ui.tree.pointer_capture(PointerId::Mouse).unwrap().target,
            ui.node(active)
        );
        from = to;
    }
    assert!(ui.pointer(PointerButton::Primary, from, false));
}

#[test]
fn slider_semantic_steps_and_set_value_reach_published_off_grid_limits() {
    let source = SLIDER
        .replace("@COLLISION@", "none")
        .replace("min-steps-between-values: 2", "min-steps-between-values: 0");
    for (thumb, action, value, initial, expected) in [
        (
            "peg-a",
            SemanticsActions::INCREMENT,
            None,
            [5.0, 7.0, 100.0],
            [7.0, 7.0, 100.0],
        ),
        (
            "peg-a",
            SemanticsActions::SET_VALUE,
            Some(7.0),
            [5.0, 7.0, 100.0],
            [7.0, 7.0, 100.0],
        ),
        (
            "peg-c",
            SemanticsActions::DECREMENT,
            None,
            [0.0, 83.0, 85.0],
            [0.0, 83.0, 83.0],
        ),
        (
            "peg-c",
            SemanticsActions::SET_VALUE,
            Some(83.0),
            [0.0, 83.0, 85.0],
            [0.0, 83.0, 83.0],
        ),
    ] {
        let mut ui = Surface::new(&source, &[("channels", values(&initial))]);
        assert!(ui.semantic(thumb, action, value));
        assert_eq!(ui.state("beam").displayed_value(), &values(&expected));
    }
}

#[test]
fn semantic_slider_swap_requires_an_editable_destination_and_focus_waits_for_apply() {
    let initial = values(&[20.0, 50.0, 80.0]);
    let swapped = values(&[50.0, 65.0, 80.0]);
    let mut ui = Surface::new(
        &SLIDER.replace("@COLLISION@", "swap"),
        &[("channels", initial.clone())],
    );
    ui.focus("peg-a");
    let first = ui.node("peg-a");
    let second = ui.node("peg-b");

    ui.tree
        .set_pseudo_state(second, PseudoState::READ_ONLY, true);
    assert!(!ui.semantic("peg-a", SemanticsActions::SET_VALUE, Some(65.0)));
    assert!(ui.actions().is_empty());
    assert_eq!(ui.tree.focused(), Some(first));
    ui.tree
        .set_pseudo_state(second, PseudoState::READ_ONLY, false);

    assert!(ui.semantic("peg-a", SemanticsActions::SET_VALUE, Some(65.0)));
    let rejected = ui.state("beam").edit_key().unwrap();
    let actions = ui.actions();
    let commits: Vec<_> = actions
        .iter()
        .filter(|action| {
            matches!(
                action,
                UiAction::SetPath {
                    phase: EditPhase::Commit,
                    ..
                }
            )
        })
        .collect();
    assert!(
        matches!(commits.as_slice(), [UiAction::SetPath {
        mode: EditMode::Absolute(value), tx, ..
    }] if value == &swapped && tx.0 == rejected.tx),
        "{actions:?}"
    );
    assert_eq!(ui.tree.focused(), Some(first));
    assert!(ui.runtime.acknowledge_write(
        &mut ui.tree,
        &mut ui.store,
        rejected,
        WriteOutcome::Rejected(WriteRejection {
            code: "denied".into(),
            message: "The collars are locked".into(),
        }),
    ));
    assert_eq!(ui.state("beam").draft_value(), Some(&swapped));
    assert_eq!(ui.tree.focused(), Some(first));

    ui.layout();
    let start = ui.center("peg-a");
    let travel =
        ui.tree.bounds(ui.node("groove")).unwrap().width - ui.tree.bounds(first).unwrap().width;
    let end = [start[0] + 0.45 * travel, start[1]];
    assert!(ui.pointer(PointerButton::Primary, start, true));
    let applied = ui.state("beam").edit_key().unwrap();
    assert_ne!(applied, rejected);
    assert_eq!(ui.state("beam").draft_value(), Some(&initial));
    assert!(ui.motion(start, end));
    assert!(ui.pointer(PointerButton::Primary, end, false));
    assert_eq!(ui.state("beam").draft_value(), Some(&swapped));
    assert_eq!(ui.tree.focused(), Some(first));
    assert!(ui.runtime.acknowledge_write(
        &mut ui.tree,
        &mut ui.store,
        applied,
        WriteOutcome::Accepted {
            canonical: swapped,
            revision: 7,
        },
    ));
    assert_eq!(ui.tree.focused(), Some(second));
}

#[test]
fn slider_keyboard_semantics_and_cancel_share_the_authored_thumbs() {
    let source = SLIDER
        .replace("@COLLISION@", "push")
        .replace("value <=> channels", "");
    let mut ui = Surface::new(&source, &[]);
    assert_eq!(
        ui.state("beam").accepted_value(),
        &values(&[0.0, 50.0, 100.0])
    );
    for (thumb, value) in [("peg-a", 0.0), ("peg-b", 50.0), ("peg-c", 100.0)] {
        let node = ui.tree.semantic_node(ui.node(thumb)).unwrap();
        assert_eq!(node.role, SemanticsRole::Slider);
        assert_eq!(node.numeric.unwrap().value, value);
    }
    ui.focus("peg-b");
    assert!(ui.key(KeyCode::Arrow(NavDirection::Right), Modifiers::default()));
    assert!(ui.semantic("peg-b", SemanticsActions::INCREMENT, Some(60.0)));
    let accepted = values(&[0.0, 60.0, 100.0]);
    assert_eq!(ui.state("beam").accepted_value(), &accepted);
    let from = ui.center("peg-b");
    assert!(ui.pointer(PointerButton::Primary, from, true));
    assert!(ui.motion(from, [from[0] - 40.0, from[1]]));
    assert_ne!(ui.state("beam").draft_value(), Some(&accepted));
    assert!(ui.dispatch(InputEvent::PointerCancel {
        id: PointerId::Mouse
    }));
    assert_eq!(ui.state("beam").accepted_value(), &accepted);
    assert!(ui.state("beam").draft_value().is_none());

    let from = ui.center("peg-b");
    assert!(ui.pointer(PointerButton::Primary, from, true));
    let to = [from[0] + 40.0, from[1]];
    assert!(ui.motion(from, to));
    let thumb = ui.node("peg-b");
    assert!(ui.tree.release_pointer_capture(PointerId::Mouse, thumb));
    assert!(ui.pointer(PointerButton::Primary, to, false));
    assert_eq!(ui.state("beam").accepted_value(), &accepted);
    assert!(ui.state("beam").draft_value().is_none());
}

#[test]
fn slider_requires_an_authored_thumb() {
    let source = r#"@fret(1)
template Orrery { slider { box @part(track) } }"#;
    let error = parse_blueprint(source)
        .unwrap()
        .compile(CONTROL_TAGS)
        .unwrap_err();
    let error = error.control_attachment().unwrap();
    assert_eq!(error.part, "thumb");
    assert!(matches!(
        error.kind,
        ControlAttachErrorKind::Missing {
            minimum: 1,
            actual: 0
        }
    ));
}

#[test]
fn slider_decimal_steps_propose_the_exact_decimal_lattice_value() {
    for (min, start) in [("0", 0.2), ("-0.2", 0.2)] {
        let mut ui = Surface::new(
            &SLIDER
                .replace("@COLLISION@", "none")
                .replace("min: 0", &format!("min: {min}"))
                .replace("step: 5", "step: 0.1"),
            &[("channels", values(&[start, 1.0, 2.0]))],
        );
        ui.focus("peg-a");
        assert!(ui.key(KeyCode::Arrow(NavDirection::Right), Modifiers::default()));
        assert_eq!(
            ui.state("beam").displayed_value(),
            &values(&[0.3, 1.0, 2.0])
        );
    }
}

#[test]
fn slider_home_and_end_use_off_grid_sibling_limits_without_changing_the_sibling() {
    let source = SLIDER
        .replace("@COLLISION@", "none")
        .replace("max: 100", "max: 10")
        .replace("min-steps-between-values: 2", "min-steps-between-values: 0")
        .replace(
            r#"box @part(thumb) {
                        id: "peg-c"
                        width: 12px
                        height: 18px
                        aria-label: "Third collar"
                    }"#,
            "",
        );
    for (thumb, key, initial, expected) in [
        ("peg-a", KeyCode::End, [0.0, 7.0], [7.0, 7.0]),
        ("peg-b", KeyCode::Home, [3.0, 10.0], [3.0, 3.0]),
    ] {
        let mut ui = Surface::new(&source, &[("channels", values(&initial))]);
        ui.focus(thumb);
        assert!(ui.key(key, Modifiers::default()));
        assert_eq!(ui.state("beam").displayed_value(), &values(&expected));
        assert_eq!(ui.tree.focused(), Some(ui.node(thumb)));
    }
}

#[test]
fn slider_home_and_end_respect_push_and_swap_collision_modes() {
    let initial = values(&[20.0, 50.0, 80.0]);

    // Collision::Push: End on peg-a pushes peers to [80, 90, 100]; Home on peg-c pushes to [0, 10, 20].
    let mut push = Surface::new(
        &SLIDER.replace("@COLLISION@", "push"),
        &[("channels", initial.clone())],
    );
    push.focus("peg-a");
    assert!(push.key(KeyCode::End, Modifiers::default()));
    let push_end = values(&[80.0, 90.0, 100.0]);
    assert_eq!(push.state("beam").draft_value(), Some(&push_end));
    let key = push.state("beam").edit_key().unwrap();
    assert!(push.runtime.acknowledge_write(
        &mut push.tree,
        &mut push.store,
        key,
        WriteOutcome::Accepted {
            canonical: push_end,
            revision: 2,
        },
    ));
    assert_eq!(push.tree.focused(), Some(push.node("peg-a")));
    push.focus("peg-c");
    assert!(push.key(KeyCode::Home, Modifiers::default()));
    assert_eq!(
        push.state("beam").draft_value(),
        Some(&values(&[0.0, 10.0, 20.0]))
    );

    // Collision::Swap: End on peg-a jumps past peers to [50, 80, 100] and transfers focus to peg-c on settlement.
    let mut swap = Surface::new(
        &SLIDER.replace("@COLLISION@", "swap"),
        &[("channels", initial)],
    );
    swap.focus("peg-a");
    assert!(swap.key(KeyCode::End, Modifiers::default()));
    let swap_end = values(&[50.0, 80.0, 100.0]);
    assert_eq!(swap.state("beam").draft_value(), Some(&swap_end));
    assert_eq!(swap.tree.focused(), Some(swap.node("peg-a")));
    let key = swap.state("beam").edit_key().unwrap();
    assert!(swap.runtime.acknowledge_write(
        &mut swap.tree,
        &mut swap.store,
        key,
        WriteOutcome::Accepted {
            canonical: swap_end,
            revision: 3,
        },
    ));
    assert_eq!(swap.tree.focused(), Some(swap.node("peg-c")));
    assert!(swap.key(KeyCode::Home, Modifiers::default()));
    assert_eq!(
        swap.state("beam").draft_value(),
        Some(&values(&[0.0, 50.0, 80.0]))
    );
}

#[test]
fn slider_large_key_adjustments_advance_at_least_one_step() {
    for (value, upper) in [
        (UiValue::from(11.0), ""),
        (values(&[11.0, 70.0]), "box @part(thumb) { key: \"upper\" }"),
    ] {
        let source = format!(
            r#"@fret(1)
            extern level: Value
            template Orrery {{
                slider {{ key: "level"; value <=> level; min: 0; max: 100; step: 5; large-step: 1;
                    box @part(track) {{
                        box @part(thumb) {{ key: "lower" }}
                        {upper}
                    }}
                }}
            }}"#
        );
        for (key, shift, expected) in [
            (KeyCode::PageUp, false, 15.0),
            (KeyCode::PageDown, false, 5.0),
            (KeyCode::Arrow(NavDirection::Right), true, 15.0),
            (KeyCode::Arrow(NavDirection::Left), true, 5.0),
        ] {
            let mut ui = Surface::new(&source, &[("level", value.clone())]);
            ui.focus("lower");
            assert!(ui.key(
                key,
                Modifiers {
                    shift,
                    ..Default::default()
                }
            ));
            let expected = if upper.is_empty() {
                UiValue::from(expected)
            } else {
                values(&[expected, 70.0])
            };
            assert_eq!(ui.state("level").displayed_value(), &expected);
        }
    }
}

#[test]
fn slider_page_step_with_huge_finite_step_still_reaches_the_endpoint() {
    let source = SLIDER
        .replace("@COLLISION@", "none")
        .replace("max: 100", "max: 1e308")
        .replace("step: 5", "step: 1e308")
        .replace("min-steps-between-values: 2", "min-steps-between-values: 0");
    for (key, start, expected) in [
        (KeyCode::PageUp, 5e307, 1e308),
        (KeyCode::PageDown, 5e307, 0.0),
    ] {
        let mut ui = Surface::new(&source, &[("channels", values(&[start, 1e308, 1e308]))]);
        ui.focus("peg-a");
        assert!(ui.key(key, Modifiers::default()));
        assert_eq!(
            ui.state("beam").displayed_value(),
            &values(&[expected, 1e308, 1e308])
        );
    }
}

#[test]
fn split_pane_resizes_both_sides_and_publishes_the_constrained_range() {
    let mut ui = Surface::new(SPLIT, &[]);
    let divider = ui.node("spindle");
    let numeric = ui.tree.semantic_node(divider).unwrap();
    assert_eq!(numeric.role, SemanticsRole::Splitter);
    assert_eq!(numeric.orientation, Some(Orientation::Vertical));
    assert_eq!(numeric.controls, [ui.node("bay-west")]);
    let numeric = numeric.numeric.unwrap();
    near(numeric.min, 0.3);
    near(numeric.max, 0.8);
    near(
        f64::from(ui.tree.bounds(ui.node("bay-west")).unwrap().width),
        150.0,
    );
    let start = ui.center("spindle");
    let end = [start[0] + 120.0, start[1]];
    assert!(ui.pointer(PointerButton::Primary, start, true));
    assert!(ui.motion(start, end));
    assert!(ui.pointer(PointerButton::Primary, end, false));
    near(ui.state("hinge").accepted_value().as_f64().unwrap(), 0.8);
    ui.layout();
    near(
        f64::from(ui.tree.bounds(ui.node("bay-west")).unwrap().width),
        240.0,
    );
    near(
        f64::from(ui.tree.bounds(ui.node("bay-east")).unwrap().width),
        60.0,
    );
    assert!(ui.key(KeyCode::Home, Modifiers::default()));
    near(ui.state("hinge").accepted_value().as_f64().unwrap(), 0.3);
    assert!(ui.semantic("spindle", SemanticsActions::SET_VALUE, Some(0.65)));
    near(ui.state("hinge").accepted_value().as_f64().unwrap(), 0.65);
    ui.layout();
    let center = ui.center("spindle");
    assert!(ui.pointer(PointerButton::Primary, center, true));
    assert!(ui.pointer(PointerButton::Primary, center, false));
    near(ui.state("hinge").accepted_value().as_f64().unwrap(), 0.65);
    assert!(ui.pointer(PointerButton::Primary, center, true));
    let _ = ui.pointer(PointerButton::Primary, center, false);
    near(ui.state("hinge").accepted_value().as_f64().unwrap(), 0.6);
}

#[test]
fn split_pane_scales_infeasible_minima_to_the_space_after_the_handle_and_gaps() {
    let source = SPLIT
        .replace("min-first: 90", "min-first: 240")
        .replace("min-second: 60", "min-second: 160")
        .replace("max-second: 210", "max-second: 210\n            gap: 10px");
    let mut ui = Surface::new(&source, &[]);
    ui.layout();
    let split = ui.tree.bounds(ui.node("hinge")).unwrap();
    let first = ui.tree.bounds(ui.node("bay-west")).unwrap();
    let handle = ui.tree.bounds(ui.node("spindle")).unwrap();
    let second = ui.tree.bounds(ui.node("bay-east")).unwrap();
    near(f64::from(first.width), 168.0);
    near(f64::from(second.width), 112.0);
    near(f64::from(handle.x - (first.x + first.width)), 10.0);
    near(f64::from(second.x - (handle.x + handle.width)), 10.0);
    near(
        f64::from(second.x + second.width),
        f64::from(split.x + split.width),
    );
    let numeric = ui
        .tree
        .semantic_node(ui.node("spindle"))
        .unwrap()
        .numeric
        .unwrap();
    near(numeric.min, 0.6);
    assert_eq!(numeric.min, numeric.max);
}

#[test]
fn split_pane_handle_publishes_the_physical_resize_cursor() {
    for (source, cursor) in [
        (SPLIT.to_owned(), CursorIcon::EwResize),
        (
            SPLIT
                .replace("min-first: 90", "min-first: 20")
                .replace("min-second: 60", "min-second: 20")
                .replace(
                    "reset-ratio: 0.6",
                    "reset-ratio: 0.6\n            orientation: \"vertical\"",
                )
                .replace("width: 10px", "height: 10px"),
            CursorIcon::NsResize,
        ),
    ] {
        let mut ui = Surface::new(&source, &[]);
        ui.motion([0.0, 0.0], ui.center("spindle"));
        assert_eq!(ui.tree.cursor_icon(PointerId::Mouse), cursor);
    }
}

#[test]
fn scroll_area_uses_the_viewport_offset_for_wheel_drag_keys_and_semantics() {
    let mut ui = Surface::new(SCROLL, &[]);
    let viewport = ui.node("shelf");
    let area = ui.node("porthole");
    let horizontal = ui.node("longitude-grip");
    let vertical = ui.node("latitude-grip");
    let limit = ui.tree.scroll_limit(viewport);
    assert!(limit[0] > 0.0 && limit[1] > 0.0);
    let pinned = ui.tree.visual_bounds(ui.node("latitude")).unwrap();
    assert_eq!(ui.tree.state_attr(area, "data-overflow-start"), None);
    assert_eq!(ui.tree.state_attr(area, "data-overflow-end"), Some("true"));
    assert!(ui.dispatch(InputEvent::Wheel {
        id: PointerId::Mouse,
        point: [40.0, 45.0],
        delta: [20.0, 30.0],
        modifiers: Modifiers::default()
    }));
    assert_eq!(ui.tree.scroll_offset(viewport), [20.0, 30.0]);
    assert_eq!(
        ui.tree.state_attr(area, "data-overflow-start"),
        Some("true")
    );
    assert_eq!(ui.tree.visual_bounds(ui.node("latitude")), Some(pinned));
    let from = ui.center("latitude-grip");
    let to = [from[0], from[1] + pinned.height];
    assert!(ui.pointer(PointerButton::Primary, from, true));
    assert!(ui.motion(from, to));
    assert!(ui.pointer(PointerButton::Primary, to, false));
    assert_eq!(ui.tree.scroll_offset(viewport), [20.0, limit[1]]);
    let numeric = ui.tree.semantic_node(vertical).unwrap();
    assert_eq!(numeric.role, SemanticsRole::ScrollBar);
    assert_eq!(numeric.controls, [viewport]);
    near(numeric.numeric.unwrap().value, f64::from(limit[1]));
    assert_eq!(ui.tree.state_attr(vertical, "data-overflow-end"), None);
    ui.focus("longitude-grip");
    assert!(ui.key(KeyCode::End, Modifiers::default()));
    assert_eq!(ui.tree.scroll_offset(viewport), limit);
    assert_eq!(ui.tree.state_attr(area, "data-overflow-end"), None);
    assert!(ui.semantic("longitude-grip", SemanticsActions::SET_VALUE, Some(0.0)));
    assert_eq!(ui.tree.scroll_offset(viewport), [0.0, limit[1]]);
    assert_eq!(ui.tree.state_attr(horizontal, "data-overflow-start"), None);
    assert!(ui.actions().is_empty());
}

#[test]
fn scroll_area_overlay_visibility_preserves_native_scrolling_and_fades() {
    for visibility in ["always", "hover", "scrolling"] {
        let source = SCROLL.replace(
            "scroll_area &porthole {",
            &format!("scroll_area &porthole {{\n            visibility: \"{visibility}\""),
        );
        let mut ui = Surface::new(&source, &[]);
        let track = ui.node("latitude");
        assert_eq!(
            ui.tree.style(track).unwrap().opacity,
            f32::from(visibility == "always")
        );
        ui.motion([40.0, 175.0], [40.0, 45.0]);
        ui.layout();
        assert_eq!(
            ui.tree.style(track).unwrap().opacity,
            f32::from(visibility != "scrolling")
        );
        assert!(ui.dispatch(InputEvent::Wheel {
            id: PointerId::Mouse,
            point: [40.0, 45.0],
            delta: [0.0, 30.0],
            modifiers: Modifiers::default(),
        }));
        assert_eq!(ui.tree.style(track).unwrap().opacity, 1.0);
        ui.motion([40.0, 45.0], [40.0, 215.0]);
        ui.layout();
        ui.runtime
            .advance(&mut ui.tree, &mut ui.store, 1, Duration::from_millis(700));
        near(
            f64::from(ui.tree.style(track).unwrap().opacity),
            if visibility == "always" { 1.0 } else { 0.5 },
        );
        ui.runtime
            .advance(&mut ui.tree, &mut ui.store, 2, Duration::from_millis(100));
        assert_eq!(
            ui.tree.style(track).unwrap().opacity,
            f32::from(visibility == "always")
        );
    }
}

#[test]
fn scrolling_scroll_area_restores_opacity_on_track_or_thumb_hover_and_restarts_idle() {
    let source = SCROLL.replace(
        "min-thumb-length: 20",
        "min-thumb-length: 20\n            visibility: \"scrolling\"",
    );
    for hover_thumb in [false, true] {
        let mut ui = Surface::new(&source, &[]);
        let track = ui.node("latitude");
        let rail = ui.tree.visual_bounds(track).unwrap();
        let away = [40.0, 45.0];
        assert!(ui.dispatch(InputEvent::Wheel {
            id: PointerId::Mouse,
            point: away,
            delta: [0.0, 30.0],
            modifiers: Modifiers::default(),
        }));
        ui.runtime
            .advance(&mut ui.tree, &mut ui.store, 1, Duration::from_millis(700));
        assert_eq!(ui.tree.style(track).unwrap().opacity, 0.5);
        let hover = if hover_thumb {
            ui.center("latitude-grip")
        } else {
            [rail.x + rail.width * 0.5, rail.y + rail.height - 2.0]
        };
        assert_eq!(
            ui.tree.hit_test(ui.mount.root(), hover),
            Some(if hover_thumb {
                ui.node("latitude-grip")
            } else {
                track
            })
        );
        ui.motion(away, hover);
        assert_eq!(
            ui.tree.style(track).unwrap().opacity,
            1.0,
            "hover thumb: {hover_thumb}"
        );
        ui.layout();
        ui.tree.reconcile_active_pointer_hover();
        ui.runtime
            .advance(&mut ui.tree, &mut ui.store, 2, Duration::from_secs(2));
        assert_eq!(ui.tree.style(track).unwrap().opacity, 1.0);
        ui.motion(hover, away);
        ui.layout();
        ui.runtime
            .advance(&mut ui.tree, &mut ui.store, 3, Duration::from_millis(590));
        assert_eq!(ui.tree.style(track).unwrap().opacity, 1.0);
        ui.runtime
            .advance(&mut ui.tree, &mut ui.store, 4, Duration::from_millis(110));
        assert_eq!(ui.tree.style(track).unwrap().opacity, 0.5);
        ui.runtime
            .advance(&mut ui.tree, &mut ui.store, 5, Duration::from_millis(100));
        assert_eq!(ui.tree.style(track).unwrap().opacity, 0.0);
    }
}

#[test]
fn scroll_area_reserves_the_rtl_left_corner_for_the_vertical_bar() {
    for (direction, rtl) in [("ltr", false), ("rtl", true)] {
        let source = SCROLL
            .replace(
                "min-thumb-length: 20",
                &format!("min-thumb-length: 20\n            direction: \"{direction}\""),
            )
            .replace(
                "box &longitude @part(horizontal-track) {",
                "box &longitude @part(horizontal-track) {\n               key: \"longitude\"",
            );
        let ui = Surface::new(&source, &[]);
        let viewport = ui.tree.visual_bounds(ui.node("shelf")).unwrap();
        let vertical = ui.tree.visual_bounds(ui.node("latitude")).unwrap();
        let horizontal = ui.tree.visual_bounds(ui.node("longitude")).unwrap();
        assert_eq!(vertical.y, viewport.y);
        assert_eq!(
            horizontal.y + horizontal.height,
            viewport.y + viewport.height
        );
        assert_eq!(vertical.y + vertical.height, horizontal.y);
        if rtl {
            assert_eq!(vertical.x, viewport.x);
            assert_eq!(horizontal.x, vertical.x + vertical.width);
            assert_eq!(horizontal.x + horizontal.width, viewport.x + viewport.width);
        } else {
            assert_eq!(vertical.x + vertical.width, viewport.x + viewport.width);
            assert_eq!(horizontal.x, viewport.x);
            assert_eq!(horizontal.x + horizontal.width, vertical.x);
        }
    }
}

#[test]
fn viewport_scrollbar_overlays_the_viewport_and_shares_visibility_behavior() {
    for visibility in ["always", "hover", "scrolling"] {
        let source = format!(
            r#"
@fret(1)

template Orrery {{
    box {{
        width: 320px
        height: 220px
        scroll_bar {{
            visibility: "{visibility}"
            width: 280px
            height: 140px
            scroll_view &shelf @part(viewport) {{
                key: "shelf"
                scroll-axis: "vertical"
                width: 280px
                height: 140px
                box &chart {{
                    key: "chart"
                    width: 280px
                    height: 420px
                    flex-shrink: 0
                }}
            }}
            box &latitude @part(track) {{
                key: "latitude"
                width: 12px
                box @part(thumb) {{
                    id: "latitude-grip"
                    width: 8px
                }}
            }}
        }}
    }}
}}
"#
        );
        let mut ui = Surface::new(&source, &[]);
        let viewport = ui.node("shelf");
        let track = ui.node("latitude");
        let thumb = ui.node("latitude-grip");
        let bounds = ui.tree.bounds(viewport).unwrap();
        let rail = ui.tree.bounds(track).unwrap();
        near(
            f64::from(rail.x + rail.width),
            f64::from(bounds.x + bounds.width),
        );
        near(f64::from(rail.height), f64::from(bounds.height));
        assert_eq!(
            ui.tree.style(track).unwrap().opacity,
            f32::from(visibility == "always")
        );

        ui.motion([40.0, 175.0], [40.0, 45.0]);
        ui.layout();
        assert_eq!(
            ui.tree.style(track).unwrap().opacity,
            f32::from(visibility != "scrolling")
        );
        let wheel = |point| InputEvent::Wheel {
            id: PointerId::Mouse,
            point,
            delta: [0.0, 30.0],
            modifiers: Modifiers::default(),
        };
        assert!(ui.dispatch(wheel([40.0, 45.0])));
        assert_eq!(ui.tree.style(track).unwrap().opacity, 1.0);
        assert!(ui.dispatch(wheel(ui.center("latitude-grip"))));
        assert_eq!(ui.tree.scroll_offset(viewport)[1], 60.0);
        assert!(ui.semantic("latitude-grip", SemanticsActions::SET_VALUE, Some(100.0)));
        assert_eq!(ui.tree.scroll_offset(viewport)[1], 100.0);
        assert!(ui.actions().is_empty());

        ui.motion([40.0, 45.0], [40.0, 215.0]);
        ui.layout();
        ui.runtime
            .advance(&mut ui.tree, &mut ui.store, 1, Duration::from_millis(700));
        near(
            f64::from(ui.tree.style(track).unwrap().opacity),
            if visibility == "always" { 1.0 } else { 0.5 },
        );
        ui.runtime
            .advance(&mut ui.tree, &mut ui.store, 2, Duration::from_millis(100));
        assert_eq!(
            ui.tree.style(track).unwrap().opacity,
            f32::from(visibility == "always")
        );

        let _ = ui
            .tree
            .node_mut(ui.node("chart"))
            .unwrap()
            .edit_style(|style| {
                style.height = fret_core::layout::Length::Px(70.0);
            });
        ui.layout();
        assert_eq!(ui.tree.scroll_limit(viewport)[1], 0.0);
        assert_eq!(ui.tree.style(track).unwrap().opacity, 0.0);
        assert_eq!(ui.tree.focus_mode(thumb), fret_core::FocusMode::None);
    }
}

#[test]
fn horizontal_scrollbar_preserves_vertical_fling_and_rolls_back_only_its_lease() {
    let mut ui = Surface::new(SCROLL, &[]);
    let viewport = ui.node("shelf");
    let surface = ui.mount.root();
    assert!(ui.tree.set_scroll_offset(viewport, [25.0, 0.0]));
    let touch = PointerId::Touch(1);
    let button = PointerButton::Primary;
    ui.dispatch(PointerPhase::Down(button).at(touch, [40.0, 105.0]));
    for y in [90.0, 75.0] {
        let _ = ui.tree.tick_caret(0.016);
        ui.dispatch(PointerPhase::Move([0.0, -15.0]).at(touch, [40.0, y]));
    }
    ui.dispatch(PointerPhase::Up(button).at(touch, [40.0, 75.0]));
    let vertical = ui.tree.scroll_write_lease(viewport, 1).unwrap();
    ui.layout();

    let start = ui.center("longitude-grip");
    let end = [start[0] + 30.0, start[1]];
    assert!(ui.pointer(button, start, true));
    assert!(ui.motion(start, end));
    assert!(ui.tree.scroll_offset(viewport)[0] > 25.0);
    assert_eq!(ui.tree.scroll_write_lease(viewport, 1), Some(vertical));
    let before_fling = ui.tree.scroll_offset(viewport)[1];
    assert!(ui.tree.tick_animations(0.02));
    let after_fling = ui.tree.scroll_offset(viewport)[1];
    assert!(after_fling > before_fling);
    ui.dispatch(InputEvent::PointerCancel {
        id: PointerId::Mouse,
    });
    assert_eq!(ui.tree.scroll_offset(viewport), [25.0, after_fling]);
    assert_eq!(ui.tree.scroll_write_lease(viewport, 0), None);

    assert!(ui.pointer(button, start, true));
    assert!(ui.motion(start, end));
    let newer = ui
        .tree
        .acquire_scroll_write_lease(surface, viewport, 0)
        .unwrap();
    assert!(ui.tree.write_leased_scroll(newer, 110.0));
    ui.dispatch(InputEvent::PointerCancel {
        id: PointerId::Mouse,
    });
    assert_eq!(ui.tree.scroll_offset(viewport), [110.0, after_fling]);
    assert_eq!(ui.tree.scroll_write_lease(viewport, 0), Some(newer));
    assert_eq!(ui.tree.scroll_write_lease(viewport, 1), Some(vertical));
}

#[test]
fn standalone_scrollbar_uses_virtual_metrics_and_nonoverflowing_axes_are_not_tabbable() {
    let source = SCROLL.replace("height: 420px", "height: 70px");
    let mut ui = Surface::new(&source, &[]);
    let track = ui.tree.bounds(ui.node("rail")).unwrap();
    let thumb = ui.tree.bounds(ui.node("carriage")).unwrap();
    near(f64::from(thumb.width / track.width), 0.2);
    assert!(
        !ui.tree
            .semantic_node(ui.node("latitude-grip"))
            .unwrap()
            .actions
            .contains(SemanticsActions::SET_VALUE)
    );
    assert_eq!(
        ui.tree.focus_mode(ui.node("latitude-grip")),
        fret_core::FocusMode::None
    );
    ui.focus("carriage");
    assert!(ui.key(KeyCode::PageDown, Modifiers::default()));
    assert_eq!(ui.state("strip").accepted_value(), &UiValue::F64(140.0));
    assert!(ui.semantic("carriage", SemanticsActions::DECREMENT, None));
    assert_eq!(ui.state("strip").accepted_value(), &UiValue::F64(100.0));
}

#[test]
fn scroll_area_viewport_enters_tab_order_only_with_overflow_on_an_active_axis() {
    let mut ui = Surface::new(
        r#"
@fret(1)
template Orrery {
    col {
        button { key: "before"; value: "Before" }
        scroll_area &area {
            width: 160px
            height: 80px
            scroll_view @part(viewport) {
                key: "viewport"
                scroll-axis: "both"
                width: 160px
                height: 80px
                box { key: "content"; width: 80px; height: 40px; flex-shrink: 0 }
            }
        }
        button { key: "after"; value: "After" }
    }
}
"#,
        &[],
    );
    let viewport = ui.node("viewport");
    let content = ui.node("content");
    for (axis, [width, height], overflow) in [
        ("both", [80.0, 40.0], false),
        ("both", [240.0, 40.0], true),
        ("vertical", [240.0, 40.0], false),
        ("vertical", [240.0, 120.0], true),
        ("both", [80.0, 40.0], false),
    ] {
        let _ = ui
            .tree
            .node_mut(viewport)
            .unwrap()
            .apply_property("scroll-axis", &axis.into());
        assert_eq!(ui.tree.scroll_axes(viewport), [axis == "both", true]);
        let mut node = ui.tree.node_mut(content).unwrap();
        let _ = node.apply_property("width", &UiValue::Length(Length::Px(width)));
        let _ = node.apply_property("height", &UiValue::Length(Length::Px(height)));
        ui.layout();
        assert_eq!(
            ui.tree.focus_mode(viewport),
            if overflow {
                fret_core::FocusMode::All
            } else {
                fret_core::FocusMode::None
            },
        );
        ui.focus("before");
        assert!(ui.key(KeyCode::Tab, Modifiers::default()));
        assert_eq!(
            ui.tree.focused(),
            Some(if overflow { viewport } else { ui.node("after") })
        );
    }
}

#[test]
fn scroll_area_without_authored_bars_retains_its_core_scrolling() {
    let mut ui = Surface::new(
        r#"
@fret(1)

template Orrery {
    scroll_area &porthole {
        key: "porthole"
        width: 160px
        height: 80px
        scroll_view &shelf @part(viewport) {
            key: "shelf"
            scroll-axis: "vertical"
            width: 160px
            height: 80px
            box &chart {
                key: "chart"
                width: 160px
                height: 200px
                flex-shrink: 0
            }
        }
    }
}
"#,
        &[],
    );
    let viewport = ui.node("shelf");
    let area = ui.node("porthole");
    assert_eq!(ui.tree.state_attr(area, "data-overflow-end"), Some("true"));
    assert!(ui.dispatch(InputEvent::Wheel {
        id: PointerId::Mouse,
        point: [30.0, 30.0],
        delta: [0.0, 50.0],
        modifiers: Modifiers::default()
    }));
    assert_eq!(ui.tree.scroll_offset(viewport), [0.0, 50.0]);
    assert_eq!(
        ui.tree.state_attr(area, "data-overflow-start"),
        Some("true")
    );
}

fn number_source(value: &str, limits: &str) -> String {
    NUMBER.replace("@VALUE@", value).replace("@LIMITS@", limits)
}

#[test]
fn number_scrub_respects_soft_bounds_and_text_arithmetic_uses_hard_bounds() {
    let mut ui = Surface::new(&number_source("default-value: 20", BOUNDS), &[]);
    let start = ui.center("knurl");
    let end = [start[0] + 100.0, start[1]];
    assert!(ui.pointer(PointerButton::Primary, start, true));
    assert!(ui.motion(start, end));
    assert_eq!(ui.state("caliper").draft_value(), Some(&UiValue::F64(80.0)));
    assert!(ui.pointer(PointerButton::Primary, end, false));
    assert_eq!(ui.state("caliper").accepted_value(), &UiValue::F64(80.0));
    ui.type_number("128*2");
    assert!(ui.key(KeyCode::Enter, Modifiers::default()));
    assert_eq!(ui.state("caliper").accepted_value(), &UiValue::F64(256.0));
    ui.type_number("(2e2+1.5e2) / +1");
    assert!(ui.key(KeyCode::Enter, Modifiers::default()));
    assert_eq!(ui.state("caliper").accepted_value(), &UiValue::F64(300.0));
    ui.type_number("12/0");
    let _ = ui.key(KeyCode::Enter, Modifiers::default());
    assert!(
        ui.tree
            .pseudo_state(ui.node("dial"))
            .contains(PseudoState::INVALID)
    );
    assert_eq!(ui.state("caliper").accepted_value(), &UiValue::F64(300.0));
}

#[test]
fn number_modified_scrub_and_secondary_cancel_preserve_the_context_menu_contract() {
    let source = number_source("value <=> calibration", BOUNDS);
    let mut ui = Surface::new(&source, &[("calibration", UiValue::F64(20.0))]);
    let start = ui.center("knurl");
    assert!(ui.pointer(PointerButton::Primary, start, true));
    assert!(ui.state("caliper").edit_key().is_none());
    let shift = Modifiers {
        shift: true,
        ..Modifiers::default()
    };
    let _ = ui.key(KeyCode::Modifier, shift);
    let fine = [start[0] + 24.0, start[1]];
    assert!(ui.motion(start, fine));
    let key = ui.state("caliper").edit_key().unwrap();
    near(
        ui.state("caliper").draft_value().unwrap().as_f64().unwrap(),
        22.4,
    );
    let ctrl = Modifiers {
        ctrl: true,
        ..Modifiers::default()
    };
    let _ = ui.key(KeyCode::Modifier, ctrl);
    let snapped = [fine[0] + 4.0, fine[1]];
    assert!(ui.motion(fine, snapped));
    assert_eq!(ui.state("caliper").draft_value(), Some(&UiValue::F64(25.0)));
    let actions = ui.actions();
    assert!(
        matches!(actions.as_slice(), [
        UiAction::SetPath { phase: EditPhase::Begin, tx: begin, mode: EditMode::RelativeDelta(0.0), .. },
        UiAction::SetPath { phase: EditPhase::Live, tx: fine, .. },
        UiAction::SetPath { phase: EditPhase::Live, tx: snapped, mode: EditMode::RelativeDelta(5.0), .. },
    ] if begin.0 == key.tx && [fine, snapped].into_iter().all(|tx| tx == begin)),
        "{actions:?}"
    );
    assert!(ui.pointer(PointerButton::Secondary, snapped, true));
    let _ = ui.pointer(PointerButton::Secondary, snapped, false);
    let _ = ui.pointer(PointerButton::Primary, snapped, false);
    let actions = ui.actions();
    assert!(
        matches!(actions.as_slice(), [UiAction::SetPath { phase: EditPhase::Cancel, tx, reason: fret_core::ChangeReason::Programmatic, .. }] if tx.0 == key.tx),
        "{actions:?}"
    );
    assert_eq!(ui.state("caliper").accepted_value(), &UiValue::F64(20.0));
    let _ = ui.pointer(PointerButton::Secondary, start, true);
    let _ = ui.pointer(PointerButton::Secondary, start, false);
    let actions = ui.actions();
    assert!(
        matches!(actions.as_slice(), [UiAction::Trigger { .. }]),
        "{actions:?}"
    );
}

#[test]
fn number_release_cancels_when_the_domain_becomes_invalid() {
    let source = number_source(
        "value <=> calibration",
        "min: lower; max: 300; log-scale: true",
    );
    let mut ui = Surface::new(
        &source,
        &[
            ("calibration", UiValue::F64(20.0)),
            ("lower", UiValue::F64(1.0)),
        ],
    );
    let start = ui.center("knurl");
    assert!(ui.pointer(PointerButton::Primary, start, true));
    let end = [start[0] + 12.0, start[1]];
    assert!(ui.motion(start, end));
    let key = ui.state("caliper").edit_key().unwrap();
    let _ = ui.actions();
    let lower = ui.store.path("lower");
    assert!(ui.store.set(lower, UiValue::F64(0.0)));
    ui.runtime
        .flush(&mut ui.tree, &mut ui.store, &mut ui.mount)
        .unwrap();
    assert_eq!(ui.state("caliper").edit_key(), Some(key));
    assert!(ui.pointer(PointerButton::Primary, end, false));
    assert_eq!(ui.state("caliper").edit_key(), None);
    assert!(
        matches!(ui.actions().as_slice(), [UiAction::SetPath { phase: EditPhase::Cancel, tx, .. }] if tx.0 == key.tx)
    );
}

#[test]
fn split_dispatch_preserves_a_number_grab_when_a_second_mouse_releases() {
    let mut ui = Surface::new(&number_source("default-value: 20", BOUNDS), &[]);
    let root = ui.mount.root();
    let handle = ui.node("knurl");
    let start = ui.center("knurl");
    let end = [start[0] + 18.0, start[1]];
    let owner = InputDeviceId(17);
    let other = InputDeviceId::DEFAULT;
    let pointer = PointerId::Mouse;
    let owner_press = PointerSequenceKey {
        device: owner,
        pointer,
        button: PointerButton::Primary,
        sequence: PhysicalSequenceId(2),
    };
    let split = |ui: &mut Surface, press: Option<PointerSequenceKey>, event: InputEvent| {
        let device = press.map_or(other, |press| press.device);
        let before =
            ui.runtime
                .capture_input_for_device(&ui.tree, &event, InputOrigin::Real, device);
        let mut response = ui.runtime.dispatch_core_input_for_pointer(
            &mut ui.tree,
            &ui.store,
            root,
            event.clone().into(),
            Default::default(),
            (Some(other), press),
        );
        ui.runtime.route_input(
            &mut ui.tree,
            &mut ui.store,
            root,
            &event,
            before,
            &mut response,
        );
        response
    };
    let down = PointerPhase::Down(PointerButton::Primary);
    let up = PointerPhase::Up(PointerButton::Primary);
    split(&mut ui, Some(owner_press), down.at(pointer, start));
    let response = split(
        &mut ui,
        Some(owner_press),
        PointerPhase::Move([18.0, 0.0]).at(pointer, end),
    );
    assert_eq!(response.verdict, InputRoutingVerdict::Capture);
    assert_eq!(response.pointer_lock, Some(true));
    assert_eq!(
        ui.tree
            .pointer_capture_for_device(owner, pointer)
            .unwrap()
            .target,
        handle,
    );
    let edit = ui.state("caliper").edit_key().unwrap();
    assert_eq!(ui.state("caliper").draft_value(), Some(&38.0.into()));

    let blank = [280.0, 100.0];
    ui.runtime.dispatch_for_pointer(
        &mut ui.tree,
        &mut ui.store,
        root,
        down.at(pointer, blank),
        Default::default(),
        (Some(other), None),
    );
    assert!(ui.tree.pointer_capture_for_device(other, pointer).is_some());
    let foreign_release = split(&mut ui, None, up.at(pointer, blank));
    assert_eq!(foreign_release.pointer_lock, None);
    assert!(ui.tree.pointer_capture_for_device(other, pointer).is_none());
    assert_eq!(ui.state("caliper").edit_key(), Some(edit));
    assert!(ui.tree.pointer_capture_for_device(owner, pointer).is_some());

    let stale = PointerSequenceKey {
        sequence: PhysicalSequenceId(1),
        ..owner_press
    };
    assert!(split(&mut ui, Some(stale), up.at(pointer, end)).suppressed);
    assert_eq!(ui.state("caliper").edit_key(), Some(edit));

    let response = split(&mut ui, Some(owner_press), up.at(pointer, end));
    assert_eq!(response.pointer_lock, Some(false));
    assert_eq!(ui.state("caliper").edit_key(), None);
    assert_eq!(ui.state("caliper").accepted_value(), &38.0.into());
    assert!(ui.tree.pointer_capture_for_device(owner, pointer).is_none());
}

#[test]
fn number_wheel_guard_preserves_scroll_even_with_focus_and_accepts_modifier() {
    let mut ui = Surface::new(&number_source("default-value: 20", BOUNDS), &[]);
    let scroller = ui.node("case");
    let point = ui.center("knurl");
    assert!(ui.dispatch(InputEvent::TrackpadScroll {
        id: PointerId::Mouse,
        point,
        delta: [0.0, 10.0],
        modifiers: Modifiers::default(),
        phase: ScrollPhase::Started
    }));
    assert!(ui.dispatch(InputEvent::TrackpadScroll {
        id: PointerId::Mouse,
        point,
        delta: [0.0, 15.0],
        modifiers: Modifiers::default(),
        phase: ScrollPhase::Moved
    }));
    assert_eq!(ui.state("caliper").accepted_value(), &UiValue::I64(20));
    assert!(ui.tree.scroll_offset(scroller)[1] > 0.0);
    let _ = ui.dispatch(InputEvent::TrackpadScroll {
        id: PointerId::Mouse,
        point,
        delta: [0.0; 2],
        modifiers: Modifiers::default(),
        phase: ScrollPhase::Cancelled,
    });
    let _ = ui.tree.set_scroll_offset(scroller, [0.0; 2]);
    let point = ui.center("knurl");
    assert!(ui.dispatch(InputEvent::Wheel {
        id: PointerId::Mouse,
        point,
        delta: [0.0, -20.0],
        modifiers: Modifiers {
            shift: true,
            ..Modifiers::default()
        }
    }));
    near(ui.state("caliper").accepted_value().as_f64().unwrap(), 20.2);
    assert_eq!(ui.tree.scroll_offset(scroller), [0.0; 2]);
    ui.focus("dial");
    assert!(ui.dispatch(InputEvent::Wheel {
        id: PointerId::Mouse,
        point,
        delta: [0.0, 20.0],
        modifiers: Modifiers::default()
    }));
    near(ui.state("caliper").accepted_value().as_f64().unwrap(), 20.2);
    assert!(ui.tree.scroll_offset(scroller)[1] > 0.0);
}

#[test]
fn number_wheel_respects_a_latched_scroll_and_wheel_capture() {
    let source = number_source("default-value: 20; wheel-adjust: true", BOUNDS);
    let mut ui = Surface::new(&source, &[]);
    let scroller = ui.node("case");
    let modifiers = Modifiers::default();
    let pointer = PointerId::Mouse;
    let scroll = |phase, point, delta| {
        PointerPhase::TrackpadScroll([0.0, delta], modifiers, phase).at(pointer, point)
    };
    assert!(ui.dispatch(scroll(ScrollPhase::Started, [280.0, 100.0], 8.0)));
    let first = ui.tree.scroll_offset(scroller)[1];
    assert!(first > 0.0);
    assert!(ui.dispatch(scroll(ScrollPhase::Moved, ui.center("knurl"), 10.0)));
    assert_eq!(ui.state("caliper").accepted_value(), &UiValue::I64(20));
    assert!(ui.tree.scroll_offset(scroller)[1] > first);
    ui.dispatch(scroll(ScrollPhase::Cancelled, [280.0, 100.0], 0.0));

    let _ = ui.tree.set_scroll_offset(scroller, [0.0; 2]);
    ui.tree.set_capture_rules(
        scroller,
        &[CaptureRule {
            events: CaptureIntercept::WHEEL,
            action: None,
            stop: true,
        }],
    );
    let event = PointerPhase::Wheel([0.0, -20.0], modifiers).at(pointer, ui.center("knurl"));
    let response = ui.runtime.dispatch(
        &mut ui.tree,
        &mut ui.store,
        ui.mount.root(),
        event,
        Default::default(),
    );
    assert_eq!(response.verdict, InputRoutingVerdict::Capture);
    assert_eq!(ui.state("caliper").accepted_value(), &UiValue::I64(20));
    assert_eq!(ui.tree.scroll_offset(scroller), [0.0; 2]);
}

#[test]
fn native_number_wheel_keeps_its_physical_source_until_cancel() {
    let source = number_source("default-value: 20; wheel-adjust: true", BOUNDS);
    let mut ui = Surface::new(&source, &[]);
    let surface = ui.mount.root();
    let scroller = ui.node("case");
    let knurl = ui.center("knurl");
    let blank = [280.0, 100.0];
    let modifiers = Modifiers::default();
    let mut time_ns = 0;
    let mut scroll = |ui: &mut Surface, device, phase, point, delta| {
        time_ns += 1_000_000;
        let pointer = PointerId::Mouse;
        let delta = [0.0, delta];
        let event = PointerPhase::TrackpadScroll(delta, modifiers, phase).at(pointer, point);
        let before = ui.runtime.capture_input(&ui.tree, &event);
        let mut response = ui.tree.dispatch_scroll_sample_with(
            surface,
            ScrollSample {
                source: ScrollSourceId {
                    device,
                    pointer,
                    sequence: PhysicalSequenceId(1),
                },
                phase,
                delta,
                point,
                time_ns,
            },
            modifiers,
            Default::default(),
            |tree, event| {
                ui.runtime.pre_dispatch(
                    tree,
                    &mut ui.store,
                    surface,
                    event,
                    Default::default(),
                    before,
                )
            },
        );
        ui.runtime.route_host_input(
            &mut ui.tree,
            &mut ui.store,
            surface,
            &event,
            before,
            &mut response,
        );
        response
    };
    let owner = InputDeviceId(17);
    let other = InputDeviceId(23);
    assert!(scroll(&mut ui, owner, ScrollPhase::Started, knurl, 8.0).consumed);
    assert_eq!(ui.state("caliper").accepted_value(), &UiValue::F64(18.0));
    assert_eq!(ui.tree.scroll_offset(scroller), [0.0; 2]);

    assert!(scroll(&mut ui, other, ScrollPhase::Started, blank, 8.0).consumed);
    let offset = ui.tree.scroll_offset(scroller);
    assert!(offset[1] > 0.0);
    assert_eq!(ui.state("caliper").accepted_value(), &UiValue::F64(18.0));

    assert!(scroll(&mut ui, owner, ScrollPhase::Moved, blank, 8.0).consumed);
    assert_eq!(ui.state("caliper").accepted_value(), &UiValue::F64(16.0));
    assert_eq!(ui.tree.scroll_offset(scroller), offset);

    scroll(&mut ui, owner, ScrollPhase::Cancelled, blank, 0.0);
    scroll(&mut ui, owner, ScrollPhase::Moved, knurl, 8.0);
    assert_eq!(ui.state("caliper").accepted_value(), &UiValue::F64(16.0));
}

#[test]
fn window_blur_cancels_an_attached_numeric_scrub_before_release() {
    let mut ui = Surface::new(
        &number_source("value <=> reading", BOUNDS),
        &[("reading", 20.into())],
    );
    let start = ui.center("knurl");
    let end = [start[0] + 18.0, start[1]];
    assert!(ui.pointer(PointerButton::Primary, start, true));
    assert!(ui.motion(start, end));
    assert!(ui.state("caliper").edit_key().is_some());
    let _ = ui.actions();

    ui.dispatch(InputEvent::WindowFocus(false));
    assert!(ui.tree.pointer_capture(PointerId::Mouse).is_none());
    assert!(ui.state("caliper").edit_key().is_none());
    ui.pointer(PointerButton::Primary, end, false);
    assert_eq!(ui.state("caliper").accepted_value(), &UiValue::I64(20));
    assert!(matches!(
        ui.actions().as_slice(),
        [UiAction::SetPath {
            phase: EditPhase::Cancel,
            ..
        }]
    ));
}

#[test]
fn rotated_number_uses_local_scrub_travel_and_holds_semantic_ownership() {
    let source = number_source("default-value: 20", BOUNDS).replace(
        "box &knurl @part(handle) {",
        "box @part(increase) { test-id: \"more\"; width: 24px; height: 40px }\n                    box &knurl @part(handle) {",
    );
    let mut ui = Surface::new(&source, &[]);
    let handle = ui.node("knurl");
    ui.tree
        .node_mut(handle)
        .unwrap()
        .set_transform(Transform2d {
            rotation: std::f32::consts::FRAC_PI_2,
            ..Default::default()
        })
        .unwrap();
    ui.layout();
    let start = ui.center("knurl");
    let first = [start[0], start[1] + 12.0];
    let last = [start[0], start[1] + 19.0];
    assert!(ui.pointer(PointerButton::Primary, start, true));
    assert!(ui.motion(start, first));
    near(
        ui.state("caliper").displayed_value().as_f64().unwrap(),
        32.0,
    );
    let key = ui.state("caliper").edit_key().unwrap();
    assert!(!ui.semantic("dial", SemanticsActions::SET_VALUE, Some(200.0)));
    assert!(!ui.semantic("more", SemanticsActions::ACTIVATE, None));
    assert_eq!(ui.state("caliper").edit_key(), Some(key));
    assert!(ui.motion(first, last));
    assert!(ui.pointer(PointerButton::Primary, last, false));
    near(ui.state("caliper").accepted_value().as_f64().unwrap(), 39.0);
}

#[test]
fn number_navigation_steps_and_another_seats_blur_keeps_the_primary_draft() {
    let gamepad = |seat, direction| InputEvent::Navigate {
        seat,
        direction,
        device: ActiveInputDevice::Gamepad,
    };
    let mut ui = Surface::new(&number_source("default-value: 20", BOUNDS), &[]);
    ui.focus("dial");
    assert!(ui.dispatch(gamepad(SeatId::PRIMARY, NavDirection::Up)));
    near(ui.state("caliper").accepted_value().as_f64().unwrap(), 22.0);
    assert!(ui.dispatch(gamepad(SeatId::PRIMARY, NavDirection::Down)));
    near(ui.state("caliper").accepted_value().as_f64().unwrap(), 20.0);

    let source = number_source("value <=> reading", BOUNDS)
        .replace("class: \"inscription\"", "class: \"inscription\"\n                        @focus { right: &peer }")
        .replace("box &knurl @part(handle) {", "text_input &peer { test-id: \"peer\"; width: 30px; height: 40px }\n                    box &knurl @part(handle) {");
    let mut ui = Surface::new(&source, &[("reading", UiValue::F64(20.0))]);
    ui.type_number("49");
    let key = ui.state("caliper").edit_key().unwrap();
    let seat = SeatId(1);
    let dial = ui.node("dial");
    assert!(ui.tree.set_focus_for_seat(ui.mount.root(), seat, dial));
    assert!(ui.dispatch(gamepad(seat, NavDirection::Right)));
    assert_eq!(ui.tree.focused_for_seat(seat), Some(ui.node("peer")));
    assert_eq!(ui.tree.focused(), Some(dial));
    assert_eq!(ui.state("caliper").edit_key(), Some(key));
    assert_eq!(
        ui.state("caliper").draft_phase(),
        Some(fret_base::DraftPhase::Editing)
    );
    assert!(ui.actions().iter().all(|action| !matches!(
        action,
        UiAction::SetPath {
            phase: EditPhase::Commit,
            ..
        }
    )));
    assert!(ui.key(KeyCode::Enter, Modifiers::default()));
    assert!(
        matches!(ui.actions().as_slice(), [UiAction::SetPath { phase: EditPhase::Commit, mode: EditMode::Absolute(UiValue::F64(49.0)), tx, .. }] if tx.0 == key.tx)
    );
}

#[test]
fn rejected_number_scrub_restarts_from_the_accepted_value() {
    let mut ui = Surface::new(
        &number_source("value <=> reading", BOUNDS),
        &[("reading", UiValue::F64(20.0))],
    );
    let point = ui.center("knurl");
    for travel in [20.0, 10.0] {
        let end = [point[0] + travel, point[1]];
        assert!(ui.pointer(PointerButton::Primary, point, true));
        assert!(ui.motion(point, end));
        near(
            ui.state("caliper").displayed_value().as_f64().unwrap(),
            20.0 + f64::from(travel),
        );
        assert!(ui.pointer(PointerButton::Primary, end, false));
        let key = ui.state("caliper").edit_key().unwrap();
        assert!(
            matches!(ui.actions().last(), Some(UiAction::SetPath { phase: EditPhase::Commit, mode: EditMode::RelativeDelta(delta), tx, .. }) if *delta == f64::from(travel) && tx.0 == key.tx)
        );
        if travel == 20.0 {
            assert!(ui.runtime.acknowledge_write(
                &mut ui.tree,
                &mut ui.store,
                key,
                WriteOutcome::Rejected(WriteRejection {
                    code: "denied".into(),
                    message: "Reading is locked".into()
                }),
            ));
            assert_eq!(ui.state("caliper").draft_value(), Some(&UiValue::F64(40.0)));
            assert_eq!(ui.state("caliper").accepted_value(), &UiValue::F64(20.0));
        }
    }
}

#[test]
fn number_wheel_can_be_explicitly_enabled_without_a_modifier() {
    let mut ui = Surface::new(
        &number_source("default-value: 20; wheel-adjust: true", BOUNDS),
        &[],
    );
    let point = ui.center("knurl");
    assert!(ui.dispatch(InputEvent::Wheel {
        id: PointerId::Mouse,
        point,
        delta: [0.0, -20.0],
        modifiers: Modifiers::default(),
    }));
    near(ui.state("caliper").accepted_value().as_f64().unwrap(), 22.0);
    assert_eq!(ui.tree.scroll_offset(ui.node("case")), [0.0; 2]);
}

#[test]
fn number_wheel_focus_gate_preserves_outer_scroll_until_editor_focus() {
    let mut ui = Surface::new(
        &number_source(
            "default-value: 20; wheel-adjust: true; wheel-focus-required: true",
            BOUNDS,
        ),
        &[],
    );
    let scroller = ui.node("case");
    let before = ui.state("caliper").accepted_value().clone();
    let point = ui.center("knurl");
    assert!(ui.dispatch(InputEvent::Wheel {
        id: PointerId::Mouse,
        point,
        delta: [0.0, 8.0],
        modifiers: Modifiers::default(),
    }));
    assert_eq!(ui.state("caliper").accepted_value(), &before);
    assert!(ui.tree.scroll_offset(scroller)[1] > 0.0);

    ui.focus("dial");
    let point = ui.center("knurl");
    assert!(ui.dispatch(InputEvent::Wheel {
        id: PointerId::Mouse,
        point,
        delta: [0.0, -20.0],
        modifiers: Modifiers::default(),
    }));
    assert_eq!(ui.state("caliper").accepted_value(), &UiValue::F64(22.0));
}

#[test]
fn number_logarithmic_scrub_is_multiplicative_and_requires_positive_bounds() {
    let mut ui = Surface::new(
        &number_source("default-value: 10", "min: 1; max: 100; log-scale: true"),
        &[],
    );
    let start = ui.center("knurl");
    let end = [start[0] + 24.75, start[1]];
    assert!(ui.pointer(PointerButton::Primary, start, true));
    assert!(ui.motion(start, end));
    near(
        ui.state("caliper").draft_value().unwrap().as_f64().unwrap(),
        10.0 * 100_f64.powf(0.25),
    );
    assert!(ui.pointer(PointerButton::Primary, end, false));
    ui.type_number("0");
    let _ = ui.key(KeyCode::Enter, Modifiers::default());
    assert!(
        ui.tree
            .pseudo_state(ui.node("dial"))
            .contains(PseudoState::INVALID)
    );

    for min in [-10, 0] {
        let mut ui = Surface::new(
            &number_source(
                "default-value: 10",
                &format!("min: {min}; max: 100; log-scale: true"),
            ),
            &[],
        );
        let editor = ui.node("dial");
        assert!(ui.tree.pseudo_state(editor).contains(PseudoState::INVALID));
        let semantics = ui.tree.semantic_node(editor).unwrap();
        assert!(semantics.numeric.is_none());
        assert!(!semantics.actions.contains(SemanticsActions::INCREMENT));
        assert!(!ui.semantic("dial", SemanticsActions::SET_VALUE, Some(50.0)));
        let start = ui.center("knurl");
        let _ = ui.pointer(PointerButton::Primary, start, true);
        assert!(ui.state("caliper").draft_value().is_none());
    }
}

#[test]
fn mixed_number_scrub_applies_one_delta_to_each_selected_baseline() {
    let source = number_source("value <=> calibration", BOUNDS);
    let mut ui = Surface::new(&source, &[("calibration", UiValue::Null)]);
    let start = ui.center("knurl");
    let end = [start[0] + 12.0, start[1]];
    assert!(ui.pointer(PointerButton::Primary, start, true));
    assert!(ui.motion(start, end));
    assert!(ui.pointer(PointerButton::Primary, end, false));
    let actions = ui.actions();
    let [
        UiAction::SetPath {
            phase: EditPhase::Begin,
            tx: begin,
            ..
        },
        UiAction::SetPath {
            phase: EditPhase::Live,
            tx: live,
            mode: live_mode,
            ..
        },
        UiAction::SetPath {
            phase: EditPhase::Commit,
            tx: commit,
            mode,
            ..
        },
    ] = actions.as_slice()
    else {
        panic!("expected one edit transaction, got {actions:?}");
    };
    assert_eq!(begin, commit);
    assert_eq!(live, commit);
    assert_eq!(live_mode, mode);
    assert_eq!(mode, &EditMode::RelativeDelta(12.0));
    assert_eq!(mode.apply_to(&UiValue::F64(25.0)), Some(UiValue::F64(37.0)));
    assert_eq!(mode.apply_to(&UiValue::F64(62.0)), Some(UiValue::F64(74.0)));
}

#[test]
fn number_scrub_can_use_an_absolute_host_transaction() {
    let source = number_source("value <=> calibration ; relative: false", BOUNDS);
    let mut ui = Surface::new(&source, &[("calibration", UiValue::F64(20.0))]);
    let from = ui.center("knurl");
    let to = [from[0] + 12.0, from[1]];
    assert!(ui.pointer(PointerButton::Primary, from, true));
    assert!(ui.motion(from, to));
    assert!(ui.pointer(PointerButton::Primary, to, false));
    let actions = ui.actions();
    assert!(
        matches!(actions.as_slice(), [
        UiAction::SetPath { phase: EditPhase::Begin, tx: begin, mode: EditMode::Absolute(UiValue::F64(20.0)), .. },
        UiAction::SetPath { phase: EditPhase::Live, tx: live, mode: EditMode::Absolute(UiValue::F64(32.0)), .. },
        UiAction::SetPath { phase: EditPhase::Commit, tx: commit, mode: EditMode::Absolute(UiValue::F64(32.0)), .. },
    ] if begin == live && live == commit),
        "{actions:?}"
    );
}

#[test]
fn slider_range_fill_always_spans_the_outer_thumb_centers() {
    for (axis, direction, index, reversed) in [
        ("horizontal", "ltr", 0, false),
        ("horizontal", "rtl", 0, true),
        ("vertical", "ltr", 1, true),
    ] {
        let source = SLIDER
            .replace("@COLLISION@", "none")
            .replace(
                "slider &beam {",
                &format!("slider &beam {{\n            direction: \"{direction}\"\n            orientation: \"{axis}\""),
            )
            .replace("height: 24px", "height: 100px")
            .replace("id: \"peg-c\"\n                        width: 12px\n                        height: 18px", "id: \"peg-c\"\n                        width: 24px\n                        height: 24px");
        let ui = Surface::new(&source, &[("channels", values(&[5.0, 25.0, 45.0]))]);
        let first = ui.center("peg-a")[index];
        let middle = ui.center("peg-b")[index];
        let last = ui.center("peg-c")[index];
        assert_eq!(first > middle, reversed);
        assert_eq!(middle > last, reversed);
        let fill = ui.tree.visual_bounds(ui.node("band")).unwrap();
        let [start, end] = if index == 0 {
            [fill.x, fill.x + fill.width]
        } else {
            [fill.y, fill.y + fill.height]
        };
        near(f64::from(start), f64::from(first.min(last)));
        near(f64::from(end), f64::from(first.max(last)));
    }
}

#[test]
fn vertical_single_thumb_fill_starts_at_the_low_track_edge_and_ends_at_the_thumb_center() {
    let vertical = r#"
        @fret(1)

        template Orrery {
            slider &beam {
                key: "beam"
                orientation: "vertical"
                default-value: 75
                min: 0
                max: 100
                step: 5
                width: 24px
                height: 100px
                box &groove @part(track) {
                    key: "groove"
                    width: 10px
                    height: 100px
                    box &band @part(fill) {
                        key: "band"
                        pointer-filter: "ignore-tree"
                    }
                }
                box @part(thumb) {
                    id: "peg-a"
                    width: 12px
                    height: 10px
                    position: "absolute"
                }
            }
        }
    "#;
    let mut ui = Surface::new(vertical, &[]);
    let rail = ui.tree.bounds(ui.node("groove")).unwrap();
    let band = ui.tree.bounds(ui.node("band")).unwrap();
    near(f64::from(band.y), f64::from(ui.center("peg-a")[1]));
    near(
        f64::from(band.y + band.height),
        f64::from(rail.y + rail.height),
    );
    assert_eq!(
        ui.tree.semantic_node(ui.node("peg-a")).unwrap().orientation,
        Some(Orientation::Vertical)
    );
    ui.focus("peg-a");
    assert!(ui.key(KeyCode::Arrow(NavDirection::Up), Modifiers::default()));
    near(ui.state("beam").accepted_value().as_f64().unwrap(), 80.0);
}

#[test]
fn touch_sliders_yield_cross_axis_motion_and_claim_aligned_motion_after_slop() {
    let source = |maximum| {
        format!(
            r#"@fret(1)
template Orrery {{
    scroll_view &shelf {{
        key: "shelf"
        scroll-axis: "vertical"
        width: 300px
        height: 160px
        box {{
            height: 500px
            flex-shrink: 0
            padding-top: 50px
            slider &beam {{
                key: "beam"
                min: 0
                max: {maximum}
                default-value: 50.0
                step: 1
                width: 280px
                height: 30px
                box &groove @part(track) {{
                    key: "groove"
                    width: 280px
                    height: 30px
                    box @part(thumb) {{
                        id: "peg-a"
                        width: 20px
                        height: 20px
                    }}
                }}
            }}
        }}
    }}
}}"#
        )
    };
    let id = PointerId::Touch(1);
    let down = |point| InputEvent::PointerDown {
        id,
        point,
        button: PointerButton::Primary,
    };
    let up = |point| InputEvent::PointerUp {
        id,
        point,
        button: PointerButton::Primary,
    };
    let movement = |from: [f32; 2], to: [f32; 2]| InputEvent::PointerMove {
        id,
        point: to,
        delta: [to[0] - from[0], to[1] - from[1]],
    };
    for (maximum, orientation, hit_thumb) in [
        (100, "horizontal", false),
        (100, "horizontal", true),
        (0, "horizontal", false),
        (0, "horizontal", true),
        (0, "vertical", false),
        (0, "vertical", true),
    ] {
        let source = source(maximum).replace(
            "default-value: 50.0",
            &format!("default-value: 50.0\n                orientation: \"{orientation}\""),
        );
        let mut ui = Surface::new(&source, &[]);
        let viewport = ui.node("shelf");
        let accepted = ui.state("beam").accepted_value().clone();
        let mut point = ui.center("peg-a");
        if !hit_thumb {
            point[0] += 45.0;
        }
        ui.dispatch(down(point));
        assert_eq!(ui.tree.controller_capture_token(id), None);
        let past_slop = [point[0] + 2.0, point[1] - 35.0];
        ui.dispatch(movement(point, past_slop));
        assert_eq!(ui.tree.pointer_capture(id).unwrap().target, viewport);
        assert_eq!(ui.tree.scroll_offset(viewport)[1], 35.0);
        ui.dispatch(up(past_slop));
        assert_eq!(ui.state("beam").accepted_value(), &accepted);
        assert!(ui.state("beam").draft_value().is_none());
    }
    for hit_thumb in [false, true] {
        let mut ui = Surface::new(&source(100), &[]);
        let viewport = ui.node("shelf");
        let thumb = ui.node("peg-a");
        let mut point = ui.center("peg-a");
        if !hit_thumb {
            point[0] += 45.0;
        }
        ui.dispatch(down(point));
        let below_slop = [point[0] + 1.0, point[1] - 1.0];
        ui.dispatch(movement(point, below_slop));
        assert_eq!(ui.tree.controller_capture_token(id), None);
        assert!(ui.state("beam").draft_value().is_none());
        let past_slop = [point[0] + 45.0, point[1] - 5.0];
        ui.dispatch(movement(below_slop, past_slop));
        assert!(ui.tree.controller_capture_token(id).is_some());
        assert_eq!(ui.tree.pointer_capture(id).unwrap().target, thumb);
        assert_eq!(ui.tree.scroll_offset(viewport)[1], 0.0);
        ui.dispatch(up(past_slop));
        assert!(ui.state("beam").accepted_value().as_f64().unwrap() > 50.0);
    }
    let mut ui = Surface::new(&source(100), &[]);
    let mut track = ui.center("peg-a");
    track[0] += 45.0;
    ui.dispatch(down(track));
    assert_eq!(ui.state("beam").accepted_value().as_f64(), Some(50.0));
    ui.dispatch(InputEvent::PointerCancel { id });
    ui.dispatch(up(track));
    assert_eq!(ui.state("beam").accepted_value().as_f64(), Some(50.0));
    ui.dispatch(down(track));
    ui.dispatch(up(track));
    assert_eq!(ui.state("beam").accepted_value().as_f64(), Some(67.0));

    let vertical = source(100)
        .replace("scroll-axis: \"vertical\"", "scroll-axis: \"horizontal\"")
        .replace("height: 500px", "width: 600px\n            height: 160px")
        .replace("padding-top: 50px", "padding-left: 60px")
        .replace(
            "key: \"beam\"",
            "key: \"beam\"\n                orientation: \"vertical\"",
        )
        .replace("width: 280px", "width: 30px")
        .replace("height: 30px", "height: 110px");
    let mut ui = Surface::new(&vertical, &[]);
    let viewport = ui.node("shelf");
    let thumb = ui.node("peg-a");
    let point = ui.center("peg-a");
    ui.dispatch(down(point));
    assert_eq!(ui.tree.controller_capture_token(id), None);
    let pan = [point[0] - 35.0, point[1]];
    ui.dispatch(movement(point, pan));
    assert_eq!(ui.tree.pointer_capture(id).unwrap().target, viewport);
    assert_eq!(ui.tree.scroll_offset(viewport)[0], 35.0);
    ui.dispatch(up(pan));
    assert_eq!(ui.state("beam").accepted_value().as_f64(), Some(50.0));
    assert!(ui.state("beam").draft_value().is_none());

    assert!(ui.tree.set_scroll_offset(viewport, [0.0; 2]));
    ui.layout();
    ui.dispatch(down(point));
    let drag = [point[0], point[1] - 35.0];
    ui.dispatch(movement(point, drag));
    assert_eq!(ui.tree.pointer_capture(id).unwrap().target, thumb);
    assert!(ui.tree.controller_capture_token(id).is_some());
    ui.dispatch(up(drag));
    assert!(ui.state("beam").accepted_value().as_f64().unwrap() > 50.0);
    assert_eq!(ui.tree.scroll_offset(viewport), [0.0; 2]);
}

#[test]
fn a_failed_dynamic_part_reload_keeps_the_slider_dragging() {
    let source = r#"
        @fret(1)

        template Track {
            box @part(track) {
                width: 100px
                height: 24px
                slot thumb
            }
        }
        template Main {
            slider &volume {
                key: "volume"
                width: 100px
                height: 24px
                value <=> volume
                Track() {
                    slot thumb {
                        box &grip @part(name: thumb_part) {
                            key: "grip"
                            width: 12px
                            height: 24px
                        }
                    }
                }
                slider &nested {
                    display: "none"
                    box @part(track)
                    box @part(thumb)
                }
            }
        }
    "#;
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let value = store.path("volume");
    let valid_part = store.path("thumb_part");
    let invalid_part = store.path("replacement_part");
    assert!(store.set(value, UiValue::F64(0.25)));
    assert!(store.set(valid_part, "thumb".into()));
    assert!(store.set(invalid_part, "handle".into()));
    let mut mounted = parse_blueprint(source)
        .unwrap()
        .compile(CONTROL_TAGS)
        .unwrap()
        .mount(
            &mut tree,
            &mut store,
            "Main",
            MountOptions {
                track_changes: true,
                ..Default::default()
            },
        )
        .unwrap();
    let root = mounted.root();
    let slider = tree.find_by_key(root, "volume").unwrap();
    let grip = tree.find_by_key(slider, "grip").unwrap();
    let mut controls = BaseRuntime::default();
    controls.attach(&mut tree, &mut store, &mounted).unwrap();
    let _ = mounted.take_delta(&mut store);
    let id = controls.control(slider).unwrap();
    assert_eq!(
        controls.state(id).unwrap().part(PartId("thumb")),
        Some(grip)
    );
    tree.layout(LayoutPass::new(ViewportMetrics::new([240.0, 240.0])));
    controls.sync_range_layout(&mut tree);
    let bounds = tree.visual_bounds(grip).unwrap();
    let point = [
        bounds.x + bounds.width / 2.0,
        bounds.y + bounds.height / 2.0,
    ];
    assert!(
        controls
            .dispatch(
                &mut tree,
                &mut store,
                root,
                InputEvent::PointerDown {
                    id: PointerId::Mouse,
                    button: PointerButton::Primary,
                    point,
                },
                Default::default(),
            )
            .consumed
    );
    let candidate = source.replace("name: thumb_part", "name: replacement_part");
    let candidate =
        parse_blueprint(&candidate.replace("@fret(1)", "@fret(1)\nstate discarded: Int = 1"))
            .unwrap();
    let error = controls
        .reload(&mut tree, &mut store, &mut mounted, candidate)
        .unwrap_err();
    assert!(error.message.contains("requires part `thumb`"), "{error}");
    assert_eq!(tree.find_by_key(slider, "grip"), Some(grip));
    assert_eq!(mounted.part(grip), Some("thumb"));
    assert!(
        store
            .find_path(&mounted.namespace().qualify("discarded"))
            .is_none()
    );
    assert!(mounted.take_delta(&mut store).sessions_reset.is_empty());

    let end = [point[0] + 35.0, point[1]];
    for event in [
        InputEvent::PointerMove {
            id: PointerId::Mouse,
            point: end,
            delta: [35.0, 0.0],
        },
        InputEvent::PointerUp {
            id: PointerId::Mouse,
            button: PointerButton::Primary,
            point: end,
        },
    ] {
        assert!(
            controls
                .dispatch(&mut tree, &mut store, root, event, Default::default())
                .consumed
        );
    }
    assert!(tree.drain_actions().any(|action| matches!(
        action,
        UiAction::SetPath { source, path, phase: EditPhase::Commit, .. }
            if source == slider && path == value
    )));
}
