use std::sync::Arc;

use fret_a11y::accesskit::{Action, Role};
use fret_base::{ControlId, PartId};
use fret_core::{
    ChangeReason, EditMode, EditPhase, InputEvent, KeyCode, Modifiers, NavDirection, NodeId,
    PointerId, SeatId, UiAction,
    semantics::{SemanticsFlags, SemanticsRole},
};
use fret_data::{UiValue, expr::VectorChannel};
use fret_test::FretTester;
use fret_tooling::oracle::{
    MixedChannelScrubObservation, OracleVerdict, ProportionalLockObservation,
    inspect_mixed_channel_scrub, inspect_mixed_channel_step, inspect_proportional_lock,
};

use super::{
    AccessFrame, accept, center, click, down, keyed, labelled, labelled_role, mount, move_to,
    press, reject, replace_text, tick, up,
};

const NUMBERS: &str = r#"
import "@fret_ui/studio/components/scrub_number.fret"
import "@fret_ui/studio/components/property_row.fret"
extern gain: Number?
"#;

fn scrubber(ui: &FretTester, editor: NodeId) -> ControlId {
    ui.base
        .part_owner(editor)
        .expect("scrub editor owner")
        .control
}

fn handle(ui: &FretTester, editor: NodeId) -> NodeId {
    ui.base
        .state(scrubber(ui, editor))
        .unwrap()
        .part(PartId("handle"))
        .expect("visible scrub handle")
}

fn terminal(ui: &mut FretTester) -> UiAction {
    let commits: Vec<_> = ui
        .take_output()
        .actions
        .into_iter()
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
    let [commit] = commits.try_into().expect("exactly one commit");
    commit
}

fn scalar_scene(initial: UiValue) -> FretTester {
    mount(
        NUMBERS,
        r#"
ScrubNumber(
    value <=> gain,
    label: "Gain",
    accessible_name: "Gain value",
    min: -100,
    max: 100,
    step: 1,
    drag_speed: 0.125,
    w: 160px,
)
button(a11y_label: "Elsewhere", key: "elsewhere", w: 120px, h: 32px)
"#,
        &[("gain", initial)],
    )
}

#[test]
fn scrub_slop_opens_the_text_editor_and_invalid_drafts_recover_on_escape_and_blur() {
    let mut ui = scalar_scene(2.0.into());
    let editor = labelled(&ui, "Gain value");
    let control = scrubber(&ui, editor);
    let start = center(&ui, handle(&ui, editor));
    let near = [start[0] + 1.0, start[1]];

    down(&mut ui, start);
    move_to(&mut ui, start, near);
    assert!(ui.base.state(control).unwrap().edit_key().is_none());
    up(&mut ui, near);
    tick(&mut ui);
    assert_eq!(ui.tree.focused(), Some(editor));
    assert!(ui.tree.is_text_editing(editor));
    assert!(ui.tree.pointer_capture(PointerId::Mouse).is_none());
    assert!(ui.take_output().actions.is_empty());

    let elsewhere = keyed(&ui, "elsewhere");
    for exit in [KeyCode::Escape, KeyCode::Tab] {
        replace_text(&mut ui, editor, "broken expression");
        press(&mut ui, KeyCode::Enter);
        let state = ui.base.state(control).unwrap();
        assert_eq!(state.accepted_value(), &UiValue::F64(2.0));
        assert!(state.issue().is_some());
        let access = AccessFrame::read(&ui);
        assert_eq!(access.update.focus, access.id(editor));
        assert_eq!(access.node(editor).role(), Role::SpinButton);
        assert!(access.node(editor).error_message().is_some());
        let actions = ui.take_output().actions;
        let [
            UiAction::SetPath {
                phase: EditPhase::Begin,
                reason: ChangeReason::Typing,
                tx,
                mode: EditMode::Absolute(UiValue::F64(2.0)),
                ..
            },
        ] = actions.as_slice()
        else {
            panic!("invalid text starts an edit without committing it: {actions:?}");
        };

        press(&mut ui, exit.clone());
        let state = ui.base.state(control).unwrap();
        assert!(state.edit_key().is_none());
        assert_eq!(state.displayed_value(), &UiValue::F64(2.0));
        if exit == KeyCode::Tab {
            assert_eq!(ui.tree.focused(), Some(elsewhere));
        } else {
            assert!(state.issue().is_none());
            let target = handle(&ui, editor);
            click(&mut ui, target);
        }
        let actions = ui.take_output().actions;
        assert!(
            matches!(actions.as_slice(), [UiAction::SetPath { phase: EditPhase::Cancel, tx: cancelled, .. }] if cancelled == tx),
            "{actions:?}"
        );
    }
}

#[test]
fn scrub_shift_and_alt_scale_pointer_travel_and_cancel_releases_capture() {
    for (modifiers, delta) in [
        (
            Modifiers {
                shift: true,
                ..Default::default()
            },
            0.1,
        ),
        (
            Modifiers {
                alt: true,
                ..Default::default()
            },
            10.0,
        ),
    ] {
        let mut ui = scalar_scene(2.0.into());
        let editor = labelled(&ui, "Gain value");
        let control = scrubber(&ui, editor);
        let target = handle(&ui, editor);
        let start = center(&ui, target);
        let end = [start[0] + 8.0, start[1]];
        ui.tree.set_input_modifiers(modifiers);
        down(&mut ui, start);
        move_to(&mut ui, start, end);
        tick(&mut ui);
        assert_eq!(
            ui.tree.pointer_capture(PointerId::Mouse).unwrap().target,
            target
        );
        let state = ui.base.state(control).unwrap();
        assert_eq!(state.accepted_value(), &UiValue::F64(2.0));
        assert!((state.displayed_value().as_f64().unwrap() - (2.0 + delta)).abs() < 1e-9);
        let actions = ui.take_output().actions;
        let [
            UiAction::SetPath {
                phase: EditPhase::Begin,
                tx,
                ..
            },
            UiAction::SetPath {
                phase: EditPhase::Live,
                tx: live,
                mode: EditMode::RelativeDelta(actual),
                ..
            },
        ] = actions.as_slice()
        else {
            panic!("expected a scrub begin and preview, got {actions:?}");
        };
        assert_eq!(tx, live);
        assert!((*actual - delta).abs() < 1e-9);

        ui.dispatch(InputEvent::PointerCancel {
            id: PointerId::Mouse,
        });
        tick(&mut ui);
        assert!(matches!(ui.take_output().actions.as_slice(), [
            UiAction::SetPath { phase: EditPhase::Cancel, tx: cancelled, .. }
        ] if cancelled == tx));
        assert!(ui.tree.pointer_capture(PointerId::Mouse).is_none());
        let state = ui.base.state(control).unwrap();
        assert!(state.edit_key().is_none());
        assert_eq!(state.displayed_value(), &UiValue::F64(2.0));
    }
}

#[test]
fn scrub_step_from_mixed_values_preserves_each_host_target_across_four_inputs() {
    // The real host supplies null for Mixed. The two selected objects stay in host ownership.
    for reason in [
        ChangeReason::Drag,
        ChangeReason::StepKey,
        ChangeReason::Wheel,
        ChangeReason::Programmatic,
    ] {
        let mut ui = scalar_scene(UiValue::Null);
        let editor = labelled(&ui, "Gain value");
        let control = scrubber(&ui, editor);
        let target = handle(&ui, editor);
        let path = ui.store.path("gain");
        assert_eq!(AccessFrame::read(&ui).node(editor).value(), Some("Mixed"));
        match reason {
            ChangeReason::Drag => {
                let start = center(&ui, target);
                let end = [start[0] + 8.0, start[1]];
                down(&mut ui, start);
                move_to(&mut ui, start, end);
                up(&mut ui, end);
                tick(&mut ui);
            }
            ChangeReason::StepKey => {
                press(&mut ui, KeyCode::Tab);
                assert_eq!(ui.tree.focused(), Some(editor));
                press(&mut ui, KeyCode::Arrow(NavDirection::Up));
            }
            ChangeReason::Wheel => {
                let point = center(&ui, target);
                assert!(
                    ui.dispatch(InputEvent::Wheel {
                        id: PointerId::Mouse,
                        point,
                        delta: [0.0, -20.0],
                        modifiers: Modifiers {
                            ctrl: true,
                            ..Default::default()
                        },
                    })
                    .consumed
                );
                tick(&mut ui);
            }
            ChangeReason::Programmatic => {
                AccessFrame::read(&ui).perform(&mut ui, editor, Action::Increment);
            }
            _ => unreachable!(),
        }

        let action = terminal(&mut ui);
        let UiAction::SetPath {
            path: dest,
            mode,
            reason: observed,
            seat,
            channel,
            ..
        } = &action
        else {
            unreachable!();
        };
        assert_eq!(
            (*dest, *observed, *seat, *channel),
            (path, reason, SeatId::PRIMARY, None)
        );
        assert_eq!(*mode, EditMode::RelativeDelta(1.0));
        let edited = [2.0, 5.0].map(|value| mode.apply_to(&UiValue::F64(value)).unwrap());
        assert_eq!(edited, [UiValue::F64(3.0), UiValue::F64(6.0)], "{reason:?}");
        let observation = MixedChannelScrubObservation {
            initial_values: vec![2.0, 5.0],
            edited_values: edited.map(|value| value.as_f64().unwrap()).into(),
            expected_delta: Some(1.0),
            expected_scale: None,
            tolerance: 1e-9,
        };
        let finding = if reason == ChangeReason::Drag {
            inspect_mixed_channel_scrub(&observation, Some(&ui.tree), Some(editor))
        } else {
            inspect_mixed_channel_step(&observation, mode, Some(&ui.tree), Some(editor))
        };
        assert_eq!(finding.verdict, OracleVerdict::Pass, "{finding:?}");
        assert_eq!(
            ui.base.state(control).unwrap().accepted_value(),
            &UiValue::Null
        );
        tick(&mut ui);
        assert!(accept(&mut ui, &action, UiValue::Null));
        tick(&mut ui);
        assert!(ui.base.state(control).unwrap().edit_key().is_none());
        assert_eq!(AccessFrame::read(&ui).node(editor).value(), Some("Mixed"));
        assert!(!accept(&mut ui, &action, UiValue::Null));
    }
}

#[test]
fn typed_mixed_value_unifies_the_selection_only_after_the_host_receipt() {
    let mut ui = scalar_scene(UiValue::Null);
    let editor = labelled(&ui, "Gain value");
    let control = scrubber(&ui, editor);
    let target = handle(&ui, editor);
    click(&mut ui, target);
    replace_text(&mut ui, editor, "4");
    press(&mut ui, KeyCode::Enter);
    let action = terminal(&mut ui);
    assert!(matches!(
        &action,
        UiAction::SetPath {
            mode: EditMode::Absolute(UiValue::F64(4.0)),
            reason: ChangeReason::Typing,
            ..
        }
    ));
    let UiAction::SetPath { mode, .. } = &action else {
        unreachable!()
    };
    assert_eq!(
        [2.0, 5.0].map(|value| mode.apply_to(&UiValue::F64(value)).unwrap()),
        [UiValue::F64(4.0), UiValue::F64(4.0)]
    );
    assert_eq!(
        ui.base.state(control).unwrap().accepted_value(),
        &UiValue::Null
    );
    tick(&mut ui);
    assert!(accept(&mut ui, &action, 4.0.into()));
    tick(&mut ui);
    assert_eq!(
        ui.base.state(control).unwrap().accepted_value(),
        &UiValue::F64(4.0)
    );
    assert_eq!(
        AccessFrame::read(&ui).node(editor).numeric_value(),
        Some(4.0)
    );
}

const VECTORS: &str = r#"
import "@fret_ui/studio/components/vec3_row.fret"
import "@fret_ui/studio/components/vec_rows.fret"
import "@fret_ui/studio/components/scrub_number.fret"
import "@fret_ui/studio/components/property_row.fret"
"#;

fn values(ui: &FretTester, controls: &[ControlId], displayed: bool) -> Vec<f64> {
    controls
        .iter()
        .map(|&control| {
            let state = ui.base.state(control).unwrap();
            if displayed {
                state.displayed_value()
            } else {
                state.accepted_value()
            }
            .as_f64()
            .unwrap()
        })
        .collect()
}

struct VectorCase<'a> {
    body: &'a str,
    before: &'a [f64],
    after: &'a [f64],
    channels: &'a [VectorChannel],
}

impl VectorCase<'_> {
    fn start(&self) -> (FretTester, Vec<ControlId>, [f32; 2]) {
        let dimension = self.before.len();
        let declarations = format!("{VECTORS}\nextern position: Vec{dimension}");
        let position = UiValue::Object(Arc::new(
            ["x", "y", "z", "w"]
                .into_iter()
                .zip(self.before)
                .map(|(axis, &value)| (axis.into(), value.into()))
                .collect(),
        ));
        let mut ui = mount(&declarations, self.body, &[("position", position)]);
        let editors: Vec<_> = ["Vector X", "Vector Y", "Vector Z", "Vector W"]
            .into_iter()
            .take(dimension)
            .map(|name| labelled_role(&ui, name, Some(SemanticsRole::SpinButton)))
            .collect();
        let controls: Vec<_> = editors
            .iter()
            .map(|&editor| scrubber(&ui, editor))
            .collect();
        let start = center(&ui, handle(&ui, editors[0]));
        let end = [start[0] + 8.0, start[1]];
        for (&editor, &control) in editors.iter().zip(&controls) {
            let control = ui.base.state(control).unwrap();
            let mount = ui.mounted().unwrap();
            eprintln!(
                "diagnostic vector: path={:?}, editor={:?}, scrubber={:?}, accepted={:?}, position={:?}",
                ui.store.find_path("position"),
                mount.active_prop(&ui.store, editor, "value"),
                mount.active_prop(&ui.store, control.node(), "value"),
                control.accepted_value(),
                ui.store
                    .find_path("position")
                    .and_then(|path| ui.store.get(path))
            );
        }
        assert_eq!(values(&ui, &controls, false), self.before);
        down(&mut ui, start);
        move_to(&mut ui, start, end);
        tick(&mut ui);
        assert_eq!(values(&ui, &controls, true), self.after);
        assert_eq!(values(&ui, &controls, false), self.before);

        let live = ui.take_output().actions;
        let mut transaction = None;
        assert_eq!(live.len(), self.channels.len() * 2, "{live:?}");
        for phase in [EditPhase::Begin, EditPhase::Live] {
            let channels: Vec<_> = live
                .iter()
                .filter_map(|action| {
                    let UiAction::SetPath {
                        tx,
                        channel,
                        phase: actual,
                        ..
                    } = action
                    else {
                        panic!("unexpected scrub action {action:?}");
                    };
                    assert_eq!(*transaction.get_or_insert(*tx), *tx);
                    (*actual == phase).then(|| channel.expect("vector channel"))
                })
                .collect();
            assert_eq!(channels, self.channels);
        }
        (ui, controls, end)
    }

    fn commits(&self, ui: &mut FretTester, controls: &[ControlId], end: [f32; 2]) -> Vec<UiAction> {
        let leader = ui.base.state(controls[0]).unwrap().edit_key().unwrap().tx;
        let path = ui.store.path("position");
        up(ui, end);
        tick(ui);
        assert!(ui.tree.pointer_capture(PointerId::Mouse).is_none());
        let commits = ui.take_output().actions;
        assert_eq!(commits.len(), self.channels.len(), "{commits:?}");
        for (action, channel) in commits.iter().zip(self.channels) {
            let UiAction::SetPath {
                phase: EditPhase::Commit,
                tx,
                mode,
                path: dest,
                channel: Some(actual),
                ..
            } = action
            else {
                panic!("expected vector commit, got {action:?}");
            };
            assert_eq!((*dest, tx.0, *actual), (path, leader, *channel));
            let index = channel.index();
            let mode_expected = if self.before[index] * 2.0 == self.after[index] {
                EditMode::ScaleRatio(2.0)
            } else {
                EditMode::Absolute(self.after[index].into())
            };
            assert_eq!(mode, &mode_expected);
            assert_eq!(
                mode.apply_to(&self.before[index].into()),
                Some(self.after[index].into())
            );
        }
        commits
    }
}

#[test]
fn official_vector_rows_scale_two_three_and_four_axes_with_one_receipt_barrier() {
    use VectorChannel::{W, X, Y, Z};

    let cases = [
        VectorCase {
            body: r#"Vec2Row(label: "Vector", value <=> position, proportional: true, drag_speed: 0.125)"#,
            before: &[2.0, 5.0],
            after: &[4.0, 10.0],
            channels: &[X, Y],
        },
        VectorCase {
            body: r#"Vec3Row(label: "Vector", value <=> position, proportional: true, drag_speed: 0.125, max: 6)"#,
            before: &[0.0, -3.0, 4.0],
            after: &[0.0, -6.0, 6.0],
            channels: &[X, Y, Z],
        },
        VectorCase {
            body: r#"Vec4Row(label: "Vector", value <=> position, proportional: true, drag_speed: 0.125)"#,
            before: &[2.0, 4.0, 6.0, 8.0],
            after: &[4.0, 8.0, 12.0, 16.0],
            channels: &[X, Y, Z, W],
        },
        VectorCase {
            body: r#"
PropertyRow(label: "Vector") {
    fill control(_, _, _, _) {
        row() {
            ScrubNumber(
                value <=> position.x,
                label: "X",
                accessible_name: "Vector X",
                proportional: true,
                scrub_group: "transform",
                drag_speed: 0.125,
            )
            ScrubNumber(
                value <=> position.y,
                label: "Y",
                accessible_name: "Vector Y",
                proportional: true,
                scrub_group: "transform",
                read_only: true,
            )
            ScrubNumber(
                value <=> position.z,
                label: "Z",
                accessible_name: "Vector Z",
                proportional: true,
                scrub_group: "transform",
                disabled: true,
            )
            ScrubNumber(
                value <=> position.w,
                label: "W",
                accessible_name: "Vector W",
                proportional: true,
                scrub_group: "transform",
            )
        }
    }
}
"#,
            before: &[2.0, 4.0, 6.0, 8.0],
            after: &[4.0, 4.0, 6.0, 16.0],
            channels: &[X, W],
        },
    ];
    for case in cases {
        let (mut ui, controls, end) = case.start();
        let commits = case.commits(&mut ui, &controls, end);
        for (index, (action, channel)) in commits.iter().zip(case.channels).enumerate() {
            assert!(accept(&mut ui, action, case.after[channel.index()].into()));
            tick(&mut ui);
            assert_eq!(
                values(&ui, &controls, false),
                if index + 1 == commits.len() {
                    case.after
                } else {
                    case.before
                }
            );
        }
        assert_eq!(values(&ui, &controls, true), case.after);
        assert!(
            controls
                .iter()
                .all(|&id| ui.base.state(id).unwrap().edit_key().is_none())
        );
    }
}

#[test]
fn proportional_host_rejection_rolls_back_even_after_one_axis_is_acknowledged() {
    let case = VectorCase {
        body: r#"Vec3Row(label: "Vector", value <=> position, proportional: true, drag_speed: 0.125)"#,
        before: &[2.0, 5.0, 8.0],
        after: &[4.0, 10.0, 16.0],
        channels: &[VectorChannel::X, VectorChannel::Y, VectorChannel::Z],
    };
    let (mut ui, controls, end) = case.start();
    let preview = values(&ui, &controls, true);
    let commits = case.commits(&mut ui, &controls, end);
    assert!(accept(&mut ui, &commits[0], 4.0.into()));
    tick(&mut ui);
    let pending = values(&ui, &controls, false);
    assert_eq!(pending, case.before);
    assert!(reject(&mut ui, &commits[1]));
    tick(&mut ui);
    assert!(!accept(&mut ui, &commits[2], 16.0.into()));
    assert!(ui.base.state(controls[1]).unwrap().issue().is_some());
    let displayed = values(&ui, &controls, true);
    let accepted = values(&ui, &controls, false);
    assert_eq!(displayed, case.before);
    assert_eq!(accepted, case.before);
    let finding = inspect_proportional_lock(
        &ProportionalLockObservation {
            initial_values: case.before,
            preview_values: &preview,
            accepted_while_pending: &pending,
            displayed_after_rejection: &displayed,
            accepted_after_rejection: &accepted,
            expected_ratio: 2.0,
            tolerance: 1e-9,
        },
        Some(&ui.tree),
        Some(labelled(&ui, "Vector X")),
    );
    assert_eq!(finding.verdict, OracleVerdict::Pass, "{finding:?}");
    assert!(
        controls
            .iter()
            .all(|&id| ui.base.state(id).unwrap().edit_key().is_none())
    );
    let access = AccessFrame::read(&ui);
    for (name, value) in ["Vector X", "Vector Y", "Vector Z"]
        .into_iter()
        .zip(case.before)
    {
        assert_eq!(
            access.node(labelled(&ui, name)).numeric_value(),
            Some(*value)
        );
    }
}

#[test]
fn driven_property_keeps_copy_and_reason_accessible_while_blocking_numeric_edits() {
    let mut ui = mount(
        &format!("{NUMBERS}\naction copy_gain() = \"studio.copy-gain\""),
        r#"
PropertyRow(
    label: "Exposure",
    mixed: true,
    keyframe_state: .Driven,
    reason: "Driven by lighting rig",
    read_only: true,
    can_copy: true,
) {
    on copy => emit copy_gain()
    fill control(field_label: _, field_reason: reason, field_disabled: _, field_readonly: read_only) {
        ScrubNumber(
            value <=> gain,
            label: "Gain",
            accessible_name: "Exposure gain",
            reason: reason,
            read_only: read_only,
        )
    }
}
"#,
        &[("gain", UiValue::Null)],
    );
    let editor = labelled(&ui, "Exposure gain");
    let reason = ui.tree.node_ids().find(|&id| {
        matches!(ui.tree.text_content(id), Some(fret_core::text::TextContent::Plain(text)) if text == "Driven by lighting rig")
    }).expect("visible reason text");
    assert!(ui.tree.is_text_selectable(reason));
    assert!(
        ui.tree
            .semantic_node(editor)
            .unwrap()
            .flags
            .contains(SemanticsFlags::READ_ONLY)
    );
    let access = AccessFrame::read(&ui);
    assert_eq!(access.node(editor).described_by(), &[access.id(reason)]);
    assert!(!access.node(editor).supports_action(Action::Increment));
    assert_eq!(
        access.node(labelled(&ui, "Exposure: Mixed values")).role(),
        Role::Status
    );

    let copy = labelled(&ui, "Copy Exposure");
    access.perform(&mut ui, copy, Action::Click);
    let actions = ui.take_output().actions;
    assert!(
        matches!(actions.as_slice(), [UiAction::Trigger { action, payload: None, .. }]
        if ui.store.action_interner().resolve(*action) == Some("studio.copy-gain"))
    );
}
