use std::sync::Arc;

use fret_data::{DataStore, PathOrigin, UiValue, parse_blueprint, store::InspectedValue};
use fret_derive::{UiReflect, UiViewModel};
use fret_render::Color;

type Caption = Option<Arc<str>>;

#[derive(UiViewModel)]
#[view_model(prefix = "hud.player")]
struct Hud {
    hp: i64,
    #[view_model(rename = "player_id")]
    id: u64,
    caption: Caption,
}

#[test]
fn initial_sync_publishes_zero_and_null_then_skips_equal_fields() {
    let mut store = DataStore::new();
    let mut previous = HudSnapshot::default();
    let mut hud = Hud {
        hp: 0,
        id: u64::MAX,
        caption: None,
    };

    assert_eq!(hud.sync_to_store(&mut store, &mut previous), Ok(2));
    let hp = store.find_path("hud.player.hp").unwrap();
    let id = store.find_path("hud.player.player_id").unwrap();
    let caption = store.find_path("hud.player.caption").unwrap();
    assert_eq!(store.get(hp), Some(&UiValue::I64(0)));
    assert_eq!(store.get(id), Some(&UiValue::U64(u64::MAX)));
    assert_eq!(
        store.inspect_path(caption).unwrap().value,
        InspectedValue::Public(&UiValue::Null)
    );

    // A sentinel distinguishes skipping the store call from the store's own equality check.
    assert!(store.set(hp, UiValue::I64(99)));
    let revision = store.value_revision();
    assert_eq!(hud.sync_to_store(&mut store, &mut previous), Ok(0));
    assert_eq!(store.value_revision(), revision);
    assert_eq!(store.get(hp), Some(&UiValue::I64(99)));

    hud.id = u64::MAX - 1;
    hud.caption = Some(Arc::from("Ready"));
    assert_eq!(hud.sync_to_store(&mut store, &mut previous), Ok(2));
    assert_eq!(store.get(id), Some(&UiValue::U64(u64::MAX - 1)));
    assert_eq!(store.get(caption), Some(&UiValue::from("Ready")));
    assert_eq!(store.get(hp), Some(&UiValue::I64(99)));

    hud.caption = Some(Arc::from(String::from("Ready")));
    assert_eq!(hud.sync_to_store(&mut store, &mut previous), Ok(0));
}

#[test]
fn snapshot_rebinds_when_store_identity_changes() {
    let hud = Hud {
        hp: 7,
        id: 12,
        caption: None,
    };
    let mut previous = HudSnapshot::default();
    let mut first = DataStore::new();
    assert_eq!(hud.sync_to_store(&mut first, &mut previous), Ok(2));

    let mut second = DataStore::new();
    let unrelated = second.path("another.panel.hp");
    assert!(second.set(unrelated, UiValue::I64(50)));
    assert_eq!(hud.sync_to_store(&mut second, &mut previous), Ok(2));
    assert_eq!(second.get(unrelated), Some(&UiValue::I64(50)));
    let hp = second.find_path("hud.player.hp").unwrap();
    assert_eq!(second.get(hp), Some(&UiValue::I64(7)));
}

#[test]
fn view_model_and_inspector_options_are_independent() {
    #[derive(UiReflect, UiViewModel)]
    #[view_model(prefix = "layout")]
    struct Panel {
        #[ui(rename = "editor.position")]
        #[view_model(rename = "offset")]
        position: f64,
    }

    let model = Panel { position: 12.0 };
    let mut store = DataStore::new();
    let mut previous = PanelSnapshot::default();
    assert_eq!(model.sync_to_store(&mut store, &mut previous), Ok(1));
    let offset = store.find_path("layout.offset").unwrap();
    assert_eq!(store.get(offset), Some(&UiValue::F64(12.0)));
    assert!(store.find_path("editor.position").is_none());
    assert_eq!(
        Panel::extern_schema_manifest(),
        &[("offset", "layout.offset", "Number")]
    );
    assert_eq!(
        fret_data::UiReflect::get_field(&model, "editor.position"),
        Some(UiValue::F64(12.0))
    );
}

#[test]
fn scalar_codecs_round_trip_through_the_mounted_contract() {
    #[derive(UiViewModel)]
    #[view_model(prefix = "status")]
    struct Status {
        enabled: bool,
        gain: f64,
        ink: Color,
        label: String,
    }

    let source = format!(
        "@fret(1)\n{}\nexport component Main() {{ text &status_label(label, color: ink) }}",
        Status::extern_declarations()
    );
    let module = parse_blueprint(&source).unwrap().compile(&[]).unwrap();
    assert_eq!(Status::verify_extern_schema(&module), Ok(()));
    let ratio = source.replace("gain: Number", "gain: Ratio");
    let ratio_module = parse_blueprint(&ratio).unwrap().compile(&[]).unwrap();
    assert_eq!(
        Status::verify_extern_schema(&ratio_module),
        Err("status.gain")
    );

    let mut model = Status {
        enabled: true,
        gain: 0.5,
        ink: Color::WHITE,
        label: "Ready".into(),
    };
    let mut store = DataStore::new();
    let mut previous = StatusSnapshot::default();
    assert_eq!(model.sync_to_store(&mut store, &mut previous), Ok(4));
    let mut tree = Default::default();
    let mut mount = module
        .mount(&mut tree, &mut store, "Main", Default::default())
        .unwrap();
    let label = mount.named_node("status_label").unwrap();
    assert_eq!(tree.text_content(label).unwrap().as_str(), "Ready");

    model.label = "Playing".into();
    assert_eq!(model.sync_to_store(&mut store, &mut previous), Ok(1));
    mount.flush(&mut tree, &mut store).unwrap();
    assert_eq!(tree.text_content(label).unwrap().as_str(), "Playing");
}

#[test]
fn rejected_values_retry_without_republishing_successful_fields() {
    #[derive(UiViewModel)]
    #[view_model(prefix = "meter")]
    struct Meter {
        enabled: bool,
        gain: f64,
    }

    let mut store = DataStore::new();
    let mut previous = MeterSnapshot::default();
    let mut meter = Meter {
        enabled: true,
        gain: f64::INFINITY,
    };
    assert_eq!(
        meter.sync_to_store(&mut store, &mut previous),
        Err("meter.gain")
    );
    let enabled = store.find_path("meter.enabled").unwrap();
    let gain = store.find_path("meter.gain").unwrap();
    assert_eq!(store.get(enabled), Some(&UiValue::Bool(true)));
    assert_eq!(
        store.inspect_path(gain).unwrap().value,
        InspectedValue::Uninitialized
    );
    assert!(store.set(enabled, UiValue::Bool(false)));

    meter.gain = 0.5;
    assert_eq!(meter.sync_to_store(&mut store, &mut previous), Ok(1));
    assert_eq!(store.get(enabled), Some(&UiValue::Bool(false)));
    assert_eq!(store.get(gain), Some(&UiValue::F64(0.5)));

    meter.gain = f64::NEG_INFINITY;
    assert_eq!(
        meter.sync_to_store(&mut store, &mut previous),
        Err("meter.gain")
    );
    assert_eq!(store.get(gain), Some(&UiValue::F64(0.5)));
    meter.gain = 0.5;
    assert!(store.set(gain, UiValue::F64(0.25)));
    assert_eq!(meter.sync_to_store(&mut store, &mut previous), Ok(0));
    assert_eq!(store.get(gain), Some(&UiValue::F64(0.25)));
}

#[test]
fn rejects_mount_owned_paths_and_retries_against_live_extern_contracts() {
    let hud = Hud {
        hp: 0,
        id: 0,
        caption: None,
    };
    let mut previous = HudSnapshot::default();
    let mut local_store = DataStore::new();
    let local = local_store.path_with_origin("hud.player.hp", PathOrigin::Local);
    assert_eq!(
        hud.sync_to_store(&mut local_store, &mut previous),
        Err("hud.player.hp")
    );
    assert_eq!(local_store.get(local), Some(&UiValue::Null));

    let module = parse_blueprint(
        r#"@fret(1)
extern readonly caption: String = "hud.player.caption"
export component Main() { row }
"#,
    )
    .unwrap()
    .compile(&[])
    .unwrap();
    let mut store = DataStore::new();
    let caption = store.path("hud.player.caption");
    let mut tree = Default::default();
    let mut mount = module
        .mount(&mut tree, &mut store, "Main", Default::default())
        .unwrap();
    assert_eq!(
        hud.sync_to_store(&mut store, &mut previous),
        Err("hud.player.caption")
    );
    assert_eq!(
        store.inspect_path(caption).unwrap().value,
        InspectedValue::Uninitialized
    );

    mount.unmount(&mut tree, &mut store);
    assert_eq!(hud.sync_to_store(&mut store, &mut previous), Ok(0));
    assert_eq!(
        store.inspect_path(caption).unwrap().value,
        InspectedValue::Public(&UiValue::Null)
    );
}

#[test]
fn authored_manifest_round_trips_and_detects_linked_schema_drift() {
    assert_eq!(
        Hud::extern_schema_manifest(),
        &[
            ("hp", "hud.player.hp", "Int"),
            ("player_id", "hud.player.player_id", "u64"),
            ("caption", "hud.player.caption", "String?"),
        ]
    );
    let declarations = Hud::extern_declarations();
    let compile = |declarations: &str| {
        parse_blueprint(&format!(
            "@fret(1)\n{declarations}\nexport component Main() {{ row }}"
        ))
        .unwrap()
        .compile(&[])
        .unwrap()
    };
    assert_eq!(Hud::verify_extern_schema(&compile(&declarations)), Ok(()));
    let alias = declarations
        .replace("hp: Int", "health: HitPoints")
        .replace("player_id: u64", "player_id: RowKey")
        .replace("caption: String?", "caption: Caption?");
    assert_eq!(
        Hud::verify_extern_schema(&compile(&format!(
            "type HitPoints = Int\ntype Caption = String?\n{alias}\nextern extra: Bool\n"
        ))),
        Ok(())
    );
    for (old, new, path) in [
        ("hp: Int", "hp: Number", "hud.player.hp"),
        ("hp: Int", "hp: Int?", "hud.player.hp"),
        ("player_id: u64", "player_id: Int", "hud.player.player_id"),
        ("caption: String?", "caption: String", "hud.player.caption"),
        ("readonly hp:", "hp:", "hud.player.hp"),
        ("readonly hp:", "readonly secret hp:", "hud.player.hp"),
        (
            "readonly hp: Int",
            "readonly hp: Secret<Int>?",
            "hud.player.hp",
        ),
        ("hud.player.hp", "other.player.hp", "hud.player.hp"),
    ] {
        let mismatch = compile(&declarations.replace(old, new));
        assert_eq!(Hud::verify_extern_schema(&mismatch), Err(path));
    }
}
