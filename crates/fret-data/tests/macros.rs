use fret_data as data;

data::fret_paths! {
    pub struct HudPaths {
        pub paused: bool = "hud.paused",
        pub health: i32 = "hud.health",
    }
}

data::fret_actions! {
    pub struct HudActions {
        pub resume = "hud.resume",
        pub close = "hud.close",
    }
}

#[test]
fn macros_use_canonical_handles_and_schema_types() {
    let mut store = data::DataStore::new();
    let paths = HudPaths::intern(&mut store);
    store.set_typed(paths.health, 25);
    store.set_typed(paths.paused, true);
    let paths = HudPaths::intern(&mut store);
    assert_eq!(store.get_typed(paths.health), Some(25));
    assert_eq!(store.get_typed(paths.paused), Some(true));

    let existing = store.action_interner_mut().intern("hud.close");
    let actions = HudActions::intern(store.action_interner_mut());
    assert_eq!(actions.close, existing);
    assert_eq!(
        store.action_interner().resolve(actions.resume),
        Some("hud.resume")
    );

    let schema = data::fret_schema!("Hud";
        "hud.paused" => "Paused", data::FieldKind::Bool;
        "hud.health" => "Health", data::FieldKind::Int { min: Some(0), max: Some(100) },
            category = "Status", read_only = true;
    );
    let [paused, health] = schema.fields.as_slice() else {
        panic!("expected two fields")
    };
    assert_eq!(schema.type_name, "Hud");
    assert_eq!(paused.path, "hud.paused");
    assert!(!paused.read_only);
    assert!(paused.category.is_none());
    assert_eq!(health.label, "Health");
    assert!(health.read_only);
    assert_eq!(health.category.as_deref(), Some("Status"));
}
