#![deny(warnings)]

use fret_bindgen::{Error, Options, generate};
use fret_core::{ChangeSource, EventKind, UiTree, layout::Length};
use fret_data::{
    ActionWireEnvelope, ActionWireError, DataStore, MountId, SandboxPolicy, UiValue,
    parse_blueprint,
    patch::{FretbHost, mount_blueprint},
    schema::{EngineRegistryPins, EngineSchemaManifest},
};

use generated::{Action, Bindings, Locals, Report, Status};

mod generated {
    include!("fixtures/typed.rs");
}

mod support;

const SOURCE: &str = include_str!("fixtures/typed.fret");

fn engine_schema() -> EngineSchemaManifest {
    let compiled = parse_blueprint(SOURCE).unwrap().compile(&[]).unwrap();
    compiled
        .engine_schema_manifest(
            1,
            EngineRegistryPins {
                intrinsics: "1".repeat(64),
                codecs: "2".repeat(64),
                directives: "3".repeat(64),
                capabilities: "4".repeat(64),
                reflection: "5".repeat(64),
            },
        )
        .unwrap()
}

fn report(status: Status) -> Report {
    Report {
        sequence: u64::MAX,
        status,
        note: None,
        aliases: vec![Some("one".into()), None],
        known: Some(None),
    }
}

#[test]
fn generated_fixture_compiles_and_pins_the_descriptor_schema() {
    let blueprint = parse_blueprint(SOURCE).unwrap();
    let manifest = engine_schema();
    let mut options = Options {
        engine_schema: Some(manifest.clone()),
        ..Options::default()
    };
    support::assert_fixture("typed.rs", &generate(&blueprint, &options).unwrap());
    assert_eq!(generated::ENGINE_SCHEMA_DIGEST, manifest.digest());
    options.engine_schema.as_mut().unwrap().general_properties = "0".repeat(64);
    assert!(matches!(
        generate(&blueprint, &options),
        Err(Error::EngineSchemaMismatch { .. }),
    ));
}

#[test]
fn typed_actions_match_the_dynamic_action_wire() {
    let module = parse_blueprint(SOURCE).unwrap().compile(&[]).unwrap();
    for (action, json) in [
        (Action::Pause, r#"{"action":"pause","payload":"absent"}"#),
        (
            Action::CastSkill(u64::MAX),
            r#"{"action":"hud.cast","payload":{"value":{"$u64":"18446744073709551615"}}}"#,
        ),
        (
            Action::SetNote(None),
            r#"{"action":"editor.note","payload":{"value":null}}"#,
        ),
        (
            Action::SetNote(Some("set".into())),
            r#"{"action":"editor.note","payload":{"value":"set"}}"#,
        ),
        (
            Action::Update(report(Status::Ready)),
            r#"{"action":"hud.update","payload":{"value":{"aliases":["one",null],"known":null,"note":null,"sequence":{"$u64":"18446744073709551615"},"status":"Ready"}}}"#,
        ),
        (
            Action::Update(report(Status::Failed(u64::MAX))),
            r#"{"action":"hud.update","payload":{"value":{"aliases":["one",null],"known":null,"note":null,"sequence":{"$u64":"18446744073709551615"},"status":{"Failed":{"$u64":"18446744073709551615"}}}}}"#,
        ),
    ] {
        let envelope = action.clone().into_envelope().unwrap();
        assert_eq!(envelope.to_json().unwrap(), json);
        assert_eq!(
            Action::from_envelope(&ActionWireEnvelope::from_json(json).unwrap()).unwrap(),
            action
        );
        assert_eq!(Action::from_json(json, &module).unwrap(), action);
        assert_eq!(Action::from_js_safe_json(json, &module).unwrap(), action);
    }

    for json in [
        r#"{"action":"pause","payload":{"value":null}}"#,
        r#"{"action":"editor.note","payload":"absent"}"#,
        r#"{"action":"editor.note","payload":{"value":17}}"#,
        r#"{"action":"hud.cast","payload":{"value":17}}"#,
        r#"{"action":"hud.update","payload":{"value":{"aliases":[],"note":null,"sequence":{"$u64":"1"},"status":{"Ready":null}}}}"#,
        r#"{"action":"hud.update","payload":{"value":{"aliases":[],"note":null,"sequence":{"$u64":"1"},"status":"Ready","extra":null}}}"#,
    ] {
        let envelope = ActionWireEnvelope::from_json(json).unwrap();
        assert!(matches!(
            Action::from_envelope(&envelope),
            Err(ActionWireError::InvalidValue)
        ));
    }
    assert!(
        ActionWireEnvelope::from_json(r#"{"action":"hud.cast","payload":{"value":{"$u64":"01"}}}"#)
            .is_err()
    );
    assert!(
        ActionWireEnvelope::from_json(
            r#"{"action":"hud.cast","payload":{"value":{"$u64":"1","$u64":"2"}}}"#
        )
        .is_err()
    );
    assert_eq!(Status::from_ui_value(&UiValue::from("Failed")), None);
    assert_eq!(
        Status::from_ui_value(&Status::Note(None).into_ui_value().unwrap()),
        Some(Status::Note(None))
    );
    let mut absent = report(Status::Ready);
    absent.known = None;
    let dynamic = absent.clone().into_ui_value().unwrap();
    assert!(!dynamic.as_object().unwrap().contains_key("known"));
    assert_eq!(Report::from_ui_value(&dynamic), Some(absent));
}

#[test]
fn bindings_verify_the_linked_contract_before_interning() {
    let compile = |source: &str| parse_blueprint(source).unwrap().compile(&[]).unwrap();
    let module = compile(SOURCE);
    let options = Options {
        engine_schema: Some(engine_schema()),
        ..Options::default()
    };
    let manifest = generate(&parse_blueprint(SOURCE).unwrap(), &options)
        .unwrap()
        .manifest;
    assert_eq!(manifest.schema_hash, generated::SCHEMA_HASH);
    assert_eq!(module.host_schema_hash(), generated::SCHEMA_HASH);

    let namespace = MountId("checked".into());
    let mut store = DataStore::new();
    let initial_actions = store.action_interner().checkpoint();
    for drift in [
        SOURCE.replace("cast_skill(u64)", "cast_skill(Int)"),
        SOURCE.replace("Failed(u64)", "Failed(String)"),
        SOURCE.replace("extern report:", "extern readonly report:"),
    ] {
        assert_ne!(drift, SOURCE);
        let changed = compile(&drift);
        let rejection = Bindings::bind(&changed, &mut store, &namespace).unwrap_err();
        assert_eq!(rejection.expected, generated::SCHEMA_HASH);
        assert_eq!(rejection.actual, changed.host_schema_hash());
        assert_eq!(store.action_interner().checkpoint(), initial_actions);
        assert_eq!(store.find_path("hud.report"), None);
    }

    let visual_edit = SOURCE.replace("button(\"Update\")", "button(\"Send report\")");
    assert_ne!(visual_edit, SOURCE);
    Bindings::bind(&compile(&visual_edit), &mut store, &namespace).unwrap();
    assert!(store.action_interner().checkpoint() > initial_actions);
    assert!(store.find_path("hud.report").is_some());
}

#[test]
fn source_and_fretb_share_a_host_schema_fingerprint() {
    let source = r#"@fret(1)
struct Packet<T> { value: T }
extern readonly report: Packet<List<Int>> = "hud.report"
action update(value: Packet<Map<u64?>>)
action ping()
template Main { box }
"#;
    let manifest = engine_schema();
    let program = parse_blueprint(source).unwrap().compile(&[]).unwrap();
    let (ir, _) = program.compiled_ir().unwrap();
    let archive = ir.to_fretb(&manifest, &[]).unwrap();
    let loaded = FretbHost::new(&manifest, &[])
        .unwrap()
        .load_fretb(&archive, &SandboxPolicy::trusted(), None)
        .unwrap();
    assert_eq!(program.host_schema_hash(), loaded.host_schema_hash());
    let wire = r#"{"action":"update","payload":{"fields":{"value":{"value":{"$u64":{"$u64":"18446744073709551615"}}}}}}"#;
    assert_eq!(
        ActionWireEnvelope::from_json_with_schema(wire, &program).unwrap(),
        ActionWireEnvelope::from_json_with_schema(wire, &loaded).unwrap(),
    );
}

#[test]
fn view_model_publishes_linked_records_and_explicit_null() {
    let module = parse_blueprint(SOURCE).unwrap().compile(&[]).unwrap();
    let mut store = DataStore::new();
    let mut tree = UiTree::new();
    let _mount = module
        .mount(&mut tree, &mut store, "Main", Default::default())
        .unwrap();
    let mut model = generated::ViewModel::bind(&module, &mut store).unwrap();
    let report = report(Status::Failed(u64::MAX));
    model.set_hud_report(report.clone());
    model.set_hud_pending(None);
    assert_eq!(model.sync_to_store(&mut store), Ok(1));
    let bindings = Bindings::bind(&module, &mut store, &MountId("verify".into())).unwrap();
    assert_eq!(bindings.paths.hud_report.get(&store), Some(report.clone()));
    assert_eq!(
        store
            .inspect_path(bindings.paths.hud_pending.id())
            .unwrap()
            .value,
        fret_data::store::InspectedValue::Public(&UiValue::Null),
    );
    model.set_hud_report(report);
    model.set_hud_pending(None);
    assert_eq!(model.sync_to_store(&mut store), Ok(0));
}

#[test]
fn explicit_codecs_round_trip_runtime_actions_through_the_wire() {
    let namespace = MountId("codec".into());
    let mut store = DataStore::new();
    let bindings = Bindings::intern(&mut store, &namespace);
    let mut tree = UiTree::new();
    let mount = mount_blueprint(
        &mut tree,
        &mut store,
        parse_blueprint(SOURCE).unwrap(),
        "CodecActions",
        Some(namespace),
    )
    .unwrap();
    let button = tree.find_by_key(mount.root(), "codec-encode").unwrap();
    assert!(tree.trigger(button, &EventKind::Click, ChangeSource::Programmatic));
    let events = store.drain_actions(&mut tree);
    let expected = [
        (
            Action::SetLength(Some(Length::Percent(37.5))),
            r#"{"action":"codec.length","payload":{"value":"37.5%"}}"#,
        ),
        (
            Action::SetPx(Length::Px(12.5)),
            r#"{"action":"codec.px","payload":{"value":1.25e1}}"#,
        ),
        (
            Action::SetFilter("saturate(125%)".into()),
            r#"{"action":"codec.filter","payload":{"value":"saturate(125%)"}}"#,
        ),
        (
            Action::SetMaterial(i64::from(u32::MAX)),
            r#"{"action":"codec.material","payload":{"value":4294967295}}"#,
        ),
        (
            Action::SetLength(None),
            r#"{"action":"codec.length","payload":{"value":null}}"#,
        ),
    ];
    assert_eq!(events.len(), expected.len());
    for (event, (typed, json)) in events.iter().zip(expected) {
        assert_eq!(bindings.decode_action(event), Some(typed.clone()));
        let envelope = typed.clone().into_envelope().unwrap();
        assert_eq!(
            bindings.action_envelope(&store, event).unwrap(),
            Some(envelope.clone())
        );
        assert_eq!(envelope.to_json().unwrap(), json);
        assert_eq!(
            Action::from_envelope(&ActionWireEnvelope::from_json(json).unwrap()).unwrap(),
            typed
        );
    }

    let path = store.find_path("host.length").unwrap();
    assert!(store.set(path, UiValue::Length(Length::Percent(50.0))));
    let button = tree.find_by_key(mount.root(), "codec-reject").unwrap();
    assert!(tree.trigger(button, &EventKind::Click, ChangeSource::Programmatic));
    assert!(store.drain_actions(&mut tree).is_empty());
    for action in [
        Action::SetPx(Length::Percent(50.0)),
        Action::SetFilter("saturate(-1)".into()),
        Action::SetMaterial(i64::from(u32::MAX) + 1),
    ] {
        assert!(matches!(
            action.into_envelope(),
            Err(ActionWireError::InvalidValue)
        ));
    }

    for json in [
        r#"{"action":"codec.length","payload":"absent"}"#,
        r#"{"action":"codec.length","payload":{"value":"2s"}}"#,
        r#"{"action":"codec.px","payload":{"value":null}}"#,
        r#"{"action":"codec.px","payload":{"value":"12.5px"}}"#,
        r#"{"action":"codec.filter","payload":{"value":"saturate(-1)"}}"#,
        r#"{"action":"codec.material","payload":{"value":4294967296}}"#,
    ] {
        let envelope = ActionWireEnvelope::from_json(json).unwrap();
        assert!(matches!(
            Action::from_envelope(&envelope),
            Err(ActionWireError::InvalidValue)
        ));
    }
    let unsigned = ActionWireEnvelope::from_json(
        r#"{"action":"codec.material","payload":{"value":{"$u64":"4294967295"}}}"#,
    )
    .unwrap();
    assert_eq!(
        Action::from_envelope(&unsigned).unwrap(),
        Action::SetMaterial(i64::from(u32::MAX))
    );
}

#[test]
fn typed_bindings_follow_the_live_path_and_action_contract() {
    let namespace = MountId("typed".into());
    let mut store = DataStore::new();
    let bindings = Bindings::intern(&mut store, &namespace);
    let expected = report(Status::Failed(u64::MAX));
    assert!(bindings.paths.hud_report.set(&mut store, expected.clone()));
    assert_eq!(
        bindings.paths.hud_report.get(&store),
        Some(expected.clone())
    );
    assert!(store.set(bindings.paths.hud_pending.id(), UiValue::I64(1)));
    assert_eq!(bindings.paths.hud_pending.get(&store), None);
    assert!(store.set(bindings.paths.hud_pending.id(), UiValue::Null));
    assert_eq!(bindings.paths.hud_pending.get(&store), Some(None));

    let mut tree = UiTree::new();
    let mount = mount_blueprint(
        &mut tree,
        &mut store,
        parse_blueprint(SOURCE).unwrap(),
        "Main",
        Some(namespace),
    )
    .unwrap();
    let button = tree.children(mount.root())[0];
    let root = mount.root_instance();
    assert_eq!(
        Locals::SNAPSHOT.get(&mount, &store, root),
        Some(Status::Ready)
    );
    assert!(Locals::SNAPSHOT.set(&mount, &mut store, root, Status::Failed(u64::MAX)));
    assert_eq!(
        Locals::SNAPSHOT.get(&mount, &store, root),
        Some(Status::Failed(u64::MAX))
    );
    assert!(tree.trigger(button, &EventKind::Click, ChangeSource::Programmatic));
    let events = store.drain_actions(&mut tree);
    assert_eq!(events.len(), 1);
    let typed = Action::Update(expected);
    assert_eq!(bindings.decode_action(&events[0]), Some(typed.clone()));
    assert_eq!(
        bindings.action_envelope(&store, &events[0]).unwrap(),
        Some(typed.into_envelope().unwrap())
    );
}

#[test]
fn imported_nominal_types_keep_their_linked_projection_identity() {
    use fret_bindgen::generate_with_provider;
    use fret_data::asset::{AssetBytes, AssetUri, MemoryAssetProvider, PackageRoots};

    let mut provider = MemoryAssetProvider::new(PackageRoots::new());
    for (uri, source) in [
        (
            "root.fret",
            "@fret(1)\nimport \"left.fret\" as left\nimport \"right.fret\" as right\naction route(left::Mode)\naction select(right::Mode)\n",
        ),
        (
            "left.fret",
            "@fret(1)\nexport enum Mode { Idle, Active(u64) }\n",
        ),
        (
            "right.fret",
            "@fret(1)\nexport struct Mode { id: String? }\n",
        ),
    ] {
        provider
            .insert(uri, AssetBytes::Static(source.as_bytes()))
            .unwrap();
    }
    let bindings = generate_with_provider(
        &mut provider,
        &AssetUri::new("root.fret").unwrap(),
        &Options::default(),
    )
    .unwrap()
    .unwrap();
    assert!(bindings.code.contains("pub enum LeftMode"));
    assert!(bindings.code.contains("pub struct RightMode"));
    assert!(bindings.code.contains("Route(LeftMode)"));
    assert!(bindings.code.contains("Select(RightMode)"));
    assert_eq!(bindings.manifest.types["left::Mode"], "LeftMode");
    assert_eq!(bindings.manifest.types["right::Mode"], "RightMode");
}

#[test]
fn abi_signatures_follow_generated_types_and_ignore_presentational_changes() {
    use fret_bindgen::abi_signatures;

    let compile = |source: &str| parse_blueprint(source).unwrap().compile(&[]).unwrap();
    let options = Options::default();
    let original = abi_signatures(&compile(SOURCE), &options).unwrap();
    let visual = SOURCE.replace("button(\"Update\")", "button(\"Send report\")");
    assert_eq!(
        abi_signatures(&compile(&visual), &options).unwrap(),
        original
    );

    let nominal = SOURCE.replace("Failed(u64)", "Failed(String)");
    let nominal = abi_signatures(&compile(&nominal), &options).unwrap();
    assert_ne!(nominal["type:Status"], original["type:Status"]);
    assert_eq!(nominal["action:hud.update"], original["action:hud.update"]);

    let action = SOURCE.replace("cast_skill(u64)", "cast_skill(Int)");
    let action = abi_signatures(&compile(&action), &options).unwrap();
    assert_ne!(action["action:hud.cast"], original["action:hud.cast"]);
    assert_eq!(action["type:Status"], original["type:Status"]);
}

#[test]
fn abi_signatures_include_explicit_wire_contracts() {
    let source = r#"@fret(1)
extern readonly width: Length = "hud.width" @codec("logical-px")
action resize(Length) = "hud.resize" @codec("logical-px")
export template Main {
    box(width: width) {}
}
"#;
    let signatures = |source: &str| {
        let module = parse_blueprint(source).unwrap().compile(&[]).unwrap();
        fret_bindgen::abi_signatures(&module, &Options::default()).unwrap()
    };
    let baseline = signatures(source);
    let candidate = signatures(&source.replace("logical-px", "length-text"));
    assert!(baseline["action:hud.resize"].contains("logical-px"));
    assert!(candidate["action:hud.resize"].contains("length-text"));
    let path = r#"path:"hud.width":None"#;
    assert!(baseline[path].contains("logical-px"));
    assert!(candidate[path].contains("length-text"));
}
