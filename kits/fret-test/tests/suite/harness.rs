use std::time::Duration;

use fret_core::{
    ActionId, EventKind, InputEvent, NodeId, NodeKind, NodeStyle, PointerButton, PointerId,
    PseudoState, UiAction,
    input::{
        CueTrigger, DragKindId, DragPayload, DropTarget, KeyCode, KeyStroke, PointerCapture,
        PointerPhase,
    },
    layout::{Length, Position, ViewportMetrics},
    semantics::{SemanticsFlags, SemanticsNumeric, SemanticsRole},
};
use fret_data::{DataStore, PathOrigin, UiValue, parse_blueprint};
use fret_test::{Budget, Finder, FretTester, TestError, check_a11y_invariants, ddmin};

const SOURCE: &str = r#"@fret(1)

action test_save() = "test.save"

skin SaveSkin {
    bg: #235180
}

export component Test() {
    col &root(w: 96px, h: 64px) {
        button &save(key: "save", a11y_label: "Save", w: 96px, h: 24px, skin: SaveSkin) {
            on click => emit test_save()
        }
    }
}
"#;

fn tester() -> FretTester {
    let mut ui =
        FretTester::mount(parse_blueprint(SOURCE).unwrap(), "Test", (96.0, 64.0), &[]).unwrap();
    let save = ui.tree.find_by_key(ui.root(), "save").unwrap();
    ui.tree.set_cue(
        save,
        CueTrigger::Click,
        Some(fret_core::input::CueSpec {
            cue: fret_core::CueId("test.save".into()),
            haptic: fret_core::HapticKind::Light,
            param: None,
        }),
    );
    ui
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
                .starts_with(&format!("{child:?} has actions that need an accessible label")))
    );
}

#[test]
fn a11y_checks_the_targets_of_public_relationships() {
    let mut ui = tester();
    ui.pump(Duration::ZERO).unwrap();
    let mut snapshot = ui.snapshot();
    let target = Finder::Label("Save").find(&snapshot)[0];
    let target_index = snapshot
        .nodes
        .iter()
        .position(|node| node.id == target)
        .unwrap();
    let owner = snapshot.nodes[target_index].parent.unwrap();
    let owner_index = snapshot
        .nodes
        .iter()
        .position(|node| node.id == owner)
        .unwrap();
    let semantics = &mut snapshot.nodes[owner_index].semantics;
    semantics.described_by = Some(target);
    semantics.controls = vec![target];
    semantics.active_descendant = Some(target);
    check_a11y_invariants(&snapshot).unwrap();

    let mut invalid = snapshot.clone();
    let semantics = &mut invalid.nodes[owner_index].semantics;
    semantics.described_by = Some(NodeId::default());
    semantics.active_descendant = Some(owner);
    semantics.controls.extend([target, NodeId::default()]);
    let errors = check_a11y_invariants(&invalid).unwrap_err();
    for expected in [
        "invalid described_by",
        "invalid active_descendant",
        "invalid controls",
        "duplicate controls",
    ] {
        assert!(
            errors.iter().any(|error| error.contains(expected)),
            "{expected}: {errors:?}"
        );
    }

    snapshot.nodes[target_index]
        .semantics
        .flags
        .insert(SemanticsFlags::DISABLED);
    snapshot.nodes[target_index].semantics.actions = Default::default();
    let errors = check_a11y_invariants(&snapshot).unwrap_err();
    assert_eq!(errors.len(), 1);
    assert!(errors[0].contains("invalid active_descendant"));
}

#[test]
fn a11y_allows_public_password_relations_and_rejects_secret_data_and_targets() {
    let source = r#"@fret(1)

extern readonly draft: Secret<String> = "draft"

export component Test() {
    row() {
        text &label("Passphrase", key: "label")
        text &hint("Enter your passphrase", key: "hint")
        text &entry(
            draft,
            key: "entry",
            w: 120px,
            h: 24px,
            labelled_by: &label,
            described_by: &hint,
        )
    }
}
"#;
    let mut store = DataStore::new();
    let draft = store.path("draft");
    assert!(store.set(draft, "private draft".into()));
    assert!(store.set_privacy(draft, fret_data::PathPrivacy::Secret));
    let mut ui = FretTester::mount_with_store(
        parse_blueprint(source).unwrap(),
        "Test",
        (480.0, 80.0),
        &[],
        store,
    )
    .unwrap();
    ui.pump(Duration::ZERO).unwrap();
    let snapshot = ui.snapshot();
    let secret = snapshot
        .nodes
        .iter()
        .position(|node| node.semantics.flags.contains(SemanticsFlags::SECRET))
        .unwrap();
    let label = Finder::Key("label").find(&snapshot)[0];
    let hint = Finder::Key("hint").find(&snapshot)[0];
    let semantics = &snapshot.nodes[secret].semantics;
    assert_eq!(semantics.labelled_by, Some(label));
    assert_eq!(semantics.described_by, Some(hint));
    assert!(!format!("{snapshot:?}").contains("private draft"));
    check_a11y_invariants(&snapshot).unwrap();

    let mut leaked = snapshot.clone();
    leaked.nodes[secret].semantics.value = Some("private draft".into());
    let errors = check_a11y_invariants(&leaked).unwrap_err();
    assert_eq!(errors.len(), 1);
    assert!(errors[0].contains("unredacted SECRET"));
    assert!(!errors[0].contains("private draft"));

    let mut invalid = snapshot;
    let target = invalid
        .nodes
        .iter_mut()
        .find(|node| node.id == label)
        .unwrap();
    target.key = None;
    target.semantics.label = None;
    target.semantics.flags.insert(SemanticsFlags::SECRET);
    invalid.nodes.retain(|node| node.id != hint);
    let errors = check_a11y_invariants(&invalid).unwrap_err();
    assert_eq!(errors.len(), 2);
    assert!(
        errors
            .iter()
            .any(|error| error.contains("invalid labelled_by"))
    );
    assert!(
        errors
            .iter()
            .any(|error| error.contains("invalid described_by"))
    );
}

#[test]
fn a11y_checks_unique_test_ids_and_finite_numeric_ranges() {
    let mut ui = tester();
    ui.pump(Duration::ZERO).unwrap();
    let mut snapshot = ui.snapshot();
    let valid = SemanticsNumeric {
        min: 2.0,
        max: 2.0,
        value: 2.0,
        step: 0.0,
    };
    snapshot.nodes[0].semantics.numeric = Some(valid);
    snapshot.nodes[0].semantics.test_id = Some("first".into());
    snapshot.nodes[1].semantics.test_id = Some("second".into());
    check_a11y_invariants(&snapshot).unwrap();

    for numeric in [
        SemanticsNumeric {
            value: f64::NAN,
            ..valid
        },
        SemanticsNumeric {
            max: f64::INFINITY,
            ..valid
        },
        SemanticsNumeric { min: 3.0, ..valid },
        SemanticsNumeric {
            value: 3.0,
            ..valid
        },
        SemanticsNumeric {
            step: -1.0,
            ..valid
        },
    ] {
        snapshot.nodes[0].semantics.numeric = Some(numeric);
        let errors = check_a11y_invariants(&snapshot).unwrap_err();
        assert!(
            errors
                .iter()
                .any(|error| error.contains("SemanticsNumeric")),
            "{numeric:?}: {errors:?}"
        );
    }
    snapshot.nodes[0].semantics.numeric = Some(valid);
    snapshot.nodes[1].semantics.test_id = Some("first".into());
    let errors = check_a11y_invariants(&snapshot).unwrap_err();
    assert!(
        errors
            .iter()
            .any(|error| error.contains("duplicates test_id \"first\""))
    );
}

#[test]
fn raw_dispatch_leaves_actions_and_cues_for_the_caller() {
    let mut ui = tester();
    ui.pump(Duration::ZERO).unwrap();
    let save = Finder::Label("Save").find(&ui.snapshot())[0];
    let mouse = PointerId::Mouse;
    let button = PointerButton::Primary;
    for phase in [PointerPhase::Down(button), PointerPhase::Up(button)] {
        ui.dispatch_raw(phase.at(mouse, [48.0, 12.0]));
    }
    ui.store
        .resolve_authored_events(&mut ui.tree, |_, _, _| true);
    assert!(matches!(
        ui.tree.pending_actions(),
        [UiAction::Trigger { source, .. }] if *source == save
    ));
    assert!(matches!(
        ui.tree.drain_cues().collect::<Vec<_>>().as_slice(),
        [cue] if cue.source == save && cue.trigger == CueTrigger::Click
    ));
    ui.pump(Duration::ZERO).unwrap();
    let output = ui.take_output();
    assert_eq!(output.actions.len(), 1);
    assert!(output.cues.is_empty());
    assert!(ui.take_output().actions.is_empty());
}

#[test]
fn hover_and_drag_steps_enter_before_press_and_end_at_the_sum_of_deltas() {
    let source = SOURCE.replace(
        "            on click => emit test_save()\n        }",
        "        }\n        button(a11y_label: \"Destination\", w: 96px, h: 24px)",
    );
    let mut ui =
        FretTester::mount(parse_blueprint(&source).unwrap(), "Test", (96.0, 64.0), &[]).unwrap();
    ui.pump(Duration::ZERO).unwrap();
    let finder = Finder::Label("Save");
    let save = finder.find(&ui.snapshot())[0];
    let destination = Finder::Label("Destination").find(&ui.snapshot())[0];
    let enter = ActionId(10);
    let down = ActionId(11);
    ui.tree.set_event_actions(
        save,
        &[
            (EventKind::PointerEnter, enter),
            (EventKind::PointerDown, down),
        ],
    );

    ui.hover(&finder, true).unwrap();
    assert!(ui.tree.pseudo_state(save).contains(PseudoState::HOVERED));
    assert!(ui.tree.pointer_capture(PointerId::Mouse).is_none());
    assert!(
        matches!(ui.take_output().actions.as_slice(), [UiAction::Trigger { action, .. }] if *action == enter)
    );
    ui.dispatch(InputEvent::PointerLeave {
        id: PointerId::Mouse,
    });
    ui.pump(Duration::ZERO).unwrap();

    ui.drag_steps(&finder, &[[8.0, 7.0], [0.0, 7.0]], true)
        .unwrap();
    assert!(matches!(
        ui.take_output().actions.as_slice(),
        [UiAction::Trigger { action: first, .. }, UiAction::Trigger { action: second, .. }]
            if (*first, *second) == (enter, down)
    ));
    assert!(
        ui.tree
            .pseudo_state(destination)
            .contains(PseudoState::HOVERED)
    );
    let frame = ui.pump(Duration::ZERO).unwrap();
    assert_eq!(frame.stats.input_events, 5);
    assert_eq!(frame.elapsed, Duration::ZERO);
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
        matches!(ui.hover(&finder, true), Err(TestError::Missed { hit: Some(id), .. }) if id == blocker)
    );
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
    ui.tree
        .set_drag_source(button, Some(DragPayload::new(kind, 1)));
    ui.tree.set_drop_target(
        container,
        Some(DropTarget {
            accepts: [kind].into_iter().collect(),
            zones: Default::default(),
            allow_ui_descendant: false,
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
    let source = r#"@fret(1)

export component Test() {
    frame(w: 100vw, h: 24px, bg: #235180) {
        text("A", w: 80px, h: 24px, font_size: 1rem, color: #ffffff)
    }
}
"#;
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

    for invalid in [0.0, -1.0, f32::NAN, f32::INFINITY] {
        assert!(matches!(
            ui.set_scale_factor(invalid),
            Err(TestError::ScaleFactor(_))
        ));
    }
    assert!(!ui.needs_paint());
    ui.set_scale_factor(2.0).unwrap();
    assert!(ui.needs_paint());
    ui.layout();
    assert_eq!(ui.tree.bounds(label), bounds);
    assert!(ui.pump(Duration::ZERO).unwrap().repainted);
    assert_eq!(ui.draw_list().glyphs()[0].key.size_px_q4, 40 * 16);
    ui.check_retained_paint().unwrap();
    ui.set_scale_factor(2.0).unwrap();
    assert!(!ui.pump(Duration::ZERO).unwrap().repainted);
}

#[test]
fn text_reshape_tracking_is_opt_in_and_flags_truncated_samples() {
    let source = r#"@fret(1)

export component Test() {
    row() {
        text &first("A", key: "first")
        text &second("B", key: "second")
    }
}
"#;
    let mut ui =
        FretTester::mount(parse_blueprint(source).unwrap(), "Test", (96.0, 64.0), &[]).unwrap();
    ui.pump(Duration::ZERO).unwrap();
    assert!(ui.reshaped_nodes().is_empty());
    assert!(!ui.reshape_tracking_overflowed());

    ui.track_text_reshapes(1);
    for (label, value) in [("first", "Different 1"), ("second", "Different 2")] {
        let id = ui.tree.find_by_key(ui.root(), label).unwrap();
        assert!(
            ui.tree
                .node_mut(id)
                .unwrap()
                .apply_property("value", &value.into())
        );
    }
    ui.pump(Duration::ZERO).unwrap();
    assert_eq!(ui.reshaped_nodes().len(), 1);
    assert!(ui.reshape_tracking_overflowed());

    ui.pump(Duration::ZERO).unwrap();
    assert!(ui.reshaped_nodes().is_empty());
    assert!(!ui.reshape_tracking_overflowed());
}

#[test]
fn env_is_available_at_mount_and_tracks_logical_viewport_and_dpi() {
    let source = r#"@fret(1)

export component Test() {
    row() {
        if ($view.w < 640px) {
            text("Compact")
        }
        if ($view.w >= 640px) {
            text("Wide")
        }
    }
}
"#;
    let mut ui = FretTester::mount_with_store(
        parse_blueprint(source).unwrap(),
        "Test",
        (639.0, 80.0),
        &[],
        DataStore::new(),
    )
    .unwrap();
    let theme = ui
        .store
        .surface_environment_path(ui.tree.id(), ui.root(), "$env.color-scheme")
        .unwrap();
    assert!(ui.store.set(theme, "dark".into()));
    assert_eq!(Finder::Label("Compact").find(&ui.snapshot()).len(), 1);
    let mut viewport = ViewportMetrics::new([640.0, 100.0]);
    viewport.safe_area.top = 4.0;
    viewport.safe_area.left = 8.0;
    ui.set_viewport(viewport);
    ui.set_scale_factor(1.5).unwrap();
    ui.pump(Duration::ZERO).unwrap();
    assert!(Finder::Label("Compact").find(&ui.snapshot()).is_empty());
    assert_eq!(Finder::Label("Wide").find(&ui.snapshot()).len(), 1);
    for (key, value) in [
        ("$env.vw", UiValue::F64(640.0)),
        ("$env.vh", UiValue::F64(100.0)),
        ("$env.safe-top", UiValue::F64(4.0)),
        ("$env.safe-left", UiValue::F64(8.0)),
        ("$env.bp", "md".into()),
        ("$env.scale", UiValue::F64(1.5)),
        ("$env.color-scheme", "dark".into()),
    ] {
        let path = ui
            .store
            .surface_environment_path(ui.tree.id(), ui.root(), key)
            .unwrap();
        assert_eq!(ui.store.origin(path), Some(PathOrigin::Token));
        assert_eq!(ui.store.get(path), Some(&value), "{key}");
    }
    assert!(!ui.needs_paint());
    assert!(ui.store.set(theme, "light".into()));
    assert!(ui.needs_paint());
    ui.pump(Duration::ZERO).unwrap();
    assert!(!ui.needs_paint());
}

#[test]
fn pump_keeps_the_inclusive_double_click_window_exact() {
    for (overrun, expect_double) in [(Duration::ZERO, true), (Duration::from_nanos(1), false)] {
        let mut ui = tester();
        ui.pump(Duration::ZERO).unwrap();
        let finder = Finder::Label("Save");
        let save = finder.find(&ui.snapshot())[0];
        let double = ActionId(10);
        ui.tree
            .set_event_actions(save, &[(EventKind::DoubleClick, double)]);
        ui.click(&finder, true).unwrap();
        ui.take_output();
        for _ in 0..10 {
            ui.pump(Duration::from_millis(50)).unwrap();
        }
        ui.pump(overrun).unwrap();
        assert_eq!(ui.tree.input_time(), ui.elapsed().as_secs_f64());
        ui.click(&finder, true).unwrap();
        let fired =
            ui.take_output().actions.iter().any(
                |action| matches!(action, UiAction::Trigger { action, .. } if *action == double),
            );
        assert_eq!(fired, expect_double);
    }
}

#[test]
fn virtual_clock_presents_animation_and_checks_idle_budget() {
    let source = SOURCE.replace(
        "skin SaveSkin {",
        r#"
keyframes fade { from { opacity: 0.25 }; to { opacity: 1.0 } }
skin SaveSkin {
    @animation(track: "fade", frames: fade, duration: 100ms, curve: .linear, phase: .enter)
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
fn pump_until_settled_steps_an_entrance_started_by_initial_placement() {
    let source = r#"@fret(1)

action settled() = "settled"

keyframes entrance {
    from {
        opacity: 0.0
    }
    to {
        opacity: 1.0
    }
}

skin PopupSkin {
    @animation(track: "entrance", frames: entrance, duration: 100ms, curve: .linear, phase: .enter)
}

export component Test() {
    stack &surface(w: 96px, h: 64px) @portal_host(space: .local, clip: .panel, modal: .local) {
        frame &opener(w: 40px, h: 20px)
        frame(w: 40px, h: 20px, skin: PopupSkin) @portal(to: &surface)
            @anchor_to(&opener, placement: .bottom_start, collision: .flip_shift) {
            on animation_end => emit settled()
        }
    }
}
"#;
    let mut ui =
        FretTester::mount(parse_blueprint(source).unwrap(), "Test", (96.0, 64.0), &[]).unwrap();
    assert!(!ui.tree.has_active_animations());
    let settled = ui.pump_until_settled().unwrap();
    assert!(!settled.motion_busy);
    assert!(settled.elapsed >= Duration::from_millis(100));
    let output = ui.take_output();
    assert!(
        matches!(output.actions.as_slice(), [UiAction::Trigger { action, .. }]
        if ui.store.action_interner().resolve(*action) == Some("settled"))
    );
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

#[test]
fn ddmin_can_keep_a_failing_partition_when_all_single_removals_pass() {
    let input = [0, 1, 2, 3, 4, 5, 6, 7];
    assert_eq!(
        ddmin(&input, |candidate| candidate == input
            || candidate == [2, 3]),
        Some(vec![2, 3])
    );
}

#[cfg(feature = "allocations")]
#[test]
fn optional_allocator_samples_actionable_work() {
    let (sum, allocations) = fret_test::measure_allocations(|| (1..=8).sum::<usize>());
    assert_eq!((sum, allocations), (36, 0));
}
