use fret_bindgen::{BindingPayload, Error, Options, generate};
use fret_core::{ChangeSource, EventKind, UiTree};
use fret_data::{
    ActionWireEnvelope, ActionWireError, ActionWirePayload, DataStore, UiValue, parse_blueprint,
    patch::MountOptions,
    schema::{EngineRegistryPins, EngineSchemaManifest},
};

use super::support;

mod generated {
    include!("../fixtures/typed.rs");
}

use generated::{Action, Bindings, Report, Status, ViewModel};

const SOURCE: &str = include_str!("../fixtures/typed.fret");

fn engine_schema() -> EngineSchemaManifest {
    parse_blueprint(SOURCE)
        .unwrap()
        .compile(&[])
        .unwrap()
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
    let bindings = generate(&blueprint, &options).unwrap();
    support::assert_fixture("typed.rs", &bindings);
    assert_eq!(generated::ENGINE_SCHEMA_DIGEST, manifest.digest());
    options.engine_schema.as_mut().unwrap().general_properties = "0".repeat(64);
    assert!(matches!(
        generate(&blueprint, &options),
        Err(Error::EngineSchemaMismatch { .. })
    ));
}

#[test]
fn typed_actions_preserve_absent_nullable_ordinal_and_named_payloads() {
    let fixtures = [
        Action::Pause,
        Action::HudCast(u64::MAX),
        Action::EditorNote(None),
        Action::EditorNote(Some("note".into())),
        Action::HudUpdate(report(Status::Ready)),
        Action::HudUpdate(report(Status::Failed(u64::MAX))),
        Action::HudUpdate(report(Status::Note(None))),
        Action::HudRename {
            gen_: 3,
            name: "new".into(),
        },
    ];
    for action in fixtures {
        let envelope = action.clone().into_envelope().unwrap();
        let json = envelope.to_json().unwrap();
        assert_eq!(
            Action::from_envelope(&ActionWireEnvelope::from_json(&json).unwrap()).unwrap(),
            action
        );
        assert_eq!(Action::from_json(&json).unwrap(), action);
        assert_eq!(Action::from_js_safe_json(&json).unwrap(), action);
    }
    assert_eq!(
        Action::Pause.into_envelope().unwrap().payload,
        ActionWirePayload::NoPayload
    );
    assert_eq!(
        Action::EditorNote(None).into_envelope().unwrap().payload,
        ActionWirePayload::Payload(UiValue::Null)
    );
    assert!(
        matches!(Action::HudRename { gen_: 0, name: "".into() }.into_envelope().unwrap().payload, ActionWirePayload::Fields(fields) if fields.contains_key("gen"))
    );
    let json =
        r#"{"action":"hud.rename","payload":{"fields":{"gen":9007199254740992,"name":"hi"}}}"#;
    assert!(Action::from_json(json).is_ok());
    assert!(matches!(
        Action::from_js_safe_json(json),
        Err(ActionWireError::UnsafeJsInteger)
    ));
}

#[test]
fn typed_decode_rejects_bad_payloads_and_unknown_actions() {
    for (name, value) in [
        ("pause", UiValue::Null),
        ("hud.cast", UiValue::I64(-1)),
        ("hud.update", UiValue::List([UiValue::Null].into())),
        ("editor.note", UiValue::I64(0)),
        (
            "hud.rename",
            UiValue::List([UiValue::I64(0), "wrong wrapper".into()].into()),
        ),
    ] {
        let envelope = ActionWireEnvelope {
            action: name.to_owned(),
            payload: ActionWirePayload::Payload(value),
        };
        assert!(matches!(
            Action::from_envelope(&envelope),
            Err(ActionWireError::InvalidValue)
        ));
    }
    let envelope = ActionWireEnvelope {
        action: "unknown".into(),
        payload: ActionWirePayload::NoPayload,
    };
    assert!(matches!(
        Action::from_envelope(&envelope),
        Err(ActionWireError::UnknownAction)
    ));
    assert!(Status::from_ui_value(&UiValue::U64(99)).is_none());
}

#[test]
fn schema_mismatch_is_rejected_before_interning_and_source_matches_binary() {
    let source = parse_blueprint(SOURCE).unwrap();
    let generated = generate(&source, &Options::default()).unwrap();
    let module = source.compile(&[]).unwrap();
    let bundle = support::bundle(&module);
    assert_eq!(generated.manifest.schema_hash, bundle.header().binding_hash);
    assert!(
        matches!(generated.manifest.actions["hud.rename"], BindingPayload::NamedFields(ref fields) if fields[0].name == "gen")
    );
    Bindings::verify_schema(&bundle).unwrap();

    let changed = SOURCE.replace("action cast_skill(u64)", "action cast_skill(Int)");
    let changed = support::bundle(&parse_blueprint(&changed).unwrap().compile(&[]).unwrap());
    let mut store = DataStore::new();
    let error = Bindings::bind(&changed, &mut store).unwrap_err();
    assert_eq!(error.expected, generated::HOST_SCHEMA_HASH);
    assert_eq!(error.actual, changed.header().binding_hash);
    assert!(store.find_path("report").is_none());
}

#[test]
fn typed_view_model_and_live_action_use_the_same_record_codec() {
    let module = parse_blueprint(SOURCE).unwrap().compile(&[]).unwrap();
    let bundle = support::bundle(&module);
    let mut store = DataStore::new();
    let mut tree = UiTree::new();
    let bindings = Bindings::bind(&bundle, &mut store).unwrap();
    let mut model = ViewModel::bind(&bundle, &mut store).unwrap();
    let report = report(Status::Failed(42));
    model.set_report(report.clone());
    model.set_hud_pending(None);
    assert_eq!(model.sync_to_store(&mut store), Ok(1));
    assert_eq!(bindings.paths.report.get(&store), Some(report.clone()));
    let mut mount = module
        .mount(&mut tree, &mut store, "Main", MountOptions::default())
        .unwrap();
    let node = mount.named_node("update").unwrap();
    assert!(tree.trigger(node, &EventKind::Click, ChangeSource::Programmatic));
    let events: Vec<_> = store
        .publish_frame(&mut tree, [&mut mount])
        .unwrap()
        .into_actions()
        .collect();
    assert_eq!(events.len(), 1);
    assert_eq!(
        bindings.decode_action(&events[0]),
        Some(Action::HudUpdate(report.clone()))
    );
    let envelope = bindings
        .action_envelope(&store, &events[0])
        .unwrap()
        .unwrap();
    assert_eq!(
        Action::from_envelope(&envelope).unwrap(),
        Action::HudUpdate(report)
    );
}
