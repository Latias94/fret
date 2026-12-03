#![cfg(feature = "base-controls")]

use std::time::Duration;

use fret_core::{InputEvent, NodeId, PointerButton, PointerId, semantics::SemanticsRole};
use fret_data::{DataStore, parse_blueprint, patch::MountOptions};
use fret_test::FretTester;
use fret_widgets::{WIDGET_TAGS, WidgetKind};

fn mount() -> FretTester {
    let widgets: Vec<_> = WIDGET_TAGS
        .iter()
        .copied()
        .filter(|spec| spec.tag != "drag_number")
        .collect();
    let tags: Vec<_> = fret_base::control_tags_with(&widgets).collect();
    let mut ui = FretTester::mount_with_options(
        parse_blueprint(
            r#"
            template Main {
                scroll_view id=scroll width=180 height=64 flex-direction=column {
                    drag_number id=number default-value=10 step=2 width=160 height=32 flex-shrink=0 {
                        text_input id=editor part=input aria-label="Quantity" width=96 height=32
                        box id=handle part=handle width=48 height=32
                    }
                    toggle id=widget aria-label="Enable" width=60 height=32 flex-shrink=0
                    box width=160 height=128 flex-shrink=0
                }
            }
            "#,
        )
        .unwrap(),
        "Main",
        (180.0, 100.0),
        &tags,
        DataStore::new(),
        MountOptions {
            track_changes: true,
            ..Default::default()
        },
    )
    .unwrap();
    ui.enable_base_controls().unwrap();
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
fn only_base_attaches_to_its_drag_number_descriptor() {
    let ui = mount();
    let editor = node(&ui, "editor");
    assert_eq!(ui.widgets.kind(node(&ui, "number")), None);
    assert_ne!(ui.widgets.kind(editor), Some(WidgetKind::DragNumber));
    assert_eq!(
        ui.tree.semantic_node(editor).unwrap().role,
        SemanticsRole::SpinButton
    );
    assert_eq!(
        ui.widgets.kind(node(&ui, "widget")),
        Some(WidgetKind::Toggle)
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
fn removed_root_delivers_one_final_delta_to_the_caller_and_detaches_widgets() {
    let mut ui = mount();
    let widget = node(&ui, "widget");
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
    assert_eq!(ui.widgets.kind(widget), None);
}
