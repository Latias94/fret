use std::time::Duration;

use fret_core::{
    InputEvent, NodeKind, NodeStyle, UiAction,
    input::{CueTrigger, KeyCode, KeyStroke},
    layout::{Length, Position},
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
fn blocked_pointer_gestures_report_the_hit_without_firing() {
    let mut ui = tester();
    let container = ui.tree.children(ui.root())[0];
    let blocker = ui.tree.spawn(
        NodeKind::Box,
        NodeStyle {
            width: Length::Px(96.0),
            height: Length::Px(24.0),
            position: Position::Absolute,
            z_index: 1,
            ..Default::default()
        },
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
