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
  "positional": null,
  "forward_groups": [],
  "variants": [],
  "slots": [],
  "properties": [
    {"key":"visible","type":"Bool","nullable":false,"effects":[],"modes":["fixed","read","write"],"port":"visibility","forward":true},
    {"key":"default-visible","type":"Bool","nullable":false,"effects":[],"modes":["fixed","read"],"forward":false},
    {"key":"item-key","type":"RowKey","nullable":false,"effects":["identity"],"modes":["fixed","read"],"forward":false}
  ],
  "ports": [
    {"id":"visibility","property":"visible","default":"default-visible","request":"visibility_change","phase":"presence","commit":["change"]}
  ],
  "parts": [
    {"id":"track","role":"primary","placement":"descendant","min":1,"max":1},
    {"id":"marker","role":"primary","placement":"descendant","min":0,"key":"item-key","pair":"marker-label"},
    {"id":"marker-label","role":"primary","placement":"descendant","min":0,"key":"item-key","pair":"marker"}
  ],
  "events": [
    {"key":"visibility_change","owner":"root","payload":{"kind":"value","type":"Bool","nullable":false}}
  ],
  "outputs": [
    {"key":"scrubbing","source":"track","owner":"controller","type":"Bool","visibility":"public","use":"paint"}
  ],
  "focus":{"owner":"track","parked_input":false},
  "active_descendant":null,
  "public_parts":[],
  "adapters":[],
  "reset_contract":null,
  "material_uniforms":[],
  "types":[],
  "assets":[],
  "directives":[]
}"#;

fn with_default(kind: &str, default: &str) -> String {
    SCRUBBER.replace(r#""properties": ["#, &format!(r#""properties": [{{"key":"test","type":"{kind}","nullable":false,"effects":[],"modes":["fixed"],"forward":false,"default":{default}}},"#))
}

#[test]
fn descriptor_defaults_distinguish_size_from_length() {
    assert!(load(&with_default("Size", r#""auto""#)).is_ok());
    assert!(load(&with_default("Length", r#""auto""#)).is_err());
    for kind in ["Size", "Length"] {
        assert!(load(&with_default(kind, r#""15px""#)).is_ok());
    }
}

#[test]
fn consensus_defaults_use_the_linked_variant_shape() {
    for default in [
        r#"{"Same":2.5}"#,
        r#""SameNull""#,
        r#""Mixed""#,
        r#"{"Unavailable":"missing"}"#,
    ] {
        assert!(load(&with_default("Consensus<Number>", default)).is_ok());
    }
    for default in [r#"{"Same":null}"#, r#"{"Unavailable":42}"#, "null"] {
        assert!(load(&with_default("Consensus<Number>", default)).is_err());
    }
}

const MATERIAL_TAG: CustomTagSpec =
    CustomTagSpec::new("reflected_material", &[]).with_authoring_descriptor(material_descriptor);

const BADGE_TAG: CustomTagSpec = CustomTagSpec::new("badge", &[])
    .with_properties(&[PropSpec::new("caption", PropType::Text)])
    .with_authoring_descriptor(|| {
        let mut descriptor = BADGE_TAG.descriptor("test-controls", 1, "test-controls.badge");
        descriptor.positional = Some("caption".into());
        descriptor
            .properties
            .iter_mut()
            .find(|prop| prop.key == "caption")
            .unwrap()
            .aliases
            .insert("title".into());
        descriptor
    });

#[test]
fn descriptor_positional_property_and_alias_share_one_input() {
    let source = |node: &str| format!("@fret(1)\ntemplate Main {{ {node}; }}");
    let mut tree = fret_core::UiTree::new();
    let mut store = DataStore::new();
    for node in [r#"badge("hello")"#, r#"badge(title: "hello")"#] {
        let mut mount = parse_blueprint(&source(node))
            .unwrap()
            .compile(&[BADGE_TAG])
            .unwrap()
            .mount(&mut tree, &mut store, "Main", Default::default())
            .unwrap();
        let [badge] = tree.children(mount.root()) else {
            panic!("expected one badge")
        };
        assert_eq!(
            mount.active_prop(&store, *badge, "caption"),
            Some("hello".into())
        );
        mount.unmount(&mut tree, &mut store);
    }
    for node in [
        r#"badge("hello", title: "duplicate")"#,
        r#"text("hello") { value: "duplicate"; }"#,
    ] {
        assert!(
            parse_blueprint(&source(node))
                .and_then(|source| source.compile(&[BADGE_TAG]))
                .is_err()
        );
    }
}

fn material_descriptor() -> TagDescriptor {
    let base = MATERIAL_TAG.descriptor("test-effects", 1, "test-effects.reflected-material");
    TagDescriptor::from_json(&base.canonical_json().replace(
        r#""material_uniforms":[]"#,
        r#""material_uniforms":[
            {"name":"amount","type":"float","offset":0,"required":true},
            {"name":"uv","type":"vec2","offset":8,"required":false,"default":[0.25,0.75]},
            {"name":"basis","type":"vec3","offset":16,"required":true},
            {"name":"tint","type":"vec4","semantic":"linear-rgba","offset":32,"required":true},
            {"name":"mask","type":"u32","offset":60,"required":false,"default":4294967295}
        ]"#,
    ))
    .unwrap()
}

#[test]
fn reflected_material_uniforms_pack_the_same_layout_after_pending_and_reactive_edits() {
    use fret_core::{
        NodeKind, UiTree,
        layout::{LayoutPass, ViewportMetrics},
        paint::{PaintCache, extract_draw_list},
        text::TextLayoutCache,
    };
    use fret_data::asset::material::{MaterialLayoutDigest, MaterialRegistryError};
    use fret_render::{DrawCmd, DrawList, MaterialId};

    let source = r#"@fret(1)
extern shader: Material @codec("registered-material-id")
extern amount: Number
extern tint: Color
template Main {
    reflected_material @material(shader, params: {amount: amount, basis: [1, 2, 3], tint: tint}) {
        key: "surface"; width: 20px; height: 20px;
    }
}
"#;
    let program = parse_blueprint(source)
        .unwrap()
        .compile(&[MATERIAL_TAG])
        .unwrap();
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let shader = store.path("shader");
    let amount = store.path("amount");
    let tint = store.path("tint");
    assert!(store.set(shader, 0_u64.into()));
    assert!(store.set(amount, 0.5.into()));
    assert!(store.set(
        tint,
        fret_render::Color::from_linear(2.5, -0.5, 0.25, 0.75).into()
    ));
    let mut mount = program
        .mount(&mut tree, &mut store, "Main", Default::default())
        .unwrap();
    let node = tree.find_by_key(mount.root(), "surface").unwrap();
    assert!(matches!(
        tree.kind(node),
        Some(NodeKind::Custom {
            material: MaterialId(0),
            ..
        })
    ));
    tree.layout(LayoutPass::new(ViewportMetrics::new([60., 60.])));
    let mut list = DrawList::new();
    let mut text = TextLayoutCache::new();
    let mut paint = PaintCache::new();
    let mut payload = |tree: &UiTree| {
        extract_draw_list(tree, node, &mut text, &mut paint, 1., &mut list);
        list.commands().iter().find_map(|command| match command {
            DrawCmd::CustomMaterial {
                material: MaterialId(7),
                payload,
                ..
            } => Some(<[u8; 64]>::try_from(list.material_payload(*payload).unwrap()).unwrap()),
            _ => None,
        })
    };
    assert!(payload(&tree).is_none());
    assert!(store.set(amount, 1.25.into()));
    mount.flush(&mut tree, &mut store).unwrap();
    let id = MaterialId(7);
    assert!(store.set(shader, 7_u64.into()));
    mount.flush(&mut tree, &mut store).unwrap();
    assert!(payload(&tree).is_none());
    let unknown = program
        .mount(&mut tree, &mut store, "Main", Default::default())
        .unwrap_err();
    assert!(unknown.to_string().contains("material ID is unregistered"));
    let wrong_layout = MaterialLayoutDigest::from_uniforms(&[]).unwrap();
    let wrong = store
        .material_registry_mut()
        .register(id, wrong_layout)
        .unwrap();
    assert!(store.set_registered_material(shader, id, wrong).unwrap());
    mount.flush(&mut tree, &mut store).unwrap();
    assert!(payload(&tree).is_none());
    let mismatch = program
        .mount(&mut tree, &mut store, "Main", Default::default())
        .unwrap_err();
    assert!(
        mismatch
            .to_string()
            .contains("reflection layout does not match")
    );
    let layout =
        MaterialLayoutDigest::from_uniforms(&material_descriptor().material_uniforms).unwrap();
    let generation = store
        .material_registry_mut()
        .register(id, layout.clone())
        .unwrap();
    assert_eq!(
        store.set_registered_material(shader, id, wrong),
        Err(MaterialRegistryError::GenerationMismatch)
    );
    assert!(
        store
            .set_registered_material(shader, id, generation)
            .unwrap()
    );
    mount.flush(&mut tree, &mut store).unwrap();
    let packed = payload(&tree).unwrap();
    let mut ready_mount = program
        .mount(&mut tree, &mut store, "Main", Default::default())
        .unwrap();
    let ready_node = tree.find_by_key(ready_mount.root(), "surface").unwrap();
    assert!(matches!(
        tree.kind(ready_node),
        Some(NodeKind::Custom {
            material: MaterialId(7),
            ..
        })
    ));
    ready_mount.unmount(&mut tree, &mut store);
    let word = |offset| packed[offset..offset + 4].try_into().unwrap();
    assert_eq!(u32::from_le_bytes(word(60)), u32::MAX);
    for (offset, expected) in [
        (0, 1.25),
        (4, 0.),
        (8, 0.25),
        (12, 0.75),
        (16, 1.),
        (20, 2.),
        (24, 3.),
        (28, 0.),
        (32, 2.5),
        (36, -0.5),
        (40, 0.25),
        (44, 0.75),
    ] {
        assert_eq!(
            f32::from_le_bytes(word(offset)),
            expected,
            "offset {offset}"
        );
    }
    assert!(store.set(amount, 6.25.into()));
    mount.flush(&mut tree, &mut store).unwrap();
    let updated = payload(&tree).unwrap();
    assert_eq!(&updated[..4], &6.25_f32.to_le_bytes());
    assert_eq!(&updated[4..], &packed[4..]);

    let draw_revision = store.material_registry().revision();
    let replacement = store.material_registry_mut().register(id, layout).unwrap();
    assert_ne!(store.material_registry().revision(), draw_revision);
    assert!(payload(&tree).is_none());
    let stale = program
        .mount(&mut tree, &mut store, "Main", Default::default())
        .unwrap_err();
    assert!(stale.to_string().contains("generation is missing or stale"));
    assert!(
        store
            .set_registered_material(shader, id, replacement)
            .unwrap()
    );
    mount.flush(&mut tree, &mut store).unwrap();
    assert_eq!(payload(&tree), Some(updated));

    let frame_input = fret_data::frame::SurfaceFrameInput::new(
        mount.root(),
        ViewportMetrics::new([60.0, 60.0]),
        1.0,
        0.0,
    );
    let mut draw = |tree: &mut UiTree, store: &mut DataStore| {
        let result = fret_data::frame::SurfaceFrame {
            tree,
            store,
            text: &mut text,
            paint_cache: &mut paint,
            draw_list: &mut list,
        }
        .finish(frame_input, |input, tree, text| {
            input.layout(tree, text);
            None
        });
        let has_material = list
            .commands()
            .iter()
            .any(|cmd| matches!(cmd, DrawCmd::CustomMaterial { .. }));
        (result.repainted, has_material)
    };
    assert_eq!(draw(&mut tree, &mut store), (true, true));
    assert_eq!(draw(&mut tree, &mut store), (false, true));
    assert!(store.material_registry_mut().retire(id, replacement));
    assert_eq!(draw(&mut tree, &mut store), (true, false));
    assert_eq!(draw(&mut tree, &mut store), (false, false));

    for (before, after, diagnostic) in [
        (
            "basis: [1, 2, 3], ",
            "",
            "missing required material uniform",
        ),
        (
            "basis: [1, 2, 3]",
            "basis: [1, 2]",
            "invalid material uniform vector",
        ),
        (
            "tint: tint",
            "tint: tint, mask: 4294967296",
            "invalid material uniform value",
        ),
        (
            "tint: tint",
            "tint: tint, tint: tint",
            "duplicate canonical binding",
        ),
        ("tint: tint", "unknown: tint", "unknown material uniform"),
        (
            "tint: tint",
            "tint: amount",
            "expression type does not match",
        ),
    ] {
        let error = parse_blueprint(&source.replace(before, after))
            .and_then(|source| source.compile(&[MATERIAL_TAG]))
            .unwrap_err();
        assert!(error.message.contains(diagnostic), "{error}");
    }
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
    for (kind, value) in [
        ("Map<String>", r#"{"$u64":"account","name":"owner"}"#),
        ("Map<Int>", r#"{"$u64":7}"#),
        (
            "List<Map<u64>>",
            r#"[{"$u64":{"$u64":"18446744073709551615"}}]"#,
        ),
    ] {
        let descriptor = load(&with_default(kind, value)).unwrap();
        assert_eq!(load(&descriptor.canonical_json()).unwrap(), descriptor);
    }
    assert!(load(&with_default("Map<Int>", r#"{"$u64":"account"}"#)).is_err());
    assert!(
        load(&with_default(
            "Map<Value>",
            r#"{"$u64":{"$u64":"account"}}"#
        ))
        .is_err()
    );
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
            r#""type":"Bool","nullable":false,"effects":[],"modes""#,
            r#""type":"Bool","nullable":false,"effects":[],"codec":"invented","modes""#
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
            request_action: Some("visibility_change"),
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
        "3765d693ddfe34774091efac5d3953eaf743fbfcedabd669d5f9aa036589fb5f"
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
        SCRUBBER.replace("visibility_change", "visibility-change"),
        SCRUBBER.replace(r#""request":"visibility_change""#, r#""request":"missing""#),
        SCRUBBER.replace(r#""default":"default-visible""#, r#""default":"missing""#),
        SCRUBBER.replace(r#""pair":"marker-label""#, r#""pair":"missing""#),
        SCRUBBER.replace(r#""commit":["change"]"#, r#""commit":["invalid"]"#),
        SCRUBBER.replace(r#""commit":["change"]"#, r#""commit":["change","change"]"#),
        SCRUBBER.replace(
            r#""effects":[],"modes":["fixed","read","write"]"#,
            r#""effects":[],"modes":["fixed","read","write","write"]"#,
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
        &format!(r#""properties": [{{"key":"marker-data","type":"Any","nullable":true,"effects":[],"modes":["fixed"],"forward":false,"default":{default}}},"#),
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

#[test]
fn canonicalization_rejects_signed_integer_rounding_recursively() {
    for (kind, value) in [
        ("Int", "9007199254740993"),
        ("Int", "-9223372036854775808"),
        ("List<Int?>", "[null,9007199254740993]"),
        ("Any", r#"{"nested":[9007199254740993]}"#),
    ] {
        assert!(load(&with_default(kind, value)).is_err(), "{value}");
    }
    let exact = load(&with_default("Int", "9007199254740992")).unwrap();
    assert!(exact.canonical_json().contains("9007199254740992"));
    assert!(load(&with_default("Int?", "1")).is_err());
    assert!(load(&with_default("List<Int?>", "[null,1]")).is_ok());
}

#[test]
fn canonicalization_preserves_optional_member_presence() {
    let explicit = SCRUBBER.replace(
        r#""forward":true"#,
        r#""forward":true,"required":false,"aliases":[]"#,
    );
    let descriptor = load(&explicit).unwrap();
    assert!(descriptor.canonical_json().contains(r#""required":false"#));
    assert!(descriptor.canonical_json().contains(r#""aliases":[]"#));
    assert_ne!(descriptor.digest(), load(SCRUBBER).unwrap().digest());
    assert_eq!(
        descriptor.canonical_json(),
        load(&descriptor.canonical_json()).unwrap().canonical_json()
    );
}

#[test]
fn effective_properties_drive_root_grants_and_outputs() {
    use fret_data::schema::{
        OutputUse, PropertyEffect, forward_property, resolve_property_effects,
        supports_display_contents, validate_descriptor, value_output,
    };
    let descriptor = locked_a();
    validate_descriptor(&descriptor).unwrap();
    assert_eq!(
        descriptor.effective_property("bg").unwrap().key,
        "background"
    );
    assert_eq!(
        descriptor.effective_property("font-size").unwrap().effects,
        [PropertyEffect::Layout, PropertyEffect::Paint].into()
    );
    assert_eq!(
        resolve_property_effects("box", "pointer-filter", &[]),
        Some([PropertyEffect::Hit].into())
    );
    assert_eq!(resolve_property_effects("box", "on-click", &[]), None);
    for (tag, prop, group) in [
        ("box", "width", "Layout"),
        ("box", "color", "Paint"),
        ("box", "font-size", "Typography"),
        ("box", "opacity", "Motion"),
        ("Scrubber", "aria-label", "A11y"),
    ] {
        assert!(forward_property(
            tag,
            prop,
            group,
            &[RUNTIME_TAG.with_authoring_descriptor(locked_a)]
        ));
    }
    assert!(!forward_property("box", "id", "Layout", &[]));
    assert!(!forward_property("box", "font-size", "Paint", &[]));
    assert!(supports_display_contents("box"));
    assert!(!supports_display_contents("button"));
    let output = value_output(
        "Scrubber",
        "visible",
        &[RUNTIME_TAG.with_authoring_descriptor(locked_a)],
    )
    .unwrap();
    assert_eq!(output.kind, "Bool");
    assert_eq!(output.usage, OutputUse::Value);
}

#[test]
fn manifest_pins_the_canonical_registry_and_rejects_unordered_tags() {
    use fret_data::schema::{EngineRegistryPins, EngineSchemaManifest};
    let mut catalog = DescriptorCatalog::default();
    catalog.register(locked_b()).unwrap();
    catalog.register(locked_a()).unwrap();
    let manifest = EngineSchemaManifest::from_catalog(
        2,
        &catalog,
        EngineRegistryPins {
            intrinsics: "1".repeat(64),
            codecs: "2".repeat(64),
            directives: "3".repeat(64),
            capabilities: "4".repeat(64),
            reflection: "5".repeat(64),
        },
    )
    .unwrap();
    assert_eq!(manifest.tags[0].descriptor, locked_a().digest());
    assert_eq!(manifest.tags[1].descriptor, locked_b().digest());
    let pinned = manifest.digest();
    let canonical = manifest.canonical_json();
    let mut decoded = EngineSchemaManifest::from_json(&canonical).unwrap();
    assert_eq!(decoded.digest(), pinned);
    decoded.engine_contract += 1;
    assert_ne!(decoded.digest(), pinned);
    decoded.tags.reverse();
    assert!(EngineSchemaManifest::from_json(&decoded.canonical_json()).is_err());
    assert!(
        EngineSchemaManifest::from_json(&canonical.replace(
            r#""descriptor_schema":1"#,
            r#""descriptor_schema":1,"unrecognized":true"#
        ))
        .is_err()
    );
}

#[test]
fn validates_uniform_layout_variants_and_two_axis_adapter_resource_contracts() {
    let source = with_default("Choice", r#"{"Some":[null,9007199254740992]}"#)
        .replace(r#""variants": []"#, r#""variants":[{"id":"Choice","kind":"enum","cases":[{"name":"None"},{"name":"Some","payload":"List<Int?>"}]}]"#)
        .replace(r#""slots": []"#, r#""slots":[{"id":"trigger","mode":"anchor","exports":[{"name":"ref","type":"NodeRef","nullable":true}],"required":false,"part":"track"}]"#)
        .replace(r#""reset_contract":null"#, r#""reset_contract":{"id":"reset","revoke":["focus","lease"],"restore":["draft"]}"#)
        .replace(r#""adapters":[]"#, r#""adapters":[{"id":"cells","viewport":"track","topology":"bounded","dimensions":2,"capacity":32,"reset":"reset","lease":"lease","cell_type":"Int","writable_fields":[]}]"#)
        .replace(r#""material_uniforms":[]"#, r#""material_uniforms":[{"name":"color","type":"vec4","semantic":"linear-rgba","offset":0,"required":false,"default":[0,0,2,1]},{"name":"mask","type":"u32","offset":16,"required":false,"default":4294967295}]"#);
    let descriptor = load(&source).unwrap();
    assert_eq!(descriptor.adapters[0].cell_type.as_deref(), Some("Int"));
    assert!(descriptor.adapters[0].admit_axes(8, 4, 1, 2));
    assert!(!descriptor.adapters[0].admit_axes(8, 4, 1, 5));
    assert!(!descriptor.adapters[0].admit_axes(u32::MAX, 4, 1, 2));
    for invalid in [
        source.replace("9007199254740992", "9007199254740993"),
        source.replace(r#""cell_type":"Int"#, r#""row_type":"Int"#),
        source.replace(r#""offset":16"#, r#""offset":0"#),
        source.replace(r#""type":"vec4","semantic"#, r#""type":"vec3","semantic"#),
        source.replace("4294967295", "4294967296"),
        source.replace(r#"["focus","lease"]"#, r#"["lease","focus"]"#),
        source.replace(
            r#""reset_contract":{"id":"reset","revoke":["focus","lease"],"restore":["draft"]},"#,
            "",
        ),
    ] {
        assert!(load(&invalid).is_err(), "{invalid}");
    }
}

#[test]
fn projected_part_roles_and_routes_are_declared() {
    use fret_data::schema::PartRole;
    const PARTS: &[PartSpec] = &[PartSpec::required("anchor")
        .with_max_count(1)
        .with_role(PartRole::Decorator)
        .with_routes(&["context"])];
    for tag in [
        "base_button",
        "hold_button",
        "tooltip",
        "hover_card",
        "popover",
        "other",
    ] {
        let descriptor =
            CustomTagSpec::new(tag, &[])
                .with_parts(PARTS)
                .descriptor("third-party", 1, tag);
        let anchor = descriptor.part("anchor").unwrap();
        assert_eq!(anchor.role, PartRole::Decorator);
        assert_eq!(
            anchor.routes.iter().map(String::as_str).collect::<Vec<_>>(),
            ["context"]
        );
        let default = CustomTagSpec::new(tag, &[])
            .with_parts(const { &[PartSpec::required("trigger")] })
            .descriptor("fret-base", 1, tag);
        assert_eq!(default.part("trigger").unwrap().role, PartRole::Primary);
        assert!(default.part("trigger").unwrap().routes.is_empty());
    }
}
