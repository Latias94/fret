use fret_core::{
    CommandDescriptor, InputEvent, KeyCode, KeyStroke, Modifiers, SeatId, UiAction, UiTree,
    layout::Length,
};
use fret_data::{
    ActionInterner, ActionWireEnvelope, ActionWirePayload, DataStore, UiValue, parse_blueprint,
    schema::{PayloadDescriptor, TagDescriptor},
};

const NAMED_FIELDS: &str = r#"[
    {"name":"width","type":"Size","nullable":false},
    {"name":"auto","type":"u64","nullable":true}
]"#;

fn descriptor(payload: &str, cases: &str, properties: &str) -> String {
    format!(
        r#"{{
            "schema":1,"package":"test","key":"resize_handle","contract":1,"behavior":"test.resize_handle",
            "capabilities":[],"properties":{properties},"positional":null,"forward_groups":[],
            "variants":[{{"id":"Resize","kind":"enum","cases":{cases}}}],"slots":[],"ports":[],"parts":[],
            "events":[{{"key":"resize","owner":"root","payload":{payload}}}],"outputs":[],
            "focus":{{"owner":"root","parked_input":false}},"active_descendant":null,"public_parts":[],
            "adapters":[],"reset_contract":null,"material_uniforms":[],"types":[],"assets":[],"directives":[]
        }}"#
    )
}

fn object<const N: usize>(fields: [(&str, UiValue); N]) -> UiValue {
    UiValue::Object(
        fields
            .into_iter()
            .map(|(key, value)| (key.into(), value))
            .collect::<std::collections::BTreeMap<_, _>>()
            .into(),
    )
}

#[test]
fn descriptor_named_fields_preserve_authored_order() {
    let payload = format!(r#"{{"kind":"fields","fields":{NAMED_FIELDS}}}"#);
    let cases = format!(r#"[{{"name":"Idle"}},{{"name":"Resize","fields":{NAMED_FIELDS}}}]"#);
    let input = descriptor(&payload, &cases, "[]");
    let parsed = TagDescriptor::from_json(&input).unwrap();
    let canonical = parsed.canonical_json();
    let fields = r#""fields":[{"name":"width","nullable":false,"type":"Size"},{"name":"auto","nullable":true,"type":"u64"}]"#;
    assert_eq!(canonical.matches(fields).count(), 2, "{canonical}");
    let reparsed = TagDescriptor::from_json(&canonical).unwrap();
    assert_eq!(parsed, reparsed);
    assert_eq!(parsed.digest(), reparsed.digest());
    let mut reordered = parsed.clone();
    let PayloadDescriptor::Fields { fields } = &mut reordered.events[0].payload else {
        panic!("expected named event fields");
    };
    fields.reverse();
    assert_ne!(parsed.digest(), reordered.digest());
}

#[test]
fn descriptor_rejects_open_or_ambiguous_payload_shapes() {
    let unit_case = r#"[{"name":"Idle"}]"#;
    for payload in [
        r#"{"kind":"fields","fields":[]}"#,
        r#"{"kind":"fields"}"#,
        r#"{"kind":"fields","fields":null}"#,
        r#"{"kind":"fields","fields":[{"name":"width","type":"Length","nullable":false}],"codec":"length-text"}"#,
        r#"{"kind":"none","fields":[]}"#,
        r#"{"kind":"value","type":"Length","nullable":false,"fields":[]}"#,
        r#"{"kind":"fields","fields":[{"name":"width","type":"Length","nullable":false,"codec":"length-text"}]}"#,
        r#"{"kind":"fields","fields":[{"name":"width","type":"Length"}]}"#,
        r#"{"kind":"fields","fields":[{"name":"width","type":"Length","nullable":false},{"name":"\u0077idth","type":"Length","nullable":false}]}"#,
    ] {
        assert!(
            TagDescriptor::from_json(&descriptor(payload, unit_case, "[]")).is_err(),
            "{payload}"
        );
    }
    for (name, kind) in [
        ("Width", "Length"),
        ("_width", "Length"),
        ("width_", "Length"),
        ("width__px", "Length"),
        ("width-px", "Length"),
        ("wídth", "Length"),
        ("width", "Length?"),
        ("width", "Invented"),
    ] {
        let field = format!(r#"{{"name":"{name}","type":"{kind}","nullable":false}}"#);
        let payload = format!(r#"{{"kind":"fields","fields":[{field}]}}"#);
        assert!(
            TagDescriptor::from_json(&descriptor(&payload, unit_case, "[]")).is_err(),
            "{field}"
        );
    }
    for cases in [
        r#"[{"name":"Set","fields":null}]"#,
        r#"[{"name":"Set","fields":[]}]"#,
        r#"[{"name":"Set","fields":[{"name":"width","type":"Length","nullable":false}],"payload":"Int"}]"#,
        r#"[{"name":"Set","fields":[{"name":"width","type":"Length","nullable":false}],"codec":"length-text"}]"#,
    ] {
        assert!(
            TagDescriptor::from_json(&descriptor(r#"{"kind":"none"}"#, cases, "[]")).is_err(),
            "{cases}"
        );
    }
    let oversized = (0..1025)
        .map(|index| format!(r#"{{"name":"field_{index}","type":"Int","nullable":false}}"#))
        .collect::<Vec<_>>()
        .join(",");
    let payload = format!(r#"{{"kind":"fields","fields":[{oversized}]}}"#);
    assert!(TagDescriptor::from_json(&descriptor(&payload, unit_case, "[]")).is_err());
}

#[test]
fn named_enum_defaults_are_schema_directed_and_jcs_exact() {
    let cases = r#"[
        {"name":"Idle"},
        {"name":"Message","payload":"String"},
        {"name":"Set","fields":[
            {"name":"width","type":"Size","nullable":false},
            {"name":"row","type":"u64","nullable":true},
            {"name":"count","type":"Int","nullable":false}
        ]}
    ]"#;
    let load = |default: &str| {
        let properties = format!(
            r#"[{{"key":"initial","type":"Resize","nullable":false,"modes":["fixed"],"forward":false,"effects":[],"default":{default}}}]"#
        );
        TagDescriptor::from_json(&descriptor(r#"{"kind":"none"}"#, cases, &properties))
    };
    for default in [
        r#""Idle""#,
        r#"{"Message":"hello"}"#,
        r#"{"Set":{"fields":{"width":"auto","row":null,"count":9007199254740992}}}"#,
        r#"{"Set":{"fields":{"count":1,"width":"180px","row":{"$u64":"18446744073709551615"}}}}"#,
    ] {
        let parsed = load(default).unwrap();
        assert_eq!(
            TagDescriptor::from_json(&parsed.canonical_json()).unwrap(),
            parsed
        );
    }
    for default in [
        r#""Set""#,
        r#"{"Set":{"width":"auto","row":null,"count":1}}"#,
        r#"{"Set":{"fields":{"width":"auto","count":1}}}"#,
        r#"{"Set":{"fields":{"width":"auto","row":null,"count":1,"extra":0}}}"#,
        r#"{"Set":{"fields":{"width":"auto","row":null,"count":1},"value":1}}"#,
        r#"{"Set":{"fields":{"width":"auto","row":null,"count":1,"count":2}}}"#,
        r#"{"Set":{"fields":{"width":"auto","row":null,"count":9007199254740993}}}"#,
        r#"{"Set":{"fields":{"width":"1fr","row":null,"count":1}}}"#,
    ] {
        assert!(load(default).is_err(), "{default}");
    }
}

#[test]
fn untyped_actions_preserve_the_named_wrapper() {
    let input = r#" {"payload":{"fields":{"z":null,"value":{"$u64":"18446744073709551615"}}}, "action":"host.update"} "#;
    let canonical = r#"{"action":"host.update","payload":{"fields":{"value":{"$u64":"18446744073709551615"},"z":null}}}"#;
    let envelope = ActionWireEnvelope::from_json(input).unwrap();
    let expected = object([("value", UiValue::U64(u64::MAX)), ("z", UiValue::Null)]);
    let UiValue::Object(expected) = expected else {
        unreachable!();
    };
    assert_eq!(envelope.payload, ActionWirePayload::Fields(expected));
    assert_eq!(envelope.to_json().unwrap(), canonical);
    assert_eq!(ActionWireEnvelope::from_json(canonical).unwrap(), envelope);
    for invalid in [
        r#"{"fields":{}}"#,
        r#"{"fields":null}"#,
        r#"{"fields":{"Value":1}}"#,
        r#"{"fields":{"x":1,"\u0078":2}}"#,
        r#"{"fields":{"value":1},"value":1}"#,
    ] {
        let json = format!(r#"{{"action":"host.update","payload":{invalid}}}"#);
        assert!(ActionWireEnvelope::from_json(&json).is_err(), "{json}");
    }
}

#[test]
fn named_actions_encode_plain_runtime_objects_and_reject_other_wire_shapes() {
    let module = parse_blueprint(
        "@fret(1)\naction update(value: Int, width: Size, col: RowKey?) = \"host.update\"\n\
         action update_one(value: Int)\naction note(Int?)\naction pause()\nexport component Main() {}",
    )
    .unwrap()
    .compile(&[])
    .unwrap();
    let mut interner = ActionInterner::default();
    let action = interner.intern("host.update");
    for (width, wire_length) in [
        (Length::Auto, "auto"),
        (Length::Px(180.0), "180px"),
        (Length::Px(-0.0), "0px"),
    ] {
        let runtime = object([
            ("width", UiValue::Length(width)),
            ("col", UiValue::U64(u64::MAX)),
            ("value", UiValue::I64(42)),
        ]);
        let envelope = ActionWireEnvelope::from_action_with_schema(
            &interner,
            action,
            Some(runtime.clone()),
            &module,
        )
        .unwrap();
        let wire = format!(
            r#"{{"action":"host.update","payload":{{"fields":{{"col":{{"$u64":"18446744073709551615"}},"value":42,"width":"{wire_length}"}}}}}}"#
        );
        assert_eq!(envelope.to_json_with_schema(&module).unwrap(), wire);
        let decoded = ActionWireEnvelope::from_json_with_schema(&wire, &module).unwrap();
        let UiValue::Object(runtime) = runtime else {
            unreachable!();
        };
        assert_eq!(decoded.payload, ActionWirePayload::Fields(runtime));
        assert_eq!(decoded.to_json_with_schema(&module).unwrap(), wire);
    }
    let one = interner.intern("update_one");
    let runtime = Some(object([("value", UiValue::I64(42))]));
    let envelope =
        ActionWireEnvelope::from_action_with_schema(&interner, one, runtime, &module).unwrap();
    let wire = r#"{"action":"update_one","payload":{"fields":{"value":42}}}"#;
    assert_eq!(envelope.to_json_with_schema(&module).unwrap(), wire);
    let decoded = ActionWireEnvelope::from_json_with_schema(wire, &module).unwrap();
    assert_eq!(decoded.to_json_with_schema(&module).unwrap(), wire);
    let positional = ActionWireEnvelope::from_json(
        r#"{"action":"update_one","payload":{"value":{"value":42}}}"#,
    )
    .unwrap();
    assert!(positional.to_json_with_schema(&module).is_err());
    for (action, invalid) in [
        (
            "host.update",
            r#"{"value":{"col":null,"value":42,"width":"auto"}}"#,
        ),
        ("host.update", r#"{"fields":{"value":42,"width":"auto"}}"#),
        (
            "host.update",
            r#"{"fields":{"col":null,"value":42,"width":null}}"#,
        ),
        (
            "host.update",
            r#"{"fields":{"col":null,"value":42,"width":"1fr"}}"#,
        ),
        (
            "host.update",
            r#"{"fields":{"col":null,"value":42,"width":"auto","extra":1}}"#,
        ),
        ("host.update", r#""absent""#),
        ("update_one", r#"{"value":42}"#),
        ("note", r#"{"fields":{"value":42}}"#),
        ("pause", r#"{"value":null}"#),
    ] {
        let json = format!(r#"{{"action":"{action}","payload":{invalid}}}"#);
        assert!(
            ActionWireEnvelope::from_json_with_schema(&json, &module).is_err(),
            "{json}"
        );
    }
}

#[test]
fn size_is_a_schema_directed_positional_payload() {
    let module = parse_blueprint("@fret(1)\naction resize(Size?)\nexport component Main() {}")
        .unwrap()
        .compile(&[])
        .unwrap();
    for (value, wire, expected) in [
        (r#""auto""#, r#""auto""#, UiValue::Length(Length::Auto)),
        (
            r#""1.250px""#,
            r#""1.25px""#,
            UiValue::Length(Length::Px(1.25)),
        ),
        ("180", r#""180px""#, UiValue::Length(Length::Px(180.0))),
        (
            "16777215",
            r#""16777215px""#,
            UiValue::Length(Length::Px(16_777_215.0)),
        ),
        (
            "16777216",
            r#""16777216px""#,
            UiValue::Length(Length::Px(16_777_216.0)),
        ),
        (
            "16777218",
            r#""16777218px""#,
            UiValue::Length(Length::Px(16_777_218.0)),
        ),
        ("null", "null", UiValue::Null),
    ] {
        let json = format!(r#"{{"action":"resize","payload":{{"value":{value}}}}}"#);
        let envelope = ActionWireEnvelope::from_json_with_schema(&json, &module).unwrap();
        assert_eq!(envelope.payload, ActionWirePayload::Payload(expected));
        let canonical = format!(r#"{{"action":"resize","payload":{{"value":{wire}}}}}"#);
        assert_eq!(envelope.to_json_with_schema(&module).unwrap(), canonical);
    }
    let invalid = ActionWireEnvelope {
        action: "resize".into(),
        payload: ActionWirePayload::Payload(UiValue::Length(Length::Px(f32::INFINITY))),
    };
    assert!(invalid.to_json_with_schema(&module).is_err());
    for value in ["16777217", "16777217.0"] {
        let json = format!(r#"{{"action":"resize","payload":{{"value":{value}}}}}"#);
        assert!(ActionWireEnvelope::from_json_with_schema(&json, &module).is_err());
    }
}

#[test]
fn named_wire_payloads_check_the_json_domain_and_field_limit() {
    // Color is an ABI type, but an untyped JSON envelope cannot encode it.
    let value = object([(
        "color",
        UiValue::Color(fret_render::Color::from_srgb8(255, 0, 0, 255)),
    )]);
    let UiValue::Object(fields) = object([("palette", UiValue::List([value].into()))]) else {
        unreachable!();
    };
    let envelope = ActionWireEnvelope {
        action: "tint".into(),
        payload: ActionWirePayload::Fields(fields),
    };
    assert!(envelope.to_json().is_err());

    for count in [1024, 1025] {
        let fields = (0..count)
            .map(|i| format!(r#""f{i}":{i}"#))
            .collect::<Vec<_>>()
            .join(",");
        let wire = format!(r#"{{"action":"update","payload":{{"fields":{{{fields}}}}}}}"#);
        let envelope = ActionWireEnvelope::from_json(&wire);
        if count == 1024 {
            let envelope = envelope.unwrap();
            let ActionWirePayload::Fields(fields) = &envelope.payload else {
                panic!("expected named payload");
            };
            assert_eq!(fields.len(), count);
            assert_eq!(
                ActionWireEnvelope::from_json(&envelope.to_json().unwrap()).unwrap(),
                envelope
            );
        } else {
            assert!(envelope.is_err());
        }
    }
}

#[test]
fn named_enum_cases_use_their_own_shape_inside_typed_collections() {
    let module = parse_blueprint(
        "@fret(1)\nexport enum Drag { Idle, Message(String), Drop(src: RowKey, dst: List<u64?>, width: Length) }\n\
         action drag(List<Drag>)\nexport component Main() {}",
    )
    .unwrap()
    .compile(&[])
    .unwrap();
    let wire = r#"{"action":"drag","payload":{"value":["Idle",{"Message":"hello"},{"Drop":{"fields":{"dst":[{"$u64":"2"},null],"src":{"$u64":"1"},"width":"180px"}}}]}}"#;
    let decoded = ActionWireEnvelope::from_json_with_schema(wire, &module).unwrap();
    assert_eq!(
        decoded.payload,
        ActionWirePayload::Payload(UiValue::List(
            [
                "Idle".into(),
                object([("Message", "hello".into())]),
                object([(
                    "Drop",
                    object([(
                        "fields",
                        object([
                            ("src", UiValue::U64(1)),
                            (
                                "dst",
                                UiValue::List([UiValue::U64(2), UiValue::Null].into())
                            ),
                            ("width", UiValue::Length(Length::Px(180.0))),
                        ]),
                    )]),
                )]),
            ]
            .into(),
        )),
    );
    assert_eq!(decoded.to_json_with_schema(&module).unwrap(), wire);
    for invalid in [
        r#""Drop""#,
        r#"{"Idle":{"fields":{"src":{"$u64":"1"}}}}"#,
        r#"{"Message":{"fields":{"value":"hello"}}}"#,
        r#"{"Drop":{"src":{"$u64":"1"},"dst":[],"width":"180px"}}"#,
        r#"{"Drop":{"fields":{"src":{"$u64":"1"},"dst":[],"width":"180px"},"value":0}}"#,
        r#"{"Drop":{"fields":{"src":{"$u64":"1"},"dst":[],"width":"180px","extra":0}}}"#,
    ] {
        let json = format!(r#"{{"action":"drag","payload":{{"value":[{invalid}]}}}}"#);
        assert!(
            ActionWireEnvelope::from_json_with_schema(&json, &module).is_err(),
            "{json}"
        );
    }
}

#[test]
fn positional_length_action_round_trips_from_an_event() {
    let module = parse_blueprint(
        r#"@fret(1)
action resize(Length)
export component Main() {
    button &resize { on click => emit resize(180px + 20px) }
}
"#,
    )
    .unwrap()
    .compile(&[])
    .unwrap();
    let wire = r#"{"action":"resize","payload":{"value":"200px"}}"#;
    let expected = UiValue::Length(Length::Px(200.0));
    let mut store = DataStore::new();
    let mut tree = UiTree::new();
    let mut mount = module
        .mount(&mut tree, &mut store, "Main", Default::default())
        .unwrap();
    let button = mount.named_node("resize").unwrap();
    assert!(tree.trigger(
        button,
        &fret_core::EventKind::Click,
        fret_core::ChangeSource::Programmatic
    ));
    let actions: Vec<_> = store
        .publish_frame(&mut tree, [&mut mount])
        .unwrap()
        .into_actions()
        .collect();
    let [
        UiAction::Trigger {
            action, payload, ..
        },
    ] = actions.as_slice()
    else {
        panic!("expected one resize action, got {actions:?}");
    };
    assert_eq!(payload.as_ref(), Some(&expected));
    let envelope = ActionWireEnvelope::from_action_with_schema(
        store.action_interner(),
        *action,
        payload.clone(),
        &module,
    )
    .unwrap();
    assert_eq!(envelope.to_json_with_schema(&module).unwrap(), wire);
    assert_eq!(
        ActionWireEnvelope::from_json_with_schema(wire, &module).unwrap(),
        envelope
    );
}

#[test]
fn named_actions_route_directly_from_shortcuts() {
    let source = r#"@fret(1)
action resize(col: String, width: Size) = "table.resize"
action positional(Int) = "table.positional"
const desired: Size = 180px
keymap {
    @shortcut("F2", resize(width: desired, col: "name"))
}
export component Main() { button &scope }
"#;
    let blueprint = parse_blueprint(source).unwrap();
    assert!(blueprint.extract_manifest().is_ok());
    let module = blueprint.compile(&[]).unwrap();
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let resize = store.action_interner_mut().intern("table.resize");
    tree.commands_mut()
        .register(CommandDescriptor::new(resize, "Resize"));
    let mount = module
        .mount(&mut tree, &mut store, "Main", Default::default())
        .unwrap();
    let root = mount.root();
    let scope = mount.named_node("scope").unwrap();
    tree.set_control_focus_mode(scope, Some(fret_core::FocusMode::All));
    assert!(tree.set_focus_for_seat(root, SeatId::PRIMARY, scope));
    assert!(
        tree.dispatch(
            root,
            InputEvent::KeyDown {
                stroke: KeyStroke::logical(KeyCode::Function(2), Modifiers::default()),
                repeat: false,
            },
            Default::default(),
        )
        .consumed
    );
    let actions: Vec<_> = store
        .publish_frame(&mut tree, [])
        .unwrap()
        .into_actions()
        .collect();
    assert!(matches!(
        actions.as_slice(),
        [UiAction::Trigger { action, payload: Some(payload), .. }]
            if *action == resize && *payload == object([
                ("col", "name".into()),
                ("width", UiValue::Length(Length::Px(180.0))),
            ])
    ));

    for action in [
        "resize",
        "resize(180px, \"name\")",
        "resize(col: \"name\")",
        "resize(col: \"name\", col: \"other\", width: desired)",
        "positional(value: 2)",
    ] {
        let invalid = source.replace("resize(width: desired, col: \"name\")", action);
        assert!(
            parse_blueprint(&invalid)
                .and_then(|source| source.compile(&[]))
                .is_err(),
            "{action}"
        );
    }
}

#[test]
fn static_action_names_are_not_first_class_values() {
    for use_site in [
        "export component Main() { Consumer(callback: resize) }",
        "export component Main() { Consumer(callback: (resize)) }",
        "const callback: String = resize",
        "fn callback() -> String = resize",
        "export component Main() { button { on click => emit (resize)(width: 180px) } }",
    ] {
        let source = format!(
            r#"@fret(1)
action resize(width: Size) = "table.resize"
component Consumer(callback: String) {{ text(callback) }}
{use_site}
"#,
        );
        assert!(
            parse_blueprint(&source)
                .and_then(|source| source.compile(&[]))
                .is_err(),
            "{use_site}"
        );
    }
}
