use fret_data::schema::{DescriptorCatalog, DescriptorError, PortPhase, TagDescriptor};
use fret_data::{
    DataStore, parse_blueprint,
    patch::CustomTagSpec,
    schema::{CommitPolicy, ControlPortSpec, PartSpec, PortKind, PropSpec, PropType},
};

fn load(json: &str) -> Result<TagDescriptor, DescriptorError> {
    TagDescriptor::from_json(json)
}

const SCRUBBER: &str = r#"{
  "schema": 1,
  "package": "timeline",
  "key": "Scrubber",
  "contract": 3,
  "behavior": "timeline.scrubber",
  "capabilities": ["routed-input"],
  "properties": [
    {"key":"visible","type":"Bool","nullable":false,"modes":["fixed","read","write"],"port":"visibility","forward":true},
    {"key":"default-visible","type":"Bool","nullable":false,"modes":["fixed","read"],"forward":false},
    {"key":"item-key","type":"RowKey","nullable":false,"modes":["fixed","read"],"forward":false}
  ],
  "ports": [
    {"id":"visibility","property":"visible","default":"default-visible","request":"visibility-change","phase":"presence","commit":["change"]}
  ],
  "parts": [
    {"id":"track","placement":"descendant","min":1,"max":1},
    {"id":"marker","placement":"descendant","min":0,"key":"item-key","pair":"marker-label"},
    {"id":"marker-label","placement":"descendant","min":0,"key":"item-key","pair":"marker"}
  ],
  "events": [
    {"key":"visibility-change","owner":"root","payload":{"kind":"value","type":"Bool","nullable":false}}
  ],
  "outputs": [
    {"key":"scrubbing","source":"track","owner":"controller","type":"Bool","visibility":"public","use":"paint"}
  ],
  "focus":{"owner":"track","parked_input":false},
  "active_descendant":null,
  "public_parts":[],
  "adapters":[],
  "types":[],
  "assets":[],
  "directives":[]
}"#;

fn with_default(kind: &str, default: &str) -> String {
    SCRUBBER.replace(r#""properties": ["#, &format!(r#""properties": [{{"key":"test","type":"{kind}","nullable":false,"modes":["fixed"],"forward":false,"default":{default}}},"#))
}

#[test]
fn lexical_numbers_and_unsigned_tags_have_canonical_defaults() {
    let descriptor = load(&with_default("List", "[333333333.33333329, 0.5]")).unwrap();
    assert!(
        descriptor
            .canonical_json()
            .contains(r#""default":[333333333.3333333,0.5]"#)
    );
    let valid = load(&with_default("u64", r#"{"$u64":"18446744073709551615"}"#)).unwrap();
    assert_eq!(load(&valid.canonical_json()).unwrap(), valid);
    for invalid in [
        "18446744073709551615",
        "1e500",
        "1",
        r#"{"$u64":"01"}"#,
        r#"{"$u64":"1","extra":0}"#,
        r#"{"$u64":"18446744073709551616"}"#,
    ] {
        assert!(load(&with_default("u64", invalid)).is_err(), "{invalid}");
    }
    assert!(load(&with_default("Any", r#"[{"nested":{"$u64":"+2"}}]"#)).is_err());
    assert!(load(&with_default("Bool", "null")).is_err());
    assert!(load(&with_default("Invented", "true")).is_err());
}

#[test]
fn invalid_payload_fields_codecs_and_public_parts_are_rejected() {
    let events = SCRUBBER.replace(
        r#""events": ["#,
        r#""events": [{"key":"tap","owner":"root","payload":{"kind":"none","unexpected":true}},"#,
    );
    assert!(load(&events).is_err());
    assert!(serde_json::from_str::<TagDescriptor>(&events).is_err());
    assert!(
        load(&SCRUBBER.replace(
            r#""type":"Bool","nullable":false,"modes""#,
            r#""type":"Bool","nullable":false,"codec":"invented","modes""#
        ))
        .is_err()
    );
    assert!(load(&SCRUBBER.replace(r#""type":"RowKey""#, r#""type":"Bool""#)).is_err());
    let public_part = |name| {
        SCRUBBER.replace(r#""public_parts":[]"#, &format!(r#""public_parts":[{{"key":"handle","part":"{name}","cardinality":"one","style_groups":[]}}]"#))
    };
    assert!(load(&public_part("marker")).is_err());
    assert!(load(&public_part("track")).is_ok());
    for bounds in [r#""min":0,"max":1"#, r#""min":1"#] {
        let invalid = public_part("track").replace(r#""min":1,"max":1"#, bounds);
        assert!(load(&invalid).is_err(), "{bounds}");
    }
}

const RUNTIME_TAG: CustomTagSpec = CustomTagSpec::new("Scrubber", &[])
    .with_parts(&[PartSpec::required("track").with_max_count(1)])
    .with_properties(&[PropSpec::new("visible", PropType::Bool)])
    .with_control_metadata(
        &[ControlPortSpec {
            name: "visible",
            kind: PortKind::Bool,
            phase: PortPhase::Presence,
            default_prop: None,
            request_action: Some("visibility-change"),
        }],
        &[],
    )
    .with_port_commit_policies(&[("visible", &[CommitPolicy::Blur, CommitPolicy::Change])]);

fn locked_a() -> TagDescriptor {
    RUNTIME_TAG.descriptor("a", 3, "a.scrubber")
}
fn locked_b() -> TagDescriptor {
    RUNTIME_TAG.descriptor("b", 3, "b.scrubber")
}

#[test]
fn runtime_lock_checks_stable_identity_and_independent_behavior_metadata() {
    let mut catalog = DescriptorCatalog::default();
    catalog.register(locked_a()).unwrap();
    catalog.register(locked_b()).unwrap();
    let first = RUNTIME_TAG.with_authoring_descriptor(locked_a);
    let second = RUNTIME_TAG.with_authoring_descriptor(locked_b);
    let source = || {
        let mut document = parse_blueprint(
            r#"
        @fret(1)

        template Main {
            scrubber &first {
                visible: true
                box @part(track)
            }
            scrubber &second {
                visible: false
                box @part(track)
            }
        }
        "#,
        )
        .unwrap();
        let [first, second] = document.declarations[0].children.as_mut_slice() else {
            panic!("expected two scrubber registrations");
        };
        first.tag = "a::Scrubber".into();
        second.tag = "b::Scrubber".into();
        document
    };
    let program = source()
        .compile_with_descriptor_catalog(&catalog, &[("a", first), ("b", second)])
        .unwrap();
    let mut tree = fret_core::UiTree::new();
    let mut store = DataStore::new();
    let mount = program
        .mount(&mut tree, &mut store, "Main", Default::default())
        .unwrap();
    let children = tree.children(mount.root());
    assert_eq!(children.len(), 2);
    assert_eq!(
        mount
            .presence_value(&store, children[0])
            .and_then(fret_data::UiValue::as_bool),
        Some(true)
    );
    assert_eq!(
        mount
            .presence_value(&store, children[1])
            .and_then(fret_data::UiValue::as_bool),
        Some(false)
    );
    for invalid in [
        RUNTIME_TAG,
        first.with_parts(&[]),
        first
            .with_port_commit_policies(&[("visible", &[CommitPolicy::Change, CommitPolicy::Blur])]),
        second,
    ] {
        assert!(catalog.validate_runtime(&invalid, "a").is_err());
    }
    assert!(
        source()
            .compile_with_descriptor_catalog(&catalog, &[("a", first), ("a", first)])
            .is_err()
    );
}

#[test]
fn frozen_scrubber_descriptor_round_trips_and_pins_behavior_digest() {
    let descriptor = load(SCRUBBER).unwrap();
    assert_eq!(descriptor.ports[0].phase, PortPhase::Presence);
    assert_eq!(
        descriptor.digest(),
        "39045e71935b0ec53279f76c730f1440ef4dd50a28ff3a69c33f72505731fd4b"
    );
    let json = descriptor.canonical_json();
    let restored = load(&json).unwrap();
    assert_eq!(descriptor, restored);
    let mut catalog = DescriptorCatalog::default();
    catalog.register(descriptor.clone()).unwrap();
    assert!(catalog.register(restored).is_err());
    catalog
        .validate_behavior("timeline", "Scrubber", &descriptor.digest())
        .unwrap();
    assert!(
        catalog
            .validate_behavior("timeline", "Scrubber", "bad digest")
            .is_err()
    );
}

#[test]
fn invalid_descriptor_records_are_rejected_before_canonicalization() {
    for invalid in [
        SCRUBBER.replace(r#""schema": 1"#, r#""schema": 2"#),
        SCRUBBER.replace(r#""schema": 1"#, r#""schema": 1, "schema": 1"#),
        SCRUBBER.replace(r#""schema": 1"#, r#""schema": 1, "unknown": true"#),
        SCRUBBER.replace(r#""request":"visibility-change""#, r#""request":"missing""#),
        SCRUBBER.replace(r#""default":"default-visible""#, r#""default":"missing""#),
        SCRUBBER.replace(r#""pair":"marker-label""#, r#""pair":"missing""#),
        SCRUBBER.replace(r#""commit":["change"]"#, r#""commit":["invalid"]"#),
        SCRUBBER.replace(r#""commit":["change"]"#, r#""commit":["change","change"]"#),
        SCRUBBER.replace(
            r#""modes":["fixed","read","write"]"#,
            r#""modes":["fixed","read","write","write"]"#,
        ),
    ] {
        assert!(load(&invalid).is_err(), "{invalid}");
    }
}

#[test]
fn canonical_defaults_preserve_null_sort_utf16_keys_and_reject_duplicates() {
    let source = |default| {
        SCRUBBER.replace(
        r#""properties": ["#,
        &format!(r#""properties": [{{"key":"marker-data","type":"Any","nullable":true,"modes":["fixed"],"forward":false,"default":{default}}},"#),
    )
    };
    let authored = source(r#"{"\u0000":"\n/","\ue000":null,"😀":[3,2,1]}"#);
    let descriptor = load(&authored).unwrap();
    let json = descriptor.canonical_json();
    assert!(json.contains(&format!(
        r#""default":{{"\u0000":"\n/","😀":[3,2,1],"{}":null}}"#,
        '\u{e000}'
    )));
    assert_eq!(load(&json).unwrap(), descriptor);
    assert!(load(&authored.replace(r#""\ue000":null"#, r#""\ue000":null,"\uE000":1"#)).is_err());

    let explicit_null = source("null");
    assert!(
        load(&explicit_null)
            .unwrap()
            .canonical_json()
            .contains(r#""default":null"#)
    );
}
