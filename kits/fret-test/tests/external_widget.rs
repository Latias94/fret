#[path = "support/curve_editor.rs"]
mod curve_editor;
mod support;

use std::time::Duration;

use fret_core::{
    ChangeSource, CueId, CueTrigger, EditPhase, HapticKind, InputEvent, InputResponse, KeyCode,
    KeyStroke, NavDirection, NodeId, PointerButton, PointerId, PseudoState, UiTree,
    input::{PointerCapture, PointerPhase},
    semantics::{SemanticActionRequest, SemanticsActions as A, SemanticsNumeric},
};
use fret_data::{
    DataStore, PathKey, parse_blueprint,
    patch::{MountDelta, MountOptions},
};
use fret_render::{DrawCmd, MaterialId};
use fret_test::{Finder, FretTester, check_a11y_invariants};

use curve_editor::CurveEditor;
use support::{DRAG_NUMBER_TAG, DragNumber, center, key, number_edits};

const NUMBER_SOURCE: &str = r#"@fret(1)

export component Main() {
    col &panel(w: 120px, h: 72px) {
        external_drag_number &exposure(caption: "Exposure", w: 100px, h: 28px)
    }
}
"#;
const MOUSE: PointerId = PointerId::Mouse;
const DOWN: PointerPhase = PointerPhase::Down(PointerButton::Primary);
const UP: PointerPhase = PointerPhase::Up(PointerButton::Primary);
const OUTSIDE: [f32; 2] = [240.0, 90.0];

fn number_fixture(source: &str) -> (FretTester, DragNumber, PathKey<f64>) {
    let mut store = DataStore::new();
    let path = store.key::<f64>("editor.exposure");
    let _ = store.set_typed(path, 10.0);
    let mut number = DragNumber::new(path.id(), store.get_typed(path).unwrap());
    let mut ui = FretTester::mount_with_options(
        parse_blueprint(source).unwrap(),
        "Main",
        (120.0, 72.0),
        &[DRAG_NUMBER_TAG],
        store,
        MountOptions {
            track_changes: true,
            ..Default::default()
        },
    )
    .unwrap();
    assert!(
        sync_number(&mut ui, &mut number)
            .spawned
            .contains(&ui.tree.parent(number.field()).unwrap())
    );
    ui.pump(Duration::ZERO).unwrap();
    (ui, number, path)
}

fn sync_number(ui: &mut FretTester, number: &mut DragNumber) -> MountDelta {
    ui.sync_mount(|tree, store, mount, delta| {
        number.sync_mount(tree, store, mount, &delta);
        delta
    })
    .unwrap()
}

fn number_input(ui: &mut FretTester, number: &mut DragNumber, event: InputEvent) -> InputResponse {
    let now = ui.elapsed();
    ui.dispatch_with(event, |tree, event, response| {
        number.input(tree, event, response, now);
    })
}

fn number_click(ui: &mut FretTester, number: &mut DragNumber) {
    let point = center(&ui.tree, number.field());
    for phase in [DOWN, UP] {
        assert_eq!(
            number_input(ui, number, phase.at(MOUSE, point)).target,
            Some(number.field())
        );
    }
}

fn numeric(ui: &FretTester, node: NodeId) -> SemanticsNumeric {
    ui.tree.semantic_node(node).unwrap().numeric.unwrap()
}

#[test]
fn drag_number_locks_on_press_and_coalesces_outside_updates_into_one_undo() {
    let (mut ui, mut number, path) = number_fixture(NUMBER_SOURCE);
    let field = number.field();
    let point = center(&ui.tree, field);
    let press = number_input(&mut ui, &mut number, DOWN.at(MOUSE, point));
    assert!(press.consumed);
    assert_eq!(press.target, Some(field));
    assert_eq!(press.pointer_lock, Some(true));
    assert_eq!(
        ui.tree.pointer_capture(MOUSE),
        Some(PointerCapture {
            id: MOUSE,
            button: PointerButton::Primary,
            target: field,
            pointer_lock: true,
            cancel_on_escape: true,
        })
    );
    assert_eq!(ui.tree.hit_test(ui.root(), [OUTSIDE[0], OUTSIDE[1]]), None);
    for (dx, value) in [(8.0, 14.0), (4.0, 16.0)] {
        // A locked host can report the same absolute coordinates for successive relative deltas.
        let response = number_input(
            &mut ui,
            &mut number,
            PointerPhase::Move([dx, 0.0]).at(MOUSE, OUTSIDE),
        );
        assert_eq!(response.target, Some(field));
        assert_eq!(numeric(&ui, field).value, value);
    }
    let up = number_input(&mut ui, &mut number, UP.at(MOUSE, OUTSIDE));
    assert!(up.consumed);
    assert_eq!(up.target, Some(field));
    assert_eq!(up.pointer_lock, Some(false));
    assert_eq!(ui.tree.pointer_capture(MOUSE), None);
    assert_eq!(ui.pump(Duration::ZERO).unwrap().stats.input_events, 4);
    ui.check_retained_paint().unwrap();

    use EditPhase::{Begin, Commit, Live};
    let output = ui.take_output();
    let edits = number_edits(&output.actions, field, path.id(), ChangeSource::Mouse);
    assert_eq!(
        edits,
        [(Begin, 10.0), (Live, 14.0), (Live, 16.0), (Commit, 16.0)]
    );
    let [cue] = output.cues.as_slice() else {
        panic!("expected one scrub cue, got {:?}", output.cues);
    };
    assert_eq!(cue.source, field);
    assert_eq!(cue.trigger, CueTrigger::Click);
    assert_eq!(cue.cue, CueId("editor/number".into()));
    assert_eq!(cue.haptic, HapticKind::Light);
    assert_eq!(cue.source_kind, ChangeSource::Mouse);
    assert_eq!(
        (cue.seat, cue.screen_pos),
        (fret_core::SeatId::PRIMARY, OUTSIDE)
    );

    let mut before = None;
    let mut undo = Vec::new();
    for (phase, value) in edits {
        match phase {
            Begin => before = ui.store.get_typed(path),
            Live => {
                let _ = ui.store.set_typed(path, value);
            }
            Commit => {
                undo.push(before.take().unwrap());
                let _ = ui.store.set_typed(path, value);
            }
            EditPhase::Cancel => unreachable!(),
        };
    }
    assert_eq!(ui.store.get_typed(path), Some(16.0));
    assert_eq!(undo, [10.0]);
    let _ = ui.store.set_typed(path, undo.pop().unwrap());
    assert_eq!(ui.store.get_typed(path), Some(10.0));
}

#[test]
fn escape_pointer_cancel_and_window_blur_restore_the_drag_origin() {
    for cancel in [
        key(KeyCode::Escape),
        InputEvent::PointerCancel { id: MOUSE },
        InputEvent::WindowFocus(false),
    ] {
        let (mut ui, mut number, path) = number_fixture(NUMBER_SOURCE);
        let field = number.field();
        let point = center(&ui.tree, field);
        number_input(&mut ui, &mut number, DOWN.at(MOUSE, point));
        number_input(
            &mut ui,
            &mut number,
            PointerPhase::Move([8.0, 0.0]).at(MOUSE, OUTSIDE),
        );
        assert_eq!(numeric(&ui, field).value, 14.0);
        let response = number_input(&mut ui, &mut number, cancel);
        assert_eq!(response.pointer_lock, Some(false));
        assert_eq!(ui.tree.pointer_capture(MOUSE), None);
        assert_eq!(numeric(&ui, field).value, 10.0);
        assert_eq!(
            ui.tree.semantic_node(field).unwrap().value.as_deref(),
            Some("10")
        );
        let after = number_input(&mut ui, &mut number, UP.at(MOUSE, point));
        assert!(after.consumed);
        assert_eq!(after.target, None);
        let output = ui.take_output();
        assert_eq!(
            number_edits(&output.actions, field, path.id(), ChangeSource::Mouse),
            [
                (EditPhase::Begin, 10.0),
                (EditPhase::Live, 14.0),
                (EditPhase::Cancel, 10.0),
            ]
        );
        assert!(output.cues.is_empty());
    }
}

#[test]
fn double_click_and_enter_use_inline_core_text_editing() {
    let (mut ui, mut number, path) = number_fixture(NUMBER_SOURCE);
    let field = number.field();
    number_click(&mut ui, &mut number);
    assert!(!ui.tree.is_text_editing(field));
    ui.pump(Duration::from_millis(350)).unwrap();
    number_click(&mut ui, &mut number);
    assert!(!ui.tree.is_text_editing(field));
    ui.pump(Duration::from_millis(90)).unwrap();
    number_click(&mut ui, &mut number);
    assert_eq!(ui.ime_query().unwrap().node, field);
    assert_eq!(ui.tree.copy_selection(ui.root()), Some("10"));
    number_input(&mut ui, &mut number, InputEvent::TextCommit("22.5".into()));
    number_input(&mut ui, &mut number, key(KeyCode::Enter));
    assert!(!ui.tree.is_text_editing(field));
    assert_eq!(numeric(&ui, field).value, 22.5);
    assert_eq!(
        number_edits(
            &ui.take_output().actions,
            field,
            path.id(),
            ChangeSource::Keyboard
        ),
        [(EditPhase::Commit, 22.5)]
    );

    for (draft, exit) in [("12", KeyCode::Escape), ("invalid", KeyCode::Enter)] {
        assert!(number_input(&mut ui, &mut number, key(KeyCode::Enter)).consumed);
        assert!(ui.tree.is_text_editing(field));
        assert_eq!(ui.tree.copy_selection(ui.root()), Some("22.5"));
        number_input(&mut ui, &mut number, InputEvent::TextCommit(draft.into()));
        number_input(&mut ui, &mut number, key(exit));
        assert!(!ui.tree.is_text_editing(field));
        assert_eq!(
            ui.tree.semantic_node(field).unwrap().value.as_deref(),
            Some("22.5")
        );
        assert!(ui.take_output().actions.is_empty());
    }
}

#[test]
fn numeric_semantic_requests_require_the_exact_enabled_target() {
    let (mut ui, mut number, path) = number_fixture(NUMBER_SOURCE);
    let field = number.field();
    let root = ui.root();
    let parent = ui.tree.parent(field).unwrap();
    let act = |number: &mut DragNumber, tree: &mut UiTree, target, action, numeric| {
        let request = SemanticActionRequest::new(tree, target, action, numeric);
        number.semantic_action(tree, root, request)
    };
    assert_eq!(
        numeric(&ui, field),
        SemanticsNumeric {
            value: 10.0,
            min: 0.0,
            max: 100.0,
            step: 0.5
        }
    );
    assert!(!act(&mut number, &mut ui.tree, parent, A::INCREMENT, None));
    for data in [None, Some(f64::NAN), Some(f64::INFINITY)] {
        assert!(!act(&mut number, &mut ui.tree, field, A::SET_VALUE, data));
    }
    ui.tree
        .set_pseudo_state(parent, PseudoState::DISABLED, true);
    assert!(!act(&mut number, &mut ui.tree, field, A::DECREMENT, None));
    ui.tree
        .set_pseudo_state(parent, PseudoState::DISABLED, false);
    assert!(ui.take_output().actions.is_empty());

    for (action, data, value) in [
        (A::INCREMENT, None, 10.5),
        (A::DECREMENT, None, 10.0),
        (A::SET_VALUE, Some(200.0), 100.0),
    ] {
        assert!(act(&mut number, &mut ui.tree, field, action, data));
        assert_eq!(numeric(&ui, field).value, value);
        let output = ui.take_output();
        assert_eq!(
            number_edits(
                &output.actions,
                field,
                path.id(),
                ChangeSource::Programmatic
            ),
            [(EditPhase::Commit, value)]
        );
        assert!(output.cues.is_empty());
    }
    assert_eq!(ui.tree.focused(), None);
    assert!(act(&mut number, &mut ui.tree, field, A::ACTIVATE, None));
    assert_eq!(ui.ime_query().unwrap().node, field);
    assert!(ui.take_output().actions.is_empty());
    check_a11y_invariants(&ui.snapshot()).unwrap();
}

#[test]
fn keyed_custom_tag_reload_keeps_the_active_scrub_and_ime_draft() {
    let (mut ui, mut number, path) = number_fixture(NUMBER_SOURCE);
    let field = number.field();
    let anchor = ui.tree.parent(field).unwrap();
    let point = center(&ui.tree, field);
    number_input(&mut ui, &mut number, DOWN.at(MOUSE, point));
    number_input(
        &mut ui,
        &mut number,
        PointerPhase::Move([8.0, 0.0]).at(MOUSE, OUTSIDE),
    );
    let changed = NUMBER_SOURCE
        .replace(
            "        external_drag_number",
            "        text(\"Added\", h: 16px)\n        external_drag_number",
        )
        .replace("caption: \"Exposure\"", "caption: \"Gain\"");
    ui.reload(parse_blueprint(&changed).unwrap()).unwrap();
    let delta = sync_number(&mut ui, &mut number);
    assert!(delta.props_changed.contains(&anchor));
    assert!(!delta.sessions_reset.contains(&anchor));
    assert_eq!(number.field(), field);
    assert_eq!(ui.tree.children(anchor), [field]);
    assert_eq!(ui.tree.focused(), Some(field));
    assert_eq!(ui.tree.pointer_capture(MOUSE).unwrap().target, field);
    assert_eq!(Finder::Label("Gain").find(&ui.snapshot()), [field]);
    number_input(
        &mut ui,
        &mut number,
        PointerPhase::Move([4.0, 0.0]).at(MOUSE, OUTSIDE),
    );
    assert_eq!(
        number_input(&mut ui, &mut number, UP.at(MOUSE, OUTSIDE)).pointer_lock,
        Some(false)
    );
    assert_eq!(
        number_edits(
            &ui.take_output().actions,
            field,
            path.id(),
            ChangeSource::Mouse
        ),
        [
            (EditPhase::Begin, 10.0),
            (EditPhase::Live, 14.0),
            (EditPhase::Live, 16.0),
            (EditPhase::Commit, 16.0),
        ]
    );

    number_input(&mut ui, &mut number, key(KeyCode::Enter));
    number_input(
        &mut ui,
        &mut number,
        InputEvent::ImePreedit {
            text: "２０".into(),
            selection_utf16: Some(fret_core::Utf16Range::new(2, 2)),
        },
    );
    assert_eq!(
        ui.tree.marked_range_utf16(field),
        Some(fret_core::Utf16Range::new(0, 2))
    );
    ui.reload(parse_blueprint(&changed.replace("Gain", "Exposure gain")).unwrap())
        .unwrap();
    assert!(
        !sync_number(&mut ui, &mut number)
            .sessions_reset
            .contains(&anchor)
    );
    ui.pump(Duration::ZERO).unwrap();
    assert_eq!(ui.tree.focused(), Some(field));
    assert_eq!(
        ui.tree.marked_range_utf16(field),
        Some(fret_core::Utf16Range::new(0, 2))
    );
    assert_eq!(ui.tree.text_edit(field).unwrap().draft(), "２０");
    number_input(&mut ui, &mut number, InputEvent::TextCommit("20".into()));
    assert!(number_input(&mut ui, &mut number, key(KeyCode::Enter)).ime_owned);
    assert!(ui.take_output().actions.is_empty());
    let stroke = KeyStroke::logical(KeyCode::Enter, Default::default());
    assert!(number_input(&mut ui, &mut number, InputEvent::KeyUp { stroke }).ime_owned);
    number_input(&mut ui, &mut number, key(KeyCode::Enter));
    assert_eq!(
        number_edits(
            &ui.take_output().actions,
            field,
            path.id(),
            ChangeSource::Keyboard
        ),
        [(EditPhase::Commit, 20.0)]
    );
}

#[test]
fn replacing_an_anonymous_widget_cancels_the_external_edit_session() {
    let source = NUMBER_SOURCE.replace(" &exposure", "");
    let (mut ui, mut number, path) = number_fixture(&source);
    let field = number.field();
    let anchor = ui.tree.parent(field).unwrap();
    let point = center(&ui.tree, field);
    number_input(&mut ui, &mut number, DOWN.at(MOUSE, point));
    number_input(
        &mut ui,
        &mut number,
        PointerPhase::Move([8.0, 0.0]).at(MOUSE, OUTSIDE),
    );

    let caption_changed = source.replace("Exposure", "Gain");
    ui.reload(parse_blueprint(&caption_changed).unwrap())
        .unwrap();
    let delta = sync_number(&mut ui, &mut number);
    assert!(delta.props_changed.contains(&anchor));
    assert!(!delta.sessions_reset.contains(&anchor));
    assert_eq!(number.field(), field);
    assert_eq!(ui.tree.children(anchor), [field]);
    assert_eq!(ui.tree.pointer_capture(MOUSE).unwrap().target, field);
    assert_eq!(Finder::Label("Gain").find(&ui.snapshot()), [field]);
    assert_eq!(numeric(&ui, field).value, 14.0);

    let replacement = r#"@fret(1)

component OpacityField() {
    external_drag_number(caption: "Opacity", w: 100px, h: 28px)
}

export component Main() {
    col &panel(w: 120px, h: 72px) {
        OpacityField()
    }
}
"#;
    ui.reload(parse_blueprint(replacement).unwrap()).unwrap();
    let delta = sync_number(&mut ui, &mut number);
    let new_field = number.field();
    let new_anchor = ui.tree.parent(new_field).unwrap();
    assert!(delta.removed.contains(&anchor));
    assert!(delta.spawned.contains(&new_anchor));
    assert!(ui.tree.kind(field).is_none());
    assert_ne!(new_field, field);
    assert_eq!(ui.tree.children(new_anchor), [new_field]);
    assert_eq!(ui.tree.focused(), None);
    assert_eq!(ui.tree.pointer_capture(MOUSE), None);
    assert_eq!(ui.tree.take_pointer_lock_request(), Some(false));
    assert_eq!(Finder::Label("Opacity").find(&ui.snapshot()), [new_field]);
    assert_eq!(numeric(&ui, new_field).value, 10.0);
    number_input(&mut ui, &mut number, UP.at(MOUSE, point));
    assert_eq!(
        number_edits(
            &ui.take_output().actions,
            field,
            path.id(),
            ChangeSource::Mouse
        ),
        [
            (EditPhase::Begin, 10.0),
            (EditPhase::Live, 14.0),
            (EditPhase::Cancel, 10.0),
        ]
    );
}

fn curve_fixture(material: MaterialId) -> (FretTester, CurveEditor) {
    let source = r#"@fret(1)

export component Main() {
    col(w: 120px, h: 96px) {
        host_slot &curve(key: "curve", w: 96px, h: 64px)
        button &peer(key: "peer", a11y_label: "Peer", w: 96px, h: 24px)
    }
}
"#;
    let mut ui =
        FretTester::mount(parse_blueprint(source).unwrap(), "Main", (120.0, 96.0), &[]).unwrap();
    let slot = ui.mounted().unwrap().host_slot("curve").unwrap();
    let curve = CurveEditor::mount(&mut ui.tree, slot, material);
    ui.pump(Duration::ZERO).unwrap();
    (ui, curve)
}

fn curve_input(ui: &mut FretTester, curve: &mut CurveEditor, event: InputEvent) -> InputResponse {
    ui.dispatch_with(event, |tree, event, response| {
        curve.input(tree, event, response)
    })
}

fn curve_parameters(ui: &FretTester, material: MaterialId) -> [f32; 7] {
    let mut commands = ui
        .draw_list()
        .commands()
        .iter()
        .filter_map(|cmd| match cmd {
            DrawCmd::CustomMaterial {
                material: id,
                payload,
                vertex_count,
                ..
            } if *id == material => {
                let bytes = ui.draw_list().material_payload(*payload).unwrap();
                assert_eq!((bytes.len(), *vertex_count), (28, 4));
                Some(std::array::from_fn(|index| {
                    f32::from_ne_bytes(bytes[index * 4..(index + 1) * 4].try_into().unwrap())
                }))
            }
            _ => None,
        });
    let parameters = commands.next().expect("curve material draw");
    assert!(commands.next().is_none());
    parameters
}

#[test]
fn curve_editor_hits_individual_points_and_keeps_keyboard_nudges_local() {
    let material = MaterialId(9);
    let (mut ui, mut curve) = curve_fixture(material);
    let field = curve.node;
    let bounds = ui.tree.visual_bounds(field).unwrap();
    assert_eq!((bounds.width, bounds.height), (96.0, 64.0));
    let point = |dx, dy| [bounds.x + dx, bounds.y + dy];
    assert_eq!(
        curve_parameters(&ui, material),
        [0.125, 0.25, 0.5, 0.75, 0.875, 0.5, 0.0]
    );

    let blank = point(8.0, 8.0);
    assert_eq!(
        curve_input(&mut ui, &mut curve, DOWN.at(MOUSE, blank)).target,
        Some(field)
    );
    assert!(!ui.tree.pointer_capture(MOUSE).unwrap().cancel_on_escape);
    curve_input(&mut ui, &mut curve, UP.at(MOUSE, blank));

    let middle = point(48.0, 16.0);
    let response = curve_input(&mut ui, &mut curve, DOWN.at(MOUSE, middle));
    assert_eq!(response.target, Some(field));
    assert_eq!(response.pointer_lock, None);
    assert!(ui.tree.pointer_capture(MOUSE).unwrap().cancel_on_escape);
    assert_eq!(numeric(&ui, field).value, 0.75);
    let outside = point(170.0, -24.0);
    let response = curve_input(
        &mut ui,
        &mut curve,
        PointerPhase::Move([122.0, -40.0]).at(MOUSE, outside),
    );
    assert_eq!(response.target, Some(field));
    assert_eq!(numeric(&ui, field).value, 1.0);
    ui.pump(Duration::ZERO).unwrap();
    assert_eq!(
        curve_parameters(&ui, material),
        [0.125, 0.25, 1.0, 1.0, 0.875, 0.5, 1.0]
    );
    ui.check_retained_paint().unwrap();

    assert!(curve_input(&mut ui, &mut curve, key(KeyCode::Escape)).consumed);
    assert_eq!(ui.tree.pointer_capture(MOUSE), None);
    curve_input(&mut ui, &mut curve, UP.at(MOUSE, outside));
    assert_eq!(numeric(&ui, field).value, 0.75);
    assert!(curve_input(&mut ui, &mut curve, key(KeyCode::Arrow(NavDirection::Down))).consumed);
    assert!(curve_input(&mut ui, &mut curve, key(KeyCode::Arrow(NavDirection::Left))).consumed);
    assert_eq!(ui.tree.focused(), Some(field));
    assert_eq!(
        ui.tree.semantic_node(field).unwrap().value.as_deref(),
        Some("Point 2 of 3, X 0.375, Y 0.625")
    );
    ui.pump(Duration::ZERO).unwrap();
    assert_eq!(
        curve_parameters(&ui, material),
        [0.125, 0.25, 0.375, 0.625, 0.875, 0.5, 1.0]
    );

    let last = point(84.0, 32.0);
    curve_input(&mut ui, &mut curve, DOWN.at(MOUSE, last));
    let end = point(-12.0, 90.0);
    assert_eq!(
        curve_input(&mut ui, &mut curve, UP.at(MOUSE, end)).target,
        Some(field)
    );
    assert_eq!(numeric(&ui, field).value, 0.0);
    assert_eq!(ui.tree.pointer_capture(MOUSE), None);
    let [peer] = Finder::Key("peer").find(&ui.snapshot()).try_into().unwrap();
    let peer_point = center(&ui.tree, peer);
    for phase in [DOWN, UP] {
        curve_input(&mut ui, &mut curve, phase.at(MOUSE, peer_point));
    }
    assert_eq!(ui.tree.focused(), Some(peer));
    curve_input(
        &mut ui,
        &mut curve,
        key(KeyCode::Arrow(NavDirection::Right)),
    );
    ui.pump(Duration::ZERO).unwrap();
    assert_eq!(
        curve_parameters(&ui, material),
        [0.125, 0.25, 0.375, 0.625, 0.0, 0.0, 2.0]
    );
    assert!(ui.take_output().actions.is_empty());
    check_a11y_invariants(&ui.snapshot()).unwrap();
}

#[test]
fn curve_editor_handles_all_diagonal_navigation_without_moving_focus() {
    let (mut ui, mut curve) = curve_fixture(MaterialId(9));
    let field = curve.node;
    assert!(ui.tree.set_focus_in(ui.root(), field));
    for (direction, value) in [
        (NavDirection::UpRight, "Point 1 of 3, X 0.250, Y 0.375"),
        (NavDirection::DownRight, "Point 1 of 3, X 0.375, Y 0.250"),
        (NavDirection::DownLeft, "Point 1 of 3, X 0.250, Y 0.125"),
        (NavDirection::UpLeft, "Point 1 of 3, X 0.125, Y 0.250"),
    ] {
        let response = curve_input(
            &mut ui,
            &mut curve,
            InputEvent::Navigate {
                direction,
                device: fret_core::ActiveInputDevice::Gamepad,
                seat: fret_core::SeatId::PRIMARY,
            },
        );
        assert!(response.consumed);
        assert_eq!(ui.tree.focused(), Some(field));
        assert_eq!(
            ui.tree.semantic_node(field).unwrap().value.as_deref(),
            Some(value)
        );
    }
}

#[cfg(feature = "golden")]
#[test]
fn curve_shader_renders_the_bezier_and_its_control_handles() {
    let mut renderer = fret_test::golden::GoldenRenderer::new().unwrap();
    let material = renderer.register_quad_material(
        "@external/curve-editor",
        include_str!("fixtures/curve_editor.wgsl"),
    );
    let (mut ui, mut curve) = curve_fixture(material);
    let capture = renderer.capture(&ui, [120, 96]).unwrap();
    assert_eq!(capture.stats.custom_materials, 1);
    let bounds = ui.tree.visual_bounds(curve.node).unwrap();
    let pixel = |x, y| {
        capture
            .image
            .pixel(bounds.x as u32 + x, bounds.y as u32 + y)
            .unwrap()
    };
    assert!(pixel(48, 16)[3] > 240, "middle control handle");
    assert!(pixel(48, 28)[3] > 240, "quadratic midpoint");
    assert_eq!(pixel(48, 6), [0; 4]);

    let local = |y| [bounds.x + 48.0, bounds.y + y];
    curve_input(&mut ui, &mut curve, DOWN.at(MOUSE, local(16.0)));
    curve_input(
        &mut ui,
        &mut curve,
        PointerPhase::Move([0.0, 28.0]).at(MOUSE, local(44.0)),
    );
    curve_input(&mut ui, &mut curve, UP.at(MOUSE, local(44.0)));
    ui.pump(Duration::ZERO).unwrap();
    let capture = renderer.capture(&ui, [120, 96]).unwrap();
    let pixel = |y| {
        capture
            .image
            .pixel(bounds.x as u32 + 48, bounds.y as u32 + y)
            .unwrap()
    };
    assert_eq!(pixel(16), [0; 4]);
    assert!(pixel(44)[3] > 240, "moved control handle");
}

#[test]
fn secondary_press_cancels_an_external_scrub_without_widget_dependencies() {
    let (mut ui, mut number, path) = number_fixture(NUMBER_SOURCE);
    let field = number.field();
    let [x, y] = center(&ui.tree, field);
    number_input(&mut ui, &mut number, DOWN.at(MOUSE, [x, y]));
    let moved = [x + 8.0, y];
    number_input(
        &mut ui,
        &mut number,
        PointerPhase::Move([8.0, 0.0]).at(MOUSE, moved),
    );
    assert_eq!(numeric(&ui, field).value, 14.0);
    let cancel = number_input(
        &mut ui,
        &mut number,
        PointerPhase::Down(PointerButton::Secondary).at(MOUSE, moved),
    );
    assert!(cancel.consumed);
    assert_eq!(cancel.pointer_lock, Some(false));
    assert!(ui.tree.pointer_capture(MOUSE).is_none());
    number_input(&mut ui, &mut number, UP.at(MOUSE, moved));
    assert_eq!(numeric(&ui, field).value, 10.0);
    let output = ui.take_output();
    assert_eq!(
        number_edits(&output.actions, field, path.id(), ChangeSource::Mouse),
        [
            (EditPhase::Begin, 10.0),
            (EditPhase::Live, 14.0),
            (EditPhase::Cancel, 10.0)
        ]
    );
}
