use fret_core::{
    ChangeSource, InputEvent, NavDirection, SeatId, UiTree,
    input::{ActiveInputDevice, DispatchOptions},
    layout::{LayoutPass, ViewportMetrics},
};
use fret_data::{DataStore, UiValue, parse_blueprint};

#[test]
fn tag_arguments_cannot_supply_event_handler_properties() {
    for node in [r#"button(on_click: "go")"#, r#"button(on_press: "go")"#] {
        let error = parse_blueprint(&format!("@fret(1)\nexport component Main() {{ {node}; }}"))
            .and_then(|source| source.compile(&[]))
            .unwrap_err();
        assert!(error.message.contains("unknown"), "{error}");
    }
    parse_blueprint("@fret(1)\nexport component Main() { button(arg: \"payload\"); }")
        .and_then(|source| source.compile(&[]))
        .unwrap();
}

#[test]
fn nullable_output_tracks_an_absent_component_and_its_return() {
    let source = r#"@fret(1)
extern visible: Bool
component Child() { out value: String? = "present"; }
export component Main() {
    if visible { Child &child() }
    text &result(&child.value ?? "absent")
}
"#;
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let visible = store.path("visible");
    assert!(store.set(visible, false.into()));
    let program = parse_blueprint(source).unwrap().compile(&[]).unwrap();
    let mut mount = program
        .mount(&mut tree, &mut store, "Main", Default::default())
        .unwrap();
    let label = mount.named_node("result").unwrap();
    assert_eq!(tree.text_content(label).unwrap().as_str(), "absent");
    for (present, expected) in [(true, "present"), (false, "absent")] {
        assert!(store.set(visible, present.into()));
        mount.flush(&mut tree, &mut store).unwrap();
        assert_eq!(tree.text_content(label).unwrap().as_str(), expected);
    }
    let strict = source.replace("out value: String?", "out value: String");
    let error = parse_blueprint(&strict)
        .and_then(|source| source.compile(&[]))
        .unwrap_err();
    assert!(
        error.message.contains("conditionally absent output"),
        "{error}"
    );
}

#[test]
fn cycle_through_two_child_outputs_is_rejected_when_linking() {
    let error = parse_blueprint(
        r#"@fret(1)
component Pass(input: Int) { out value: Int = input; }
export component Main() {
    Pass &left(input: &right.value)
    Pass &right(input: &left.value)
}
"#,
    )
    .and_then(|source| source.compile(&[]))
    .unwrap_err();
    assert!(
        error.message.contains("cyclic") && error.message.contains("output"),
        "{error}"
    );
}

#[test]
fn a_components_output_cannot_feed_its_own_presence() {
    let error = parse_blueprint(
        r#"@fret(1)
component Child() { out visible: Bool? = true; }
export component Main() {
    computed show: Bool = &child.visible ?? true
    if show { Child &child() }
}
"#,
    )
    .and_then(|source| source.compile(&[]))
    .unwrap_err();
    assert!(
        error.message.contains("cyclic") && error.message.contains("output"),
        "{error}"
    );
}

#[test]
fn focus_links_use_lexical_node_refs_and_explicit_blocks() {
    let source = r#"@fret(1)
export component Main() {
    row {
        button &target(w: 24px, h: 24px)
        button &start(w: 24px, h: 24px) @focus(up: &target, left: .block)
    }
}
"#;
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let program = parse_blueprint(source).unwrap().compile(&[]).unwrap();
    let mount = program
        .mount(&mut tree, &mut store, "Main", Default::default())
        .unwrap();
    let surface = mount.root();
    let start = mount.named_node("start").unwrap();
    let target = mount.named_node("target").unwrap();
    tree.layout(LayoutPass::new(ViewportMetrics::new([120.0, 80.0])));
    for button in [start, target] {
        tree.set_control_focus_mode(button, Some(fret_core::FocusMode::All));
    }
    assert!(tree.set_focus_for_seat(surface, SeatId::PRIMARY, start));
    for (direction, expected) in [(NavDirection::Left, start), (NavDirection::Up, target)] {
        let response = tree.dispatch(
            surface,
            InputEvent::Navigate {
                direction,
                device: ActiveInputDevice::Gamepad,
                seat: SeatId::PRIMARY,
            },
            DispatchOptions::default(),
        );
        assert!(response.consumed);
        assert_eq!(tree.focused(), Some(expected));
    }
    for (replacement, phase) in [("&unknown", "NodeRef"), ("\"#target\"", "NodeRef")] {
        let invalid = source.replace("&target, left", &format!("{replacement}, left"));
        let error = parse_blueprint(&invalid)
            .and_then(|source| source.compile(&[]))
            .unwrap_err();
        assert!(error.message.contains(phase), "{error}");
    }
}

#[test]
fn template_event_preserves_lexical_payload_origin_and_type() {
    let source = r#"@fret(1)
struct Request { key: RowKey; }
action report(RowKey) = "report"
component Trigger() {
    event close(Request)
    button &close { on click => emit self::close({ key: 42u64 }) }
}
export component Main() { Trigger &close() { on close(request) => emit report(request.key) } }
"#;
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let program = parse_blueprint(source).unwrap().compile(&[]).unwrap();
    let mount = program
        .mount(&mut tree, &mut store, "Main", Default::default())
        .unwrap();
    let button = mount.named_node("close").unwrap();
    assert!(tree.trigger(
        button,
        &fret_core::EventKind::Click,
        ChangeSource::Programmatic
    ));
    assert!(
        matches!(store.publish_frame(&mut tree, []).unwrap().into_actions().collect::<Vec<_>>().as_slice(),
        [fret_core::UiAction::Trigger { source, payload: Some(UiValue::U64(42)), .. }] if *source == button)
    );

    let wrong = source.replace("action report(RowKey)", "action report(Bool)");
    let error = parse_blueprint(&wrong)
        .and_then(|source| source.compile(&[]))
        .unwrap_err();
    assert!(error.message.starts_with("E205:"), "{error}");
    let unknown = source.replace("request.key", "request.missing");
    let error = parse_blueprint(&unknown)
        .and_then(|source| source.compile(&[]))
        .unwrap_err();
    assert!(error.message.contains("unknown field `missing`"), "{error}");
}

#[test]
fn a_reloaded_event_route_retires_armed_and_queued_requests() {
    let source = r#"@fret(1)
action report(String) = "report"
export component Main() { button &run { on click => emit report("before") } }
"#;
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mut mount = fret_data::patch::mount_blueprint(
        &mut tree,
        &mut store,
        parse_blueprint(source).unwrap(),
        "Main",
        None,
    )
    .unwrap();
    let button = mount.named_node("run").unwrap();
    let event = fret_core::EventKind::Click;
    let old = mount.event_route(&tree, button, &event).unwrap();
    assert!(tree.trigger(button, &event, ChangeSource::Programmatic));
    let replacement = parse_blueprint(&source.replace("before", "after")).unwrap();
    fret_data::patch::patch_blueprint(&mut tree, &mut store, &mut mount, replacement).unwrap();
    assert!(
        store
            .publish_frame(&mut tree, [])
            .unwrap()
            .actions
            .is_empty()
    );
    assert_eq!(mount.named_node("run"), Some(button));
    let current = mount.event_route(&tree, button, &event).unwrap();
    assert_ne!(old, current);
    let input = fret_core::input::AuthoredEventInput {
        source_kind: ChangeSource::Programmatic,
        seat: SeatId::PRIMARY,
        surface: tree.surface_origin(mount.root()),
        tx: fret_core::TransactionId::allocate(),
        point: None,
        command_context: None,
        payload: None,
    };
    assert!(!old.dispatch(&mut tree, button, button, &event, input));
    assert!(tree.trigger(button, &event, ChangeSource::Programmatic));
    let actions = store
        .publish_frame(&mut tree, [])
        .unwrap()
        .into_actions()
        .collect::<Vec<_>>();
    assert!(
        matches!(actions.as_slice(), [fret_core::UiAction::Trigger { payload: Some(value), .. }] if value.as_str() == Some("after")),
        "{actions:?}"
    );
}
