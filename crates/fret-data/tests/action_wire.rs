#![cfg(feature = "source")]

use fret_data::{ActionInterner, ActionWireEnvelope, ActionWireError, ActionWirePayload, UiValue};

#[test]
fn absent_actions_round_trip_against_the_host_bus() {
    let module = fret_data::parse_blueprint(
        "@fret(1)\naction ping() = \"host.ping\"\nexport component Main() { row }",
    )
    .unwrap()
    .compile(&[])
    .unwrap();
    let descriptor = module.action_descriptor("host.ping").unwrap();
    assert_eq!(descriptor.payload_layout_hash, 0);
    assert_eq!(descriptor.payload_byte_size, 0);
    let json = r#"{"action":"host.ping","payload":"absent"}"#;
    let envelope = ActionWireEnvelope::from_json_with_schema(json, &module).unwrap();
    assert_eq!(envelope.payload, ActionWirePayload::NoPayload);
    let mut actions = ActionInterner::default();
    let id = actions.intern("host.ping");
    assert_eq!(
        ActionWireEnvelope::from_action_with_schema(&actions, id, None, &module).unwrap(),
        envelope
    );
    assert_eq!(envelope.to_json_with_schema(&module).unwrap(), json);
    assert!(
        ActionWireEnvelope::from_json_with_schema(
            r#"{"action":"host.ping","payload":{"value":null}}"#,
            &module
        )
        .is_err()
    );
}

#[test]
fn typed_action_layouts_are_published_and_wire_values_keep_exact_payloads() {
    let module = fret_data::parse_blueprint(
        r#"@fret(1)
struct Counters { total: u64, unseen: u64? }
struct Stats { counters: Counters }
action note(String?)
action count(stats: Stats, delta: Int)
export component Main() { row }
"#,
    )
    .unwrap()
    .compile(&[])
    .unwrap();
    let note = module.action_descriptor("note").unwrap();
    let count = module.action_descriptor("count").unwrap();
    assert_ne!(note.payload_layout_hash, 0);
    assert_ne!(count.payload_layout_hash, note.payload_layout_hash);
    let mut actions = ActionInterner::default();
    for (id, payload, json) in [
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
        let envelope = ActionWireEnvelope::from_json(json).unwrap();
        let id = actions.intern(id);
        let runtime_payload = match &payload {
            ActionWirePayload::NoPayload => None,
            ActionWirePayload::Payload(value) => Some(value.clone()),
            ActionWirePayload::Fields(_) => unreachable!(),
        };
        assert_eq!(envelope.payload, payload);
        assert_eq!(
            ActionWireEnvelope::from_action(&actions, id, runtime_payload).unwrap(),
            envelope,
        );
        assert_eq!(envelope.to_json().unwrap(), json);
    }

    let json = r#"{"action":"count","payload":{"fields":{"delta":-9223372036854775808,"stats":{"counters":{"total":{"$u64":"18446744073709551615"},"unseen":null}}}}}"#;
    let envelope = ActionWireEnvelope::from_json(json).unwrap();
    let ActionWirePayload::Fields(fields) = &envelope.payload else {
        panic!("expected named fields");
    };
    assert_eq!(fields["delta"], UiValue::I64(i64::MIN));
    let counters = fields["stats"].as_object().unwrap()["counters"]
        .as_object()
        .unwrap();
    assert_eq!(counters["total"], UiValue::U64(u64::MAX));
    assert_eq!(counters["unseen"], UiValue::Null);
    assert_eq!(envelope.to_json().unwrap(), json);
    for malformed in [
        r#"{"$u64":"+1"}"#,
        r#"{"$u64":"-0"}"#,
        r#"{"$u64":"01"}"#,
        r#"{"$u64":" 1"}"#,
        r#"{"$u64":"1e2"}"#,
        r#"{"$u64":"18446744073709551616"}"#,
    ] {
        let invalid = json.replace(r#"{"$u64":"18446744073709551615"}"#, malformed);
        assert!(ActionWireEnvelope::from_json(&invalid).is_err());
    }
}

const LEGAL: &str = r#"{"action":"batch","payload":{"fields":{"id":{"$u64":"18446744073709551615"},"values":{"visible":[-9007199254740991,9007199254740991]}}}}"#;
const UNSAFE_INTEGERS: [&str; 3] = [
    "9007199254740992",
    "-9007199254740992",
    "9223372036854775807",
];

#[test]
fn js_safe_wire_checks_dynamic_values_in_both_directions() {
    let envelope = ActionWireEnvelope::from_js_safe_json(LEGAL).unwrap();
    assert_eq!(envelope.to_js_safe_json().unwrap(), LEGAL);
    for integer in UNSAFE_INTEGERS {
        let json = LEGAL.replace("9007199254740991]", &format!("{integer}]"));
        let exact = ActionWireEnvelope::from_json(&json).unwrap();
        assert_eq!(exact.to_json().unwrap(), json);
        assert!(
            matches!(
                ActionWireEnvelope::from_js_safe_json(&json),
                Err(ActionWireError::UnsafeJsInteger)
            ),
            "{json}"
        );
        assert!(
            matches!(
                exact.to_js_safe_json(),
                Err(ActionWireError::UnsafeJsInteger)
            ),
            "{json}"
        );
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
