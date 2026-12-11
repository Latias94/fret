use fret_base::{BaseRuntime, CONTROL_TAGS, ControlEvent, ControlInput, PortMode};
use fret_core::{
    ChangeSource, EventKind, SeatId, UiAction, UiTree,
    layout::{AxisSizing, Length},
};
use fret_data::{DataStore, UiValue, parse_blueprint};

#[test]
fn root_presentation_grants_reach_every_base_control_tag() {
    use fret_data::schema::{BindingMode, EngineRegistryPins, StyleGroup};

    assert_eq!(CONTROL_TAGS.len(), 47);
    for tag in CONTROL_TAGS {
        let descriptor = tag.authoring_descriptor().unwrap();
        fret_data::schema::validate_descriptor(&descriptor)
            .unwrap_or_else(|error| panic!("{}: {error}", tag.tag));
        for (property, group) in [
            ("width", StyleGroup::Layout),
            ("opacity", StyleGroup::Paint),
            ("label", StyleGroup::A11y),
        ] {
            assert!(
                descriptor.allows_forward(property, group, BindingMode::Fixed),
                "{} {property}",
                tag.tag
            );
        }
    }
    let program = parse_blueprint("@fret(1)\nexport component Main() { row }")
        .unwrap()
        .compile(CONTROL_TAGS)
        .unwrap();
    let digest = "0".repeat(64);
    let manifest = program
        .engine_schema_manifest(
            1,
            EngineRegistryPins {
                intrinsics: digest.clone(),
                codecs: digest.clone(),
                directives: digest.clone(),
                capabilities: digest.clone(),
                reflection: digest,
            },
        )
        .unwrap();
    assert_eq!(
        manifest
            .tags
            .iter()
            .filter(|tag| tag.package == "fret-base")
            .count(),
        CONTROL_TAGS.len()
    );
}

#[test]
fn native_control_outputs_participate_in_nested_component_cycle_checks() {
    let source = r#"@fret(1)
export component Pass(input: Bool) {
    out value: Bool = input
}
export component Main() {
    row {
        Pass &child(input: &control.value)
        switch &control(value: &child.value) {
            row as export part trigger
        }
    }
}
"#;
    let error = parse_blueprint(source)
        .and_then(|blueprint| blueprint.compile(CONTROL_TAGS))
        .unwrap_err();
    assert!(
        error.message.contains("cyclic") && error.message.contains("output"),
        "{error}"
    );
}

#[test]
fn root_and_public_part_styles_reach_a_real_hold_button_menu_bar_and_split_panel() {
    let source = r#"@fret(1)
action saved() = "saved"
export component HoldButton(...root: Props<Layout, Paint, A11y>) {
    event press()
    hold_button(...root, key: "hold", hold_duration: 400ms) {
        on press => emit self::press()
        row(key: "trigger", w: 60px, h: 22px) as export part trigger {
            text("Hold", key: "caption") as export part caption: Skin<Paint, Typography>
        }
    }
}
export component MenuBar(...root: Props<Layout, Paint, A11y>) {
    menu_bar(...root, key: "menu") {
        menu as export part entry {
            row(w: 60px, h: 22px) as export part trigger
            row(w: 110px, h: 50px) as export part content
        }
    }
}
export component SplitPanel(...root: Props<Layout, Paint, A11y>) {
    split_pane(...root, key: "split", default_value: 0.5) {
        row as export part first
        row(w: 6px) as export part handle
        row as export part second
    }
}
export component Main() {
    HoldButton &hold(w: 90px) {
        override part caption {
            opacity: 0.7
            color: #df3e4c
        }
        on press => emit saved()
    }
    MenuBar(w: 120px, opacity: 0.8)
    SplitPanel(w: 220px, opacity: 0.9)
}
"#;
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mut runtime = BaseRuntime::default();
    let mount = runtime
        .mount(
            &mut tree,
            &mut store,
            parse_blueprint(source).unwrap(),
            "Main",
            Default::default(),
        )
        .unwrap();
    let hold = tree.find_by_key(mount.root(), "hold").unwrap();
    let caption = tree.find_by_key(hold, "caption").unwrap();
    assert_eq!(tree.style(caption).unwrap().opacity, 0.7);
    assert_eq!(
        tree.style(caption).unwrap().text_color,
        fret_render::Color::from_hex("#df3e4c").unwrap()
    );
    for (key, width) in [("hold", 90.0), ("menu", 120.0), ("split", 220.0)] {
        let root = tree.find_by_key(mount.root(), key).unwrap();
        assert_eq!(
            tree.style(root).unwrap().w,
            Some(AxisSizing::Fixed(Length::Px(width)))
        );
        assert!(runtime.control(root).is_some());
    }
    assert!(tree.trigger(hold, &EventKind::named("press"), ChangeSource::Programmatic));
    assert!(
        matches!(store.publish_frame(&mut tree, []).unwrap().into_actions().collect::<Vec<_>>().as_slice(), [UiAction::Trigger { source, action, payload: None, .. }]
        if *source == hold && store.action_interner().resolve(*action) == Some("saved"))
    );
}

#[test]
fn an_omitted_forwarded_parameter_reads_and_writes_the_same_alternate() {
    let source = r#"@fret(1)
action changed(Bool?) = "changed"
state alternate: Bool? = false
export component Editor(inout value: Bool? = true) {
    toggle(key: "editor", value <=>? (value ?? alternate)) {
        on change(next) => emit changed(next)
        row(key: "trigger") as export part trigger
    }
}
export component Main() {
    Editor
}
"#;
    for (call, expected, mode, next) in [
        ("Editor", UiValue::Bool(false), PortMode::TwoWay, true),
        (
            "Editor(value: true)",
            UiValue::Bool(true),
            PortMode::Controlled,
            false,
        ),
        // An explicit null supplies a read-only channel and prevents the fallback.
        (
            "Editor(value: null)",
            UiValue::Null,
            PortMode::Controlled,
            true,
        ),
    ] {
        let source = source.replace("\n    Editor\n", &format!("\n    {call}\n"));
        let mut tree = UiTree::new();
        let mut store = DataStore::new();
        let mut runtime = BaseRuntime::default();
        let mount = runtime
            .mount(
                &mut tree,
                &mut store,
                parse_blueprint(&source).unwrap(),
                "Main",
                Default::default(),
            )
            .unwrap();
        let editor = tree.find_by_key(mount.root(), "editor").unwrap();
        let target = tree.find_by_key(editor, "trigger").unwrap();
        let alternate = mount.state_path(None, "alternate").unwrap();
        let id = runtime.control(editor).unwrap();
        let state = runtime.state(id).unwrap();
        assert_eq!(state.accepted_value(), &expected);
        assert_eq!(state.port().mode(), mode);
        assert!(
            runtime
                .handle(
                    &mut tree,
                    &mut store,
                    mount.root(),
                    ControlInput {
                        target,
                        source: ChangeSource::Keyboard,
                        seat: SeatId::PRIMARY,
                        event: ControlEvent::Activate,
                    }
                )
                .is_some()
        );
        let requests = store
            .publish_frame(&mut tree, [])
            .unwrap()
            .into_actions()
            .collect::<Vec<_>>();
        if mode == PortMode::TwoWay {
            assert_eq!(store.get(alternate), Some(&UiValue::Bool(next)));
            assert!(requests.is_empty());
        } else {
            assert_eq!(store.get(alternate), Some(&UiValue::Bool(false)));
            assert!(
                matches!(requests.as_slice(), [UiAction::Trigger { payload: Some(UiValue::Bool(value)), .. }] if *value == next)
            );
        }
    }
}

#[test]
fn controlled_change_availability_and_generations_follow_the_live_handler() {
    let source = r#"@fret(1)
action request(Bool)
export component Main() {
    toggle(key: "toggle", value: false) {
        @HANDLER@
        row &trigger(key: "trigger", w: 40px, h: 24px) as export part trigger
    }
}
"#;
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mut runtime = BaseRuntime::default();
    let mut mount = runtime
        .mount(
            &mut tree,
            &mut store,
            parse_blueprint(&source.replace("@HANDLER@", "")).unwrap(),
            "Main",
            Default::default(),
        )
        .unwrap();
    let surface = mount.root();
    let root = tree.find_by_key(surface, "toggle").unwrap();
    let target = tree.find_by_key(surface, "trigger").unwrap();
    let event = EventKind::named("change");
    assert!(mount.event_route(&tree, root, &event).is_none());
    let handler = "on change(value) => emit request(value)";
    runtime
        .reload(
            &mut tree,
            &mut store,
            &mut mount,
            parse_blueprint(&source.replace("@HANDLER@", handler)).unwrap(),
        )
        .unwrap();
    let before = mount.event_route(&tree, root, &event).unwrap();
    runtime
        .reload(
            &mut tree,
            &mut store,
            &mut mount,
            parse_blueprint(&source.replace(
                "@HANDLER@",
                &handler.replace("request(value)", "request(!value)"),
            ))
            .unwrap(),
        )
        .unwrap();
    assert_eq!(tree.find_by_key(surface, "toggle"), Some(root));
    assert_ne!(mount.event_route(&tree, root, &event), Some(before));
    assert!(
        runtime
            .handle(
                &mut tree,
                &mut store,
                surface,
                ControlInput {
                    target,
                    source: ChangeSource::Keyboard,
                    seat: SeatId::PRIMARY,
                    event: ControlEvent::Activate,
                },
            )
            .is_some()
    );
    assert!(matches!(
        store
            .publish_frame(&mut tree, [])
            .unwrap()
            .into_actions()
            .collect::<Vec<_>>()
            .as_slice(),
        [UiAction::Trigger {
            payload: Some(UiValue::Bool(false)),
            ..
        }]
    ));
    runtime
        .reload(
            &mut tree,
            &mut store,
            &mut mount,
            parse_blueprint(&source.replace("@HANDLER@", "")).unwrap(),
        )
        .unwrap();
    assert_eq!(tree.find_by_key(surface, "toggle"), Some(root));
    assert!(mount.event_route(&tree, root, &event).is_none());
}

#[test]
fn attachments_resolve_template_primaries_and_revoke_the_retired_generation() {
    let source = r#"@fret(1)
extern visible: Bool
export component PrimaryButton() wraps headless::Button {
    row(key: "target") as export part trigger
}
export component Main() {
    if (visible) {
        PrimaryButton &primary
    }
    tooltip(key: "tip") @attach_to(&primary) {
        text("description") as export part content
    }
}
"#;
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let visible = store.path("visible");
    assert!(store.set(visible, true.into()));
    let mut runtime = BaseRuntime::default();
    let mut mount = runtime
        .mount(
            &mut tree,
            &mut store,
            parse_blueprint(source).unwrap(),
            "Main",
            Default::default(),
        )
        .unwrap();
    let target = tree.find_by_key(mount.root(), "target").unwrap();
    let decorator = runtime
        .control(tree.find_by_key(mount.root(), "tip").unwrap())
        .unwrap();
    assert_eq!(runtime.part_decorators(target), &[decorator]);
    assert!(store.set(visible, false.into()));
    runtime.flush(&mut tree, &mut store, &mut mount).unwrap();
    assert!(mount.decorator_attachments().is_empty());
    assert!(runtime.part_decorators(target).is_empty());
    assert!(store.set(visible, true.into()));
    runtime.flush(&mut tree, &mut store, &mut mount).unwrap();
    let current = tree.find_by_key(mount.root(), "target").unwrap();
    assert_ne!(current, target);
    assert_eq!(runtime.part_decorators(current), &[decorator]);
}

#[test]
fn exclusive_decorator_routes_are_checked_at_link_and_candidate_admission() {
    let source = r#"@fret(1)
extern first: Bool
extern second: Bool
export component Main() {
    base_button &button
    if (first) {
        popover @attach_to(&button, route: .context) {
            row as export part content
        }
    }
    if (second) {
        popover @attach_to(&button, route: .context) {
            row as export part content
        }
    }
}
"#;
    let unconditional = source
        .replace("if (first)", "box")
        .replace("if (second)", "box");
    let error = parse_blueprint(&unconditional)
        .unwrap()
        .compile(CONTROL_TAGS)
        .unwrap_err();
    assert!(
        error
            .message
            .contains("conflicting exclusive attachment route"),
        "{error}"
    );

    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let first = store.path("first");
    let second = store.path("second");
    assert!(store.set(first, true.into()));
    assert!(store.set(second, false.into()));
    let mut runtime = BaseRuntime::default();
    let mut mount = runtime
        .mount(
            &mut tree,
            &mut store,
            parse_blueprint(source).unwrap(),
            "Main",
            Default::default(),
        )
        .unwrap();
    let live = mount.decorator_attachments().to_vec();
    assert_eq!(live.len(), 1);
    assert!(store.set(second, true.into()));
    let error = runtime
        .flush(&mut tree, &mut store, &mut mount)
        .unwrap_err();
    assert!(
        error
            .message
            .contains("conflicting exclusive attachment route"),
        "{error}"
    );
    assert_eq!(mount.decorator_attachments(), live);
}
