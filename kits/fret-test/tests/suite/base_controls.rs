use std::time::Duration;

use fret_base::{CONTROL_TAGS, ControlKind, PartId};
use fret_core::{
    InputEvent, NodeId, PointerButton, PointerId, input::PointerPhase, semantics::SemanticsRole,
};
use fret_data::{DataStore, parse_blueprint, patch::MountOptions};
use fret_test::FretTester;

const SOURCE: &str = r#"@fret(1)

component Quantity() wraps headless::DragNumber {
    state quantity: Number = 10.0
    row(key: "number", value <=> quantity, step: 2, wheel_adjust: true, w: 160px, h: 32px) {
        text_input &editor(key: "editor", a11y_label: "Quantity", w: 96px, h: 32px) as part input
        frame &handle(key: "handle", w: 48px, h: 32px) as part handle
    }
}

export component Main() {
    scroll_view &scroll(key: "scroll", w: 180px, h: 64px, axis: .y) {
        col() {
            Quantity()
            toggle &toggle(key: "toggle", w: 60px, h: 32px) {
                frame(a11y_label: "Enable", w: 60px, h: 32px) as part trigger
            }
            frame(w: 160px, h: 128px)
            host_slot &external(key: "external")
        }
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
    let replacement = SOURCE.replace(
        "&handle(key: \"handle\"",
        "&replacement_handle(key: \"replacement_handle\"",
    );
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

export component Main() {
    scroll_view &scroll(key: "scroll", axis: .y) {
        checkbox &replacement(key: "replacement", value: true) {
            frame &check(key: "check", a11y_label: "Enable") as part trigger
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
