#![cfg(feature = "source")]

use fret_data::{ActionInterner, ActionWireEnvelope, ActionWireError, ActionWirePayload, UiValue};

#[test]
fn typed_payload_shapes_and_nested_unsigned_maps_round_trip() {
    let module = fret_data::parse_blueprint(
        "@fret(1)\naction ping() = \"host.ping\"\naction note(String?)\n\
         action count(stats: Map<Map<u64?>>, delta: Int)\n",
    )
    .unwrap()
    .compile(&[])
    .unwrap();
    let mut actions = ActionInterner::default();

    for (id, payload, json) in [
        (
            "host.ping",
            ActionWirePayload::NoPayload,
            r#"{"action":"host.ping","payload":"absent"}"#,
        ),
        (
            "note",
            ActionWirePayload::Payload(UiValue::Null),
            r#"{"action":"note","payload":{"value":null}}"#,
        ),
        (
            "note",
            ActionWirePayload::Payload(UiValue::from("")),
            r#"{"action":"note","payload":{"value":""}}"#,
        ),
    ] {
        let envelope = ActionWireEnvelope::from_json_with_schema(json, &module).unwrap();
        let id = actions.intern(id);
        let runtime_payload = match &payload {
            ActionWirePayload::NoPayload => None,
            ActionWirePayload::Payload(value) => Some(value.clone()),
            ActionWirePayload::Fields(_) => unreachable!(),
        };
        assert_eq!(envelope.payload, payload);
        assert_eq!(
            ActionWireEnvelope::from_action_with_schema(&actions, id, runtime_payload, &module)
                .unwrap(),
            envelope,
        );
        assert_eq!(envelope.to_json_with_schema(&module).unwrap(), json);
    }

    let json = r#"{"action":"count","payload":{"fields":{"delta":-9223372036854775808,"stats":{"$u64":{"$u64":{"$u64":"18446744073709551615"},"unseen":null}}}}}"#;
    let envelope = ActionWireEnvelope::from_json_with_schema(json, &module).unwrap();
    let ActionWirePayload::Fields(fields) = &envelope.payload else {
        panic!("expected named fields");
    };
    assert_eq!(fields["delta"], UiValue::I64(i64::MIN));
    let map = fields["stats"].as_object().unwrap()["$u64"]
        .as_object()
        .unwrap();
    assert_eq!(map["$u64"], UiValue::U64(u64::MAX));
    assert_eq!(map["unseen"], UiValue::Null);
    assert_eq!(envelope.to_json_with_schema(&module).unwrap(), json);

    for malformed in [
        "18446744073709551615",
        r#"{"$u64":"+1"}"#,
        r#"{"$u64":"-0"}"#,
        r#"{"$u64":"01"}"#,
        r#"{"$u64":" 1"}"#,
        r#"{"$u64":"1e2"}"#,
        r#"{"$u64":"18446744073709551616"}"#,
    ] {
        let invalid = json.replace(r#"{"$u64":"18446744073709551615"}"#, malformed);
        assert!(ActionWireEnvelope::from_json_with_schema(&invalid, &module).is_err());
    }
    for (id, payload) in [
        ("note", r#""absent""#),
        ("host.ping", r#"{"value":null}"#),
        ("count", r#"{"value":{"delta":0,"stats":{}}}"#),
        ("count", r#"{"fields":{"delta":0}}"#),
    ] {
        let json = format!(r#"{{"action":"{id}","payload":{payload}}}"#);
        assert!(ActionWireEnvelope::from_json_with_schema(&json, &module).is_err());
    }
}

#[test]
fn js_safe_wire_checks_signed_integers_recursively_in_both_directions() {
    let module =
        fret_data::parse_blueprint("@fret(1)\naction batch(values: Map<List<Int>>, id: u64)")
            .unwrap()
            .compile(&[])
            .unwrap();
    let legal = r#"{"action":"batch","payload":{"fields":{"id":{"$u64":"18446744073709551615"},"values":{"visible":[-9007199254740991,9007199254740991]}}}}"#;
    let envelope = ActionWireEnvelope::from_js_safe_json_with_schema(legal, &module).unwrap();
    assert_eq!(
        envelope.to_js_safe_json_with_schema(&module).unwrap(),
        legal
    );
    assert_eq!(
        ActionWireEnvelope::from_js_safe_json(legal).unwrap(),
        envelope
    );
    assert_eq!(envelope.to_js_safe_json().unwrap(), legal);

    for integer in [
        "9007199254740992",
        "-9007199254740992",
        "9223372036854775807",
    ] {
        let json = legal.replace("9007199254740991]", &format!("{integer}]"));
        let exact = ActionWireEnvelope::from_json_with_schema(&json, &module).unwrap();
        assert_eq!(exact.to_json_with_schema(&module).unwrap(), json);
        for result in [
            ActionWireEnvelope::from_js_safe_json(&json),
            ActionWireEnvelope::from_js_safe_json_with_schema(&json, &module),
        ] {
            assert!(
                matches!(result, Err(ActionWireError::UnsafeJsInteger)),
                "{json}"
            );
        }
        for result in [
            exact.to_js_safe_json(),
            exact.to_js_safe_json_with_schema(&module),
        ] {
            assert!(
                matches!(result, Err(ActionWireError::UnsafeJsInteger)),
                "{json}"
            );
        }
    }

    let overflow = r#"{"action":"dynamic","payload":{"value":[9223372036854775809]}}"#;
    assert!(matches!(
        ActionWireEnvelope::from_js_safe_json(overflow),
        Err(ActionWireError::UnsafeJsInteger),
    ));
    let mixed = r#"{"action":"dynamic","payload":{"value":["\"9223372036854775809",1e20,-1.25,{"$u64":"18446744073709551615"}]}}"#;
    let native = ActionWireEnvelope::from_json(mixed).unwrap();
    assert_eq!(
        ActionWireEnvelope::from_js_safe_json(mixed).unwrap(),
        native
    );
    assert_eq!(native.to_js_safe_json().unwrap(), native.to_json().unwrap());
}
