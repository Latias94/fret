use std::path::Path;

use fret_base::{BaseRuntime, WriteOutcome};
use fret_core::{
    ChangeSource, CueTrigger, InputEvent, SeatId, UiAction, UiTree,
    input::{ActiveInputDevice, HapticKind},
    layout::{LayoutPass, ViewportMetrics},
};
use fret_data::{DataStore, UiBlueprint};

use crate::{
    common::{center, click_events},
    menu_trigger_activation::collect_files,
};

const MANIFEST: &str = r#"
[package]
name = "hud_feedback_test"
version = "1.0.0"
role = "app"
entry = "src/main.fret"

[dependencies]
"@fret_ui/hud_recipes" = { path = "../registries/recipes/hud" }

[assets]
include = ["assets/confirm.wav"]
"#;

const SILENT_SAMPLE: &[u8] = b"RIFF\x26\0\0\0WAVEfmt \x10\0\0\0\x01\0\x01\0\x40\x1f\0\0\x80\x3e\0\0\x02\0\x10\0data\x02\0\0\0\0\0";

#[test]
fn hud_feedback_uses_the_input_seat_and_is_silent_without_an_asset() {
    let workspace = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let mut dependencies = Vec::new();
    for package in ["registries/recipes/hud", "registries/fret-ui-game"] {
        collect_files(&workspace, package, &mut dependencies);
    }
    dependencies.sort_unstable_by(|left, right| left.0.cmp(&right.0));

    for (module, call, event, label) in [
        (
            "hotbar",
            r#"Hotbar(slots: [{ id: 1u64, label: "East" }]"#,
            "activate",
            "East",
        ),
        (
            "dialog_box",
            r#"DialogBox(choices: [{ id: 1u64, label: "East" }]"#,
            "choose",
            "East",
        ),
        (
            "dialog_box",
            "DialogBox(show_advance: true",
            "advance",
            "Continue",
        ),
        (
            "quest_tracker",
            r#"QuestTracker(quests: [{ id: 1u64, label: "East" }], show_track: true"#,
            "track",
            "Track: East",
        ),
        (
            "radial_wheel",
            r#"RadialWheel(items: [{ id: "east", label: "East" }], value: selection"#,
            "select",
            "Action wheel",
        ),
    ] {
        for configured in [false, true] {
            let radial = module == "radial_wheel";
            let component = call.split_once('(').unwrap().0;
            let feedback = if configured {
                r#", feedback: { asset: asset("assets/confirm.wav") }"#
            } else {
                ""
            };
            let source = format!(
                r#"@fret(1)
import {{ {component} }} from "@fret_ui/hud_recipes/{module}.fret"
extern selection: String?
action activated()
export component Main() {{
    {call}{feedback}) {{ on {event} => emit activated() }}
}}
"#
            );
            let mut files = vec![
                ("test/fret.toml".into(), MANIFEST.as_bytes().to_vec()),
                ("test/src/main.fret".into(), source.into_bytes()),
                ("test/assets/confirm.wav".into(), SILENT_SAMPLE.to_vec()),
            ];
            files.extend(dependencies.iter().cloned());
            let blueprint = UiBlueprint::from_package_files("test", files).unwrap();
            for gamepad in [false, true] {
                let mut base = BaseRuntime::default();
                let mut tree = UiTree::new();
                let mut store = DataStore::new();
                let selection = store.path("selection");
                assert!(store.set(selection, "old".into()));
                tree.set_cue_capacity(16);
                tree.set_reduced_motion(true);
                let mut mount = base
                    .mount(
                        &mut tree,
                        &mut store,
                        blueprint.clone(),
                        "Main",
                        Default::default(),
                    )
                    .unwrap();
                let root = mount.root();
                tree.layout(LayoutPass::new(ViewportMetrics::new([480.0, 420.0])));
                base.sync_layout(&mut tree);
                let target = mount
                    .live_nodes()
                    .find(|&node| {
                        base.control(node).is_some()
                            && tree
                                .semantic_node(node)
                                .and_then(|node| node.label)
                                .as_deref()
                                == Some(label)
                    })
                    .unwrap_or_else(|| panic!("missing HUD control labelled {label}"));
                let seat = if gamepad { SeatId(1) } else { SeatId::PRIMARY };
                if gamepad {
                    assert!(tree.set_focus_for_seat(root, seat, target));
                    if radial {
                        let control = base.control(target).unwrap();
                        assert!(
                            base.aim_radial_stick(&mut tree, root, seat, control, [1.0, 0.0])
                                .is_some()
                        );
                    }
                    base.dispatch(
                        &mut tree,
                        &mut store,
                        root,
                        InputEvent::Confirm {
                            device: ActiveInputDevice::Gamepad,
                            seat,
                        },
                        Default::default(),
                    );
                } else {
                    let [x, y] = center(&tree, target);
                    for event in click_events([x + if radial { 45.0 } else { 0.0 }, y]) {
                        base.dispatch(&mut tree, &mut store, root, event, Default::default());
                    }
                }
                let actions: Vec<_> = store
                    .publish_frame(&mut tree, [&mut mount])
                    .unwrap()
                    .into_actions()
                    .collect();
                let [action] = actions.as_slice() else {
                    panic!("{label} gamepad={gamepad}: {actions:?}");
                };
                let UiAction::Trigger {
                    source_kind,
                    seat: actual_seat,
                    ..
                } = action
                else {
                    panic!("{label}: {action:?}");
                };
                assert_eq!(*actual_seat, seat);
                assert_eq!(
                    *source_kind,
                    if gamepad {
                        ChangeSource::Gamepad
                    } else {
                        ChangeSource::Mouse
                    }
                );
                if radial {
                    assert!(store.set(selection, "east".into()));
                    let revision = store.revision(selection).unwrap();
                    let edit = base.edit_key_for_action(action).unwrap();
                    assert!(base.acknowledge_write(
                        &mut tree,
                        &mut store,
                        edit,
                        WriteOutcome::Accepted {
                            canonical: "east".into(),
                            revision
                        }
                    ));
                }
                let cues: Vec<_> = tree.drain_cues().collect();
                if configured {
                    let [cue] = cues.as_slice() else {
                        panic!("{label} gamepad={gamepad}: {cues:?}");
                    };
                    assert_eq!(cue.cue.0, "confirm");
                    assert_eq!(cue.haptic, HapticKind::Light);
                    assert_eq!(cue.seat, seat);
                    assert_eq!(
                        cue.trigger,
                        if radial {
                            CueTrigger::ValueChange
                        } else {
                            CueTrigger::Click
                        }
                    );
                } else {
                    assert!(cues.is_empty());
                }
            }
        }
    }
}
