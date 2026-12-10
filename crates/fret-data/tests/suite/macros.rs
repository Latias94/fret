use fret_data as data;

data::fret_paths! {
    #[doc = "Paths for HUD state."]
    #[repr(C)]
    pub struct HudPaths {
        pub paused: bool = "hud.paused",
        pub health: i32 = "hud.health",
    }
}

data::fret_actions! {
    #[cfg_attr(test, repr(C))]
    pub struct HudActions {
        pub resume = "hud.resume",
        pub close = "hud.close",
    }
}

mod external {
    #![no_implicit_prelude]

    extern crate core;
    extern crate fret_data as data;
    extern crate std;

    struct DataStore;
    struct FieldMeta;
    struct UiSchema;
    struct ActionInterner;
    struct PathKey;
    struct ActionId;

    data::fret_paths! {
        #[doc = "Unavailable paths."]
        #[cfg(any())]
        pub struct HiddenPaths { pub missing: MissingType = "unavailable" }
    }
    data::fret_actions! {
        #[cfg_attr(test, doc = "Unavailable actions.", cfg_attr(test, cfg(not(test))))]
        pub struct HiddenActions { pub missing = 0 }
    }
    data::fret_paths! {
        #[repr(C)]
        struct ExternalPaths { visible: bool = "visible" }
    }
    data::fret_paths! {
        #[cfg_attr(test, repr(C))]
        struct EmptyPaths {}
    }
    data::fret_actions! {
        #[doc = "Visible actions."]
        pub struct ExternalActions { pub open = "kit.open" }
    }

    #[test]
    fn expands_without_a_prelude_or_unqualified_fret_types() {
        let _ = (
            DataStore,
            FieldMeta,
            UiSchema,
            ActionInterner,
            PathKey,
            ActionId,
        );
        let mut store = data::DataStore::new();
        let paths = ExternalPaths::intern(&mut store);
        let _ = store.set_typed(paths.visible, true);
        core::assert_eq!(
            store.get_typed(paths.visible),
            core::option::Option::Some(true)
        );
        let actions = ExternalActions::intern(store.action_interner_mut());
        core::assert_eq!(
            store.action_interner().resolve(actions.open),
            core::option::Option::Some("kit.open")
        );
        let schema = data::fret_schema!("External";
            "visible" => "Visible", data::FieldKind::Bool, category = "State";
            "label" => "Label", data::FieldKind::String;
        );
        core::assert_eq!(
            schema.fields[0].category.as_deref(),
            core::option::Option::Some("State")
        );
        core::assert_eq!(schema.fields[1].category, core::option::Option::None);
    }

    #[test]
    fn empty_paths_preserve_intern_arity_without_adding_paths() {
        let mut store = data::DataStore::new();
        let before = core::iter::Iterator::count(store.inspect_paths(usize::MAX));
        let EmptyPaths {} = EmptyPaths::intern(&mut store);
        core::assert_eq!(
            core::iter::Iterator::count(store.inspect_paths(usize::MAX)),
            before
        );
    }
}

#[test]
fn macros_use_canonical_handles_and_schema_types() {
    let mut store = data::DataStore::new();
    let paths = HudPaths::intern(&mut store);
    let _ = store.set_typed(paths.health, 25);
    let _ = store.set_typed(paths.paused, true);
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
