use fret_core::{
    ChangeSource, InputEvent, NavDirection, NodeKind, SeatId, UiTree,
    input::{ActiveInputDevice, DispatchOptions},
    layout::{LayoutPass, ViewportMetrics},
};
use fret_data::{DataStore, UiValue, parse_native_blueprint};

#[test]
fn native_tag_arguments_cannot_supply_legacy_action_properties() {
    for node in [r#"button(arg: "payload")"#, r#"button { on-click: "go"; }"#] {
        let error = parse_native_blueprint(&format!("@fret(1)\ntemplate Main {{ {node}; }}"))
            .and_then(|source| source.compile(&[]))
            .unwrap_err();
        assert!(
            error.message.contains("event properties are unavailable"),
            "{error}"
        );
    }
}

#[test]
fn nullable_output_tracks_an_absent_component_and_its_return() {
    let source = r#"@fret(1)
extern visible: Bool
template Child { out value: String? = "present"; }
template Main {
    if (visible) { Child &child; }
    text &result { key: "result"; value: &child.value ?? "absent"; }
}
"#;
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let visible = store.path("visible");
    assert!(store.set(visible, false.into()));
    let program = parse_native_blueprint(source)
        .unwrap()
        .compile(&[])
        .unwrap();
    let mut mount = program
        .mount(&mut tree, &mut store, "Main", Default::default())
        .unwrap();
    let label = tree.find_by_key(mount.root(), "result").unwrap();
    assert_eq!(tree.kind(label), Some(&NodeKind::Text("absent".into())));
    for (present, expected) in [(true, "present"), (false, "absent")] {
        assert!(store.set(visible, present.into()));
        mount.flush(&mut tree, &mut store).unwrap();
        assert_eq!(tree.kind(label), Some(&NodeKind::Text(expected.into())));
    }
    let strict = source.replace("out value: String?", "out value: String");
    let error = parse_native_blueprint(&strict)
        .unwrap()
        .compile(&[])
        .unwrap_err();
    assert!(
        error.message.contains("conditionally absent output"),
        "{error}"
    );
}

#[test]
fn cycle_through_two_child_outputs_is_rejected_when_linking() {
    let error = parse_native_blueprint(
        r#"@fret(1)
template Pass { param input: Int; out value: Int = input; }
template Main {
    Pass &left(input: &right.value)
    Pass &right(input: &left.value)
}
"#,
    )
    .unwrap()
    .compile(&[])
    .unwrap_err();
    assert!(
        error.message.contains("cyclic") && error.message.contains("output"),
        "{error}"
    );
}

#[test]
fn a_components_output_cannot_feed_its_own_presence() {
    let error = parse_native_blueprint(
        r#"@fret(1)
template Child { out visible: Bool? = true; }
template Main {
    computed show: Bool = &child.visible ?? true
    if (show) { Child &child; }
}
"#,
    )
    .unwrap()
    .compile(&[])
    .unwrap_err();
    assert!(
        error.message.contains("cyclic") && error.message.contains("output"),
        "{error}"
    );
}

#[test]
fn focus_links_use_lexical_node_refs_and_explicit_blocks() {
    let source = r#"@fret(1)
template Main {
    row {
        button &target { key: "target"; width: 24px; height: 24px; }
        button &start {
            key: "start"; width: 24px; height: 24px;
            @focus { up: &target; left: block; }
        }
    }
}
"#;
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let program = parse_native_blueprint(source)
        .unwrap()
        .compile(&[])
        .unwrap();
    let mount = program
        .mount(&mut tree, &mut store, "Main", Default::default())
        .unwrap();
    let surface = mount.root();
    let start = tree.find_by_key(surface, "start").unwrap();
    let target = tree.find_by_key(surface, "target").unwrap();
    tree.layout(LayoutPass::new(ViewportMetrics::new([120.0, 80.0])));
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
    for (replacement, phase) in [
        ("&unknown", "NodeRef"),
        ("\"#target\"", "unexpected contextual keyword"),
    ] {
        let invalid = source.replace("&target; left", &format!("{replacement}; left"));
        let error = parse_native_blueprint(&invalid)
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
template Button {
    event close(Request)
    button { key: "close"; on click => emit self::close({ key: 42u64 }); }
}
template Main { Button { on close(request) => emit report(request.key); } }
"#;
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let program = parse_native_blueprint(source)
        .unwrap()
        .compile(&[])
        .unwrap();
    let mount = program
        .mount(&mut tree, &mut store, "Main", Default::default())
        .unwrap();
    let button = tree.find_by_key(mount.root(), "close").unwrap();
    assert!(tree.trigger(
        button,
        &fret_core::EventKind::Click,
        ChangeSource::Programmatic
    ));
    assert!(matches!(store.drain_actions(&mut tree).as_slice(),
        [fret_core::UiAction::Trigger { source, payload: Some(UiValue::U64(42)), .. }] if *source == button));

    let wrong = source.replace("action report(RowKey)", "action report(Bool)");
    let error = parse_native_blueprint(&wrong)
        .unwrap()
        .compile(&[])
        .unwrap_err();
    assert!(error.message.contains("payload"), "{error}");
    let unknown = source.replace("request.key", "request.missing");
    let error = parse_native_blueprint(&unknown)
        .unwrap()
        .compile(&[])
        .unwrap_err();
    assert!(
        error.message.contains("unknown record field `missing`"),
        "{error}"
    );
}

#[test]
fn a_reloaded_event_route_retires_armed_and_queued_requests() {
    let source = r#"@fret(1)
action report(String) = "report"
template Main { button { key: "run"; on click => emit report("before"); } }
"#;
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mut mount = fret_data::patch::mount_blueprint(
        &mut tree,
        &mut store,
        parse_native_blueprint(source).unwrap(),
        "Main",
        None,
    )
    .unwrap();
    let button = tree.find_by_key(mount.root(), "run").unwrap();
    let event = fret_core::EventKind::Click;
    let old = mount.event_route(&tree, button, &event).unwrap();
    assert!(tree.trigger(button, &event, ChangeSource::Programmatic));
    let replacement = parse_native_blueprint(&source.replace("before", "after")).unwrap();
    fret_data::patch::patch_blueprint(&mut tree, &mut store, &mut mount, replacement).unwrap();
    assert!(store.drain_actions(&mut tree).is_empty());
    assert_eq!(tree.find_by_key(mount.root(), "run"), Some(button));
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
    assert!(matches!(store.drain_actions(&mut tree).as_slice(),
        [fret_core::UiAction::Trigger { payload: Some(value), .. }] if value.as_str() == Some("after")));
}
