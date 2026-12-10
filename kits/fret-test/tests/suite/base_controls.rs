use std::time::Duration;

use fret_base::{CONTROL_TAGS, ControlKind, PartId};
use fret_core::{
    InputEvent, NodeId, PointerButton, PointerId, input::PointerPhase, semantics::SemanticsRole,
};
use fret_data::{DataStore, parse_blueprint, patch::MountOptions};
use fret_test::FretTester;

const SOURCE: &str = r#"@fret(1)

template Main {
    scroll_view &scroll {
        key: "scroll"
        width: 180px
        height: 64px
        flex-direction: "column"
        drag_number &number {
            key: "number"
            default-value: 10
            step: 2
            wheel-adjust: true
            width: 160px
            height: 32px
            flex-shrink: 0
            text_input &editor @part(input) {
                key: "editor"
                aria-label: "Quantity"
                width: 96px
                height: 32px
            }
            box &handle @part(handle) {
                key: "handle"
                width: 48px
                height: 32px
            }
        }
        toggle &toggle {
            key: "toggle"
            width: 60px
            height: 32px
            flex-shrink: 0
            box @part(trigger) {
                aria-label: "Enable"
                width: 60px
                height: 32px
            }
        }
        box {
            width: 160px
            height: 128px
            flex-shrink: 0
        }
        host_slot &external { key: "external" }
    }
}
"#;

fn mount_unpumped() -> FretTester {
    FretTester::mount_with_options(
        parse_blueprint(SOURCE).unwrap(),
        "Main",
        (180.0, 100.0),
        CONTROL_TAGS,
        DataStore::new(),
        MountOptions {
            track_changes: true,
            ..Default::default()
        },
    )
    .unwrap()
}

fn mount() -> FretTester {
    let mut ui = mount_unpumped();
    ui.pump(Duration::ZERO).unwrap();
    ui
}

fn node(ui: &FretTester, key: &str) -> NodeId {
    ui.tree.find_by_key(ui.root(), key).unwrap()
}

fn center(ui: &FretTester, key: &str) -> [f32; 2] {
    let bounds = ui.tree.bounds(node(ui, key)).unwrap();
    [
        bounds.x + bounds.width / 2.0,
        bounds.y + bounds.height / 2.0,
    ]
}

#[test]
fn canonical_descriptors_attach_on_mount() {
    let ui = mount();
    for (key, kind) in [
        ("number", ControlKind::DragNumber),
        ("toggle", ControlKind::Toggle),
    ] {
        let control = ui.base.control(node(&ui, key)).unwrap();
        assert_eq!(ui.base.state(control).unwrap().spec().kind, kind);
    }
    let editor = node(&ui, "editor");
    assert_eq!(
        ui.tree.semantic_node(editor).unwrap().role,
        SemanticsRole::SpinButton
    );
}

#[test]
fn base_wheel_precedes_tree_scroll() {
    let mut ui = mount();
    let editor = node(&ui, "editor");
    let scroll = node(&ui, "scroll");
    let point = center(&ui, "handle");
    assert!(ui.tree.set_focus_in(ui.root(), editor));
    let response = ui.dispatch_raw(InputEvent::Wheel {
        id: PointerId::Mouse,
        point,
        delta: [0.0, 24.0],
        modifiers: Default::default(),
    });
    assert!(response.consumed);
    assert_eq!(ui.tree.text_edit(editor).unwrap().draft(), "8");
    assert_eq!(ui.tree.scroll_offset(scroll), [0.0; 2]);
}

#[test]
fn base_press_guard_preserves_ime_composition() {
    let mut ui = mount();
    let editor = node(&ui, "editor");
    let point = center(&ui, "handle");
    assert!(ui.tree.set_focus_in(ui.root(), editor));
    assert!(ui.tree.set_text_selection_utf16(editor, [0, 2]));
    assert!(ui.dispatch_raw(InputEvent::TextCommit("3".into())).consumed);
    assert!(
        ui.dispatch_raw(InputEvent::ImePreedit {
            text: "９".into(),
            selection_utf16: None,
        })
        .consumed
    );
    let marked = ui.tree.marked_range_utf16(editor).unwrap();
    let response = ui.dispatch_raw(InputEvent::PointerDown {
        id: PointerId::Mouse,
        point,
        button: PointerButton::Primary,
    });
    assert!(response.consumed);
    assert_eq!(response.target, Some(editor));
    assert_eq!(ui.tree.marked_range_utf16(editor), Some(marked));
    assert!(ui.tree.pointer_capture(PointerId::Mouse).is_none());
}

#[test]
fn drag_number_reports_pointer_lock_after_slop_and_unlock_on_release() {
    let mut ui = mount();
    let point = center(&ui, "handle");
    let dragged = [point[0] + 8.0, point[1]];
    let mouse = PointerId::Mouse;
    let primary = PointerButton::Primary;
    for (phase, at, lock) in [
        (PointerPhase::Down(primary), point, None),
        (PointerPhase::Move([8.0, 0.0]), dragged, Some(true)),
        (PointerPhase::Move([0.0, 0.0]), dragged, None),
        (PointerPhase::Up(primary), dragged, Some(false)),
        (PointerPhase::Move([0.0, 0.0]), dragged, None),
    ] {
        assert_eq!(ui.dispatch_raw(phase.at(mouse, at)).pointer_lock, lock);
    }
}

#[test]
fn replacing_a_part_before_the_first_pump_detaches_its_previous_owner() {
    let mut ui = mount_unpumped();
    let previous = node(&ui, "handle");
    let owner = ui.base.part_owner(previous).unwrap();
    let replacement = SOURCE.replace("key: \"handle\"", "key: \"replacement_handle\"");
    ui.reload(parse_blueprint(&replacement).unwrap()).unwrap();

    let handle = node(&ui, "replacement_handle");
    assert_ne!(handle, previous);
    assert!(ui.tree.kind(previous).is_none());
    assert_eq!(ui.base.part_owner(previous), None);
    assert_eq!(ui.base.part_owner(handle), Some(owner));
    assert_eq!(
        ui.base.state(owner.control).unwrap().part(PartId("handle")),
        Some(handle)
    );
}

#[test]
fn removing_the_root_before_the_first_drain_reports_the_host_slot() {
    for pump_first in [false, true] {
        let mut ui = mount_unpumped();
        let external = node(&ui, "external");
        assert!(ui.mounted().unwrap().is_host_container(external));
        let toggle = node(&ui, "toggle");
        if pump_first {
            ui.pump(Duration::ZERO).unwrap();
        }
        assert!(ui.tree.remove_subtree(ui.root()));
        if pump_first {
            ui.pump(Duration::ZERO).unwrap();
        }

        let delta = ui.take_delta().unwrap();
        assert!(delta.removed.contains(&external));
        assert!(delta.spawned.is_empty());
        assert_eq!(ui.base.control(toggle), None);
        assert_eq!(ui.take_delta().unwrap(), Default::default());
    }
}

#[test]
fn removed_root_delivers_one_final_delta_to_the_caller_and_detaches_controls() {
    let mut ui = mount();
    assert!(!ui.take_delta().unwrap().spawned.is_empty());
    let toggle = node(&ui, "toggle");
    let mut expected: Vec<_> = ui.mounted().unwrap().live_nodes().collect();
    expected.sort_unstable();
    assert!(ui.tree.remove_subtree(ui.root()));

    let mut calls = 0;
    for _ in 0..2 {
        ui.pump_with_mount_deltas(Duration::ZERO, |tree, _, mount, delta| {
            calls += 1;
            assert_eq!(mount.root(), NodeId::default());
            assert_eq!(delta.removed, expected);
            assert!(delta.removed.iter().all(|&node| tree.kind(node).is_none()));
        })
        .unwrap();
    }
    assert_eq!(calls, 1);
    assert_eq!(ui.base.control(toggle), None);
}

#[test]
fn reload_reconciles_controls_before_the_next_frame_and_preserves_mount_changes() {
    let mut ui = mount();
    let previous = node(&ui, "toggle");
    let _ = ui.take_delta();
    ui.reload(
        parse_blueprint(
            r#"@fret(1)

template Main {
    scroll_view &scroll {
        key: "scroll"
        checkbox &replacement {
            key: "replacement"
            default-value: true
            box &check @part(trigger) {
                key: "check"
                aria-label: "Enable"
            }
        }
    }
}
"#,
        )
        .unwrap(),
    )
    .unwrap();
    let replacement = node(&ui, "replacement");
    let check = node(&ui, "check");
    assert!(ui.base.control(previous).is_none());
    assert!(ui.base.control(replacement).is_some());
    assert_eq!(
        ui.tree.semantic_node(check).unwrap().role,
        SemanticsRole::CheckBox
    );
    let delta = ui.take_delta().unwrap();
    assert!(delta.removed.contains(&previous));
    assert!(delta.spawned.contains(&replacement));
    assert_eq!(ui.take_delta().unwrap(), Default::default());
}
