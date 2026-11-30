use std::time::Duration;

use fret_core::{
    InputEvent, NodeKind, NodeStyle, PointerButton, PointerId, UiAction,
    input::{
        CueTrigger, DragKindId, DragPayload, DropTarget, KeyCode, KeyStroke, PointerCapture,
        PointerPhase,
    },
    layout::{Length, Position, ViewportMetrics},
    semantics::SemanticsRole,
};
use fret_data::parse_blueprint;
use fret_test::{Budget, Finder, FretTester, TestError, check_a11y_invariants, ddmin};

const SOURCE: &str = r##"
style ".save" {
    bg "#235180"
    cue-click "sound/save" haptic=light
}
template "Test" {
    box id="root" width=96 height=64 flex-direction=column {
        button id="save" class="save" label="Save" width=96 height=24 on-click="test.save"
    }
}
"##;

fn tester() -> FretTester {
    FretTester::mount(parse_blueprint(SOURCE).unwrap(), "Test", (96.0, 64.0), &[]).unwrap()
}

#[test]
fn focus_find_and_reload_preserve_identity_and_separate_cues() {
    let mut ui = tester();
    ui.pump(Duration::ZERO).unwrap();
    let finder = Finder::Role(SemanticsRole::Button).and(Finder::Label("Save"));
    let [button] = finder.find(&ui.snapshot()).try_into().unwrap();
    ui.dispatch(InputEvent::KeyDown {
        stroke: KeyStroke {
            physical_key: None,
            key: KeyCode::Tab,
            modifiers: Default::default(),
        },
        repeat: false,
    });
    assert_eq!(ui.snapshot().focused, Some(button));
    check_a11y_invariants(&ui.snapshot()).unwrap();

    ui.click(&finder, true).unwrap();
    let output = ui.take_output();
    assert!(
        matches!(output.actions.as_slice(), [UiAction::Trigger { source, action, .. }]
        if *source == button && ui.store.action_interner().resolve(*action) == Some("test.save"))
    );
    assert!(
        matches!(output.cues.as_slice(), [cue] if cue.source == button && cue.trigger == CueTrigger::Click)
    );

    let changed = SOURCE.replace("#235180", "#2470a5");
    ui.reload(parse_blueprint(&changed).unwrap()).unwrap();
    ui.pump(Duration::ZERO).unwrap();
    assert_eq!(finder.find(&ui.snapshot()), [button]);
    assert_eq!(ui.snapshot().focused, Some(button));
    assert!(ui.take_output().actions.is_empty());
    check_a11y_invariants(&ui.snapshot()).unwrap();
    ui.check_retained_paint().unwrap();
}

#[test]
fn navigation_only_nodes_can_be_unnamed_and_command_targets_still_need_labels() {
    use fret_core::layout::Overflow;
    use fret_core::semantics::SemanticsActions as A;

    let mut ui = tester();
    let container = ui.tree.children(ui.root())[0];
    ui.tree
        .node_mut(container)
        .and_then(|mut node| node.edit_style(|style| style.overflow_y = Overflow::Scroll))
        .unwrap();
    let child = ui.tree.spawn(NodeKind::Box, NodeStyle::default());
    ui.tree.append_child(container, child).unwrap();
    ui.pump(Duration::ZERO).unwrap();
    assert!(
        ui.tree
            .semantic_node(child)
            .unwrap()
            .actions
            .contains(A::SCROLL_INTO_VIEW)
    );
    check_a11y_invariants(&ui.snapshot()).unwrap();

    ui.tree
        .set_click_action(child, Some(fret_core::ActionId(1)));
    let errors = check_a11y_invariants(&ui.snapshot()).unwrap_err();
    assert!(
        errors
            .iter()
            .any(|message| message
                == &format!("{child:?} has actions that need an accessible label"))
    );
}

#[test]
fn blocked_pointer_gestures_report_the_hit_without_firing() {
    let mut ui = tester();
    let container = ui.tree.children(ui.root())[0];
    let blocker = ui.tree.spawn(
        NodeKind::Box,
        NodeStyle::default().with(|style| {
            style.width = Length::Px(96.0);
            style.height = Length::Px(24.0);
            style.position = Position::Absolute;
            style.z_index = 1;
        }),
    );
    ui.tree.append_child(container, blocker).unwrap();
    ui.pump(Duration::ZERO).unwrap();
    let finder = Finder::Label("Save");
    assert!(
        matches!(ui.click(&finder, true), Err(TestError::Missed { hit: Some(id), .. }) if id == blocker)
    );
    assert!(matches!(
        ui.drag(&finder, [0.0, 40.0], true),
        Err(TestError::Missed { .. })
    ));
    let output = ui.take_output();
    assert!(output.actions.is_empty() && output.cues.is_empty());
}

#[test]
fn checked_pointer_gestures_cannot_take_an_existing_mouse_capture() {
    let mut ui = tester();
    let container = ui.tree.children(ui.root())[0];
    ui.pump(Duration::ZERO).unwrap();
    let finder = Finder::Label("Save");
    let [button] = finder.find(&ui.snapshot()).try_into().unwrap();
    let bounds = ui.tree.visual_bounds(button).unwrap();
    let x = bounds.x + bounds.width * 0.5;
    let y = bounds.y + bounds.height * 0.5;
    assert_eq!(ui.tree.hit_test(ui.root(), [x, y]), Some(button));

    let capture = PointerCapture {
        id: PointerId::Mouse,
        button: PointerButton::Primary,
        target: container,
        pointer_lock: false,
        cancel_on_escape: false,
    };
    assert!(ui.tree.capture_pointer(capture));
    for result in [ui.click(&finder, true), ui.drag(&finder, [0.0, 40.0], true)] {
        assert!(matches!(
            result,
            Err(TestError::Missed { node, hit: Some(hit), .. }) if node == button && hit == container
        ));
    }
    assert_eq!(ui.tree.pointer_capture(PointerId::Mouse), Some(capture));
    assert_eq!(ui.pump(Duration::ZERO).unwrap().stats.input_events, 0);
}

#[test]
fn checked_pointer_gestures_cannot_take_an_existing_mouse_drag() {
    let mut ui = tester();
    let container = ui.tree.children(ui.root())[0];
    ui.pump(Duration::ZERO).unwrap();
    let finder = Finder::Label("Save");
    let [button] = finder.find(&ui.snapshot()).try_into().unwrap();
    let kind = DragKindId(1);
    ui.tree.set_drag_source(
        button,
        Some(DragPayload {
            kind,
            handle: 1,
            text: None,
        }),
    );
    ui.tree.set_drop_target(
        container,
        Some(DropTarget {
            accepts: [kind].into_iter().collect(),
            vertical_zones: false,
        }),
    );
    let mouse = PointerId::Mouse;
    ui.dispatch(PointerPhase::Down(PointerButton::Primary).at(mouse, [48.0, 12.0]));
    ui.dispatch(PointerPhase::Move([0.0, 28.0]).at(mouse, [48.0, 40.0]));
    assert_eq!(ui.tree.drag_session().unwrap().pointer(), mouse);
    assert_eq!(ui.tree.drag_over().map(|(node, _)| node), Some(container));
    assert!(ui.tree.pointer_capture(mouse).is_none());
    assert_eq!(ui.pump(Duration::ZERO).unwrap().stats.input_events, 2);

    for result in [ui.click(&finder, true), ui.drag(&finder, [0.0, 40.0], true)] {
        assert!(matches!(
            result,
            Err(TestError::Missed { node, hit: Some(hit), .. }) if node == button && hit == container
        ));
    }
    assert_eq!(ui.tree.drag_session().unwrap().pointer(), mouse);
    assert_eq!(ui.pump(Duration::ZERO).unwrap().stats.input_events, 0);
    assert!(ui.take_output().actions.is_empty());
}

#[test]
fn viewport_changes_refresh_retained_paint() {
    let source = r##"
        template "Test" {
            box width="100vw" height=24 bg="#235180" {
                text "A" width=80 height=24 font-size="1rem" text-color="#ffffff"
            }
        }
    "##;
    let mut ui =
        FretTester::mount(parse_blueprint(source).unwrap(), "Test", (96.0, 64.0), &[]).unwrap();
    let first = ui.pump(Duration::ZERO).unwrap();
    let viewport = ViewportMetrics::new([144.0, 64.0]);
    ui.set_viewport(viewport);
    let resized = ui.pump(Duration::ZERO).unwrap();
    let node = ui.tree.children(ui.root())[0];
    assert_eq!(ui.tree.bounds(node).unwrap().width, 144.0);
    assert!(resized.repainted);
    assert_ne!(
        first.stats.draw_list_fingerprint,
        resized.stats.draw_list_fingerprint
    );
    ui.check_retained_paint().unwrap();

    ui.set_viewport(viewport);
    assert!(!ui.pump(Duration::ZERO).unwrap().repainted);

    let label = ui.tree.children(node)[0];
    let bounds = ui.tree.bounds(label);
    assert_eq!(ui.draw_list().glyphs()[0].key.size_px_q4, 16 * 16);
    ui.set_viewport(ViewportMetrics {
        root_font_size: 20.0,
        ..viewport
    });
    assert!(ui.pump(Duration::ZERO).unwrap().repainted);
    assert_eq!(ui.tree.bounds(label), bounds);
    assert_eq!(ui.draw_list().glyphs()[0].key.size_px_q4, 20 * 16);
}

#[test]
fn virtual_clock_presents_animation_and_checks_idle_budget() {
    let source = SOURCE.replace(
        "style \".save\" {",
        r#"
keyframes "fade" { at 0 { opacity 0.25; }; at 1 { opacity 1; }; }
style ".save" {
    animation "fade" "100ms" linear
"#,
    );
    let mut ui =
        FretTester::mount(parse_blueprint(&source).unwrap(), "Test", (96.0, 64.0), &[]).unwrap();
    let first = ui.pump(Duration::from_millis(25)).unwrap();
    assert!(first.motion_busy);
    assert!(matches!(
        ui.settle(Duration::from_millis(10), 1),
        Err(TestError::Unsettled(1))
    ));
    let settled = ui.pump_until_settled().unwrap();
    assert!(!settled.motion_busy);
    assert!(settled.elapsed >= Duration::from_millis(100));
    assert_ne!(
        first.stats.draw_list_fingerprint,
        settled.stats.draw_list_fingerprint
    );
    let idle = ui.pump(Duration::ZERO).unwrap();
    Budget {
        spawned: Some(0),
        layout_passes: Some(0),
        ..Budget::default()
    }
    .check(idle, 0, 0, 0)
    .unwrap();
    assert!(matches!(
        Budget {
            allocations: Some(0),
            ..Budget::default()
        }
        .check(idle, 1, 0, 0),
        Err(TestError::Budget {
            metric: "heap allocations",
            ..
        })
    ));
    ui.check_retained_paint().unwrap();
}

#[test]
fn paint_check_preserves_pending_observer_counters_for_the_next_pump() {
    let mut ui = tester();
    ui.pump(Duration::ZERO).unwrap();
    let root = ui.tree.children(ui.root())[0];
    let empty = ui.tree.spawn(
        NodeKind::Box,
        NodeStyle::default().with(|style| {
            style.position = Position::Absolute;
            style.height = Length::Px(24.0);
        }),
    );
    ui.tree.append_child(root, empty).unwrap();
    ui.layout();
    ui.dispatch(InputEvent::PointerLeave {
        id: PointerId::Mouse,
    });
    ui.check_retained_paint().unwrap();
    let frame = ui.pump(Duration::ZERO).unwrap();
    assert_eq!(frame.stats.spawned, 1);
    assert_eq!(frame.stats.layout_passes, 1);
    assert_eq!(frame.stats.input_events, 1);
    assert!(matches!(
        Budget {
            spawned: Some(0),
            ..Budget::default()
        }
        .check(frame, 0, 0, 0),
        Err(TestError::Budget {
            metric: "spawned nodes",
            ..
        })
    ));
}

#[test]
fn minimizes_a_repro_without_reordering_operations() {
    assert_eq!(
        ddmin(&[0, 1, 2, 3, 4, 5], |values| values.contains(&1)
            && values.contains(&4)),
        Some(vec![1, 4])
    );
    assert_eq!(ddmin(&[10], |_| false), None);
    assert_eq!(ddmin(&[10], |_| true), Some(Vec::new()));
}

#[cfg(feature = "allocations")]
#[test]
fn optional_allocator_samples_actionable_work() {
    let (sum, allocations) = fret_test::measure_allocations(|| (1..=8).sum::<usize>());
    assert_eq!((sum, allocations), (36, 0));
}
