use fret_base::{WriteOutcome, WriteRejection};
use fret_core::{
    EditMode, EditPhase, InputEvent, KeyCode, KeyStroke, NodeId, PointerButton, PointerId,
    TransactionId, UiAction, input::PointerPhase,
};
use fret_data::{UiValue, expr::VectorChannel};

use super::Scene;

fn vector_scene(baseline: UiValue, locked: bool, overrides: &[&str]) -> Scene {
    let dimension = overrides.len();
    let axes = ["x", "y", "z", "w"];
    let fields = axes[..dimension]
        .iter()
        .map(|axis| format!("{axis}: Number"))
        .collect::<Vec<_>>()
        .join("; ");
    let mut source = format!(
        "@fret(1)\nstruct Vec{dimension} {{ {fields} }}\nextern position: Vec{dimension}\nexport component Main() {{\nrow {{\n"
    );
    for (axis, properties) in axes.into_iter().zip(overrides) {
        use std::fmt::Write;
        write!(
            source,
            r#"
            drag_number(
                key: "{axis}", value <=> position.{axis}, scrub_group: "position",
                proportional: {locked}, drag_speed: 0.125,
                {properties}
            ) {{
                col {{
                    row(key: "{axis}_handle", w: 60px, h: 30px) as export part handle
                    text_input(w: 60px, h: 30px) as export part input
                }}
            }}
        "#
        )
        .unwrap();
    }
    source.push_str("}\n}\n");
    Scene::new(&source, &[("position", baseline)])
}

fn start_x(scene: &mut Scene) -> [f32; 2] {
    let [x, y] = scene.center("x_handle");
    assert!(
        scene
            .send(PointerPhase::Down(PointerButton::Primary).at(PointerId::Mouse, [x, y]))
            .consumed
    );
    let end = [x + 8.0, y];
    assert!(
        scene
            .send(PointerPhase::Move([8.0, 0.0]).at(PointerId::Mouse, end))
            .consumed
    );
    end
}

#[derive(Debug, PartialEq)]
struct ChannelEdit {
    source: NodeId,
    tx: TransactionId,
    channel: VectorChannel,
    phase: EditPhase,
    mode: EditMode,
}

fn edits(scene: &mut Scene) -> Vec<ChannelEdit> {
    scene
        .store
        .publish_frame(&mut scene.tree, [])
        .unwrap()
        .into_actions()
        .map(|action| {
            let UiAction::SetPath {
                source,
                tx,
                channel: Some(channel),
                phase,
                mode,
                ..
            } = action
            else {
                panic!("expected a vector channel action: {action:?}");
            };
            ChannelEdit {
                source,
                tx,
                channel,
                phase,
                mode,
            }
        })
        .collect()
}

fn vector(scene: &Scene, axes: &[&str], display: bool) -> Vec<f64> {
    axes.iter()
        .map(|axis| {
            let state = scene.state(axis);
            if display {
                state.displayed_value()
            } else {
                state.accepted_value()
            }
            .as_f64()
            .unwrap()
        })
        .collect()
}

#[test]
fn horizontal_proportional_scrub_scales_two_three_and_four_axes_as_one_transaction() {
    let cases = [
        (
            UiValue::Vec2([2.0, 5.0]),
            &(["", ""])[..],
            &([2.0, 5.0])[..],
            &([4.0, 10.0])[..],
        ),
        (
            UiValue::Vec3([0.0, -3.0, 4.0]),
            &(["", "", "max: 6"])[..],
            &([0.0, -3.0, 4.0])[..],
            &([0.0, -6.0, 6.0])[..],
        ),
        (
            UiValue::Vec4([2.0, 4.0, 6.0, 8.0]),
            &(["", "read_only: true", "disabled: true", ""])[..],
            &([2.0, 4.0, 6.0, 8.0])[..],
            &([4.0, 4.0, 6.0, 16.0])[..],
        ),
    ];
    for (value, overrides, before, after) in cases {
        let mut scene = vector_scene(value, true, overrides);
        let axes = &(["x", "y", "z", "w"])[..before.len()];
        let editable: Vec<_> = axes
            .iter()
            .zip([
                VectorChannel::X,
                VectorChannel::Y,
                VectorChannel::Z,
                VectorChannel::W,
            ])
            .zip(overrides)
            .filter_map(|((axis, channel), properties)| {
                (!matches!(*properties, "read_only: true" | "disabled: true"))
                    .then_some((*axis, channel))
            })
            .collect();
        let end = start_x(&mut scene);
        assert_eq!(vector(&scene, axes, true), after);
        assert_eq!(vector(&scene, axes, false), before);
        let live = edits(&mut scene);
        let tx = live[0].tx;
        assert_eq!(live.len(), 2 * editable.len());
        assert!(live.iter().all(|edit| edit.tx == tx));
        for phase in [EditPhase::Begin, EditPhase::Live] {
            assert_eq!(
                live.iter()
                    .filter(|edit| edit.phase == phase)
                    .map(|edit| edit.channel)
                    .collect::<Vec<_>>(),
                editable
                    .iter()
                    .map(|(_, channel)| *channel)
                    .collect::<Vec<_>>()
            );
        }
        scene.send(PointerPhase::Up(PointerButton::Primary).at(PointerId::Mouse, end));
        let commits = edits(&mut scene);
        assert_eq!(commits.len(), editable.len());
        assert!(scene.tree.pointer_capture(PointerId::Mouse).is_none());
        for (count, (commit, (axis, channel))) in commits.iter().zip(&editable).enumerate() {
            let index = channel.index();
            assert_eq!(commit.source, scene.node(axis));
            assert_eq!(
                (commit.tx, commit.channel, commit.phase),
                (tx, *channel, EditPhase::Commit)
            );
            assert_eq!(
                commit.mode.apply_to(&UiValue::F64(before[index])),
                Some(UiValue::F64(after[index]))
            );
            if after[index] == before[index] * 2.0 {
                assert_eq!(commit.mode, EditMode::ScaleRatio(2.0));
            }
            let key = scene.state(axis).edit_key().unwrap();
            assert!(scene.base.acknowledge_write(
                &mut scene.tree,
                &mut scene.store,
                key,
                WriteOutcome::Accepted {
                    canonical: after[index].into(),
                    revision: 10
                }
            ));
            assert_eq!(
                vector(&scene, axes, false),
                if count + 1 < commits.len() {
                    before
                } else {
                    after
                }
            );
        }
        assert_eq!(vector(&scene, axes, true), after);
        assert!(
            axes.iter()
                .all(|axis| scene.state(axis).edit_key().is_none())
        );
    }
}

#[test]
fn horizontal_proportional_scrub_rejection_or_escape_rolls_back_every_axis() {
    let axes = ["x", "y", "z"];
    for reject in [false, true] {
        let mut scene = vector_scene(UiValue::Vec3([2.0, 5.0, 8.0]), true, &["", "", ""]);
        let end = start_x(&mut scene);
        assert_eq!(vector(&scene, &axes, true), [4.0, 10.0, 16.0]);
        let live = edits(&mut scene);
        let tx = live[0].tx;
        let keys = axes.map(|axis| scene.state(axis).edit_key().unwrap());
        if reject {
            scene.send(PointerPhase::Up(PointerButton::Primary).at(PointerId::Mouse, end));
            assert_eq!(edits(&mut scene).len(), 3);
            assert!(scene.base.acknowledge_write(
                &mut scene.tree,
                &mut scene.store,
                keys[0],
                WriteOutcome::Accepted {
                    canonical: 4.0.into(),
                    revision: 10
                }
            ));
            assert_eq!(vector(&scene, &axes, false), [2.0, 5.0, 8.0]);
            assert!(scene.base.acknowledge_write(
                &mut scene.tree,
                &mut scene.store,
                keys[1],
                WriteOutcome::Rejected(WriteRejection {
                    code: "locked".into(),
                    message: "Host refused the vector edit".into()
                })
            ));
            assert!(scene.state("y").issue().is_some());
        } else {
            assert!(
                scene
                    .send(InputEvent::KeyDown {
                        stroke: KeyStroke::logical(KeyCode::Escape, Default::default()),
                        repeat: false,
                    })
                    .consumed
            );
            let cancelled = edits(&mut scene);
            assert_eq!(
                cancelled
                    .iter()
                    .map(|edit| (edit.tx, edit.phase, edit.channel))
                    .collect::<Vec<_>>(),
                [VectorChannel::X, VectorChannel::Y, VectorChannel::Z].map(|channel| (
                    tx,
                    EditPhase::Cancel,
                    channel
                ))
            );
        }
        assert!(!scene.base.acknowledge_write(
            &mut scene.tree,
            &mut scene.store,
            keys[2],
            WriteOutcome::Accepted {
                canonical: 16.0.into(),
                revision: 10
            }
        ));
        assert_eq!(vector(&scene, &axes, false), [2.0, 5.0, 8.0]);
        assert_eq!(vector(&scene, &axes, true), [2.0, 5.0, 8.0]);
        assert!(scene.tree.pointer_capture(PointerId::Mouse).is_none());
        assert!(
            axes.iter()
                .all(|axis| scene.state(axis).edit_key().is_none())
        );
        scene.send(PointerPhase::Up(PointerButton::Primary).at(PointerId::Mouse, end));
        assert!(edits(&mut scene).is_empty());
    }
}
