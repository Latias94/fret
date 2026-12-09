#![no_implicit_prelude]

extern crate core;
extern crate fret_data as data;
extern crate fret_derive as derive;
extern crate std;

mod model {
    #[derive(::derive::UiReflect)]
    #[ui(data_crate = ::data)]
    pub struct Vec {
        pub enabled: ::core::primitive::bool,
    }
}

#[derive(::derive::UiReflect)]
#[ui(data_crate = ::data)]
struct Settings {
    #[ui(min = 0b10, max = 0o7)]
    level: ::core::primitive::u8,
    mode: ::core::option::Option<::std::string::String>,
    points: ::std::vec::Vec<[::core::primitive::f32; 2]>,
    flags: ::std::collections::BTreeMap<::std::string::String, ::core::primitive::bool>,
    custom: model::Vec,
}

#[test]
fn qualification_does_not_require_the_callers_prelude() {
    let mut settings = Settings {
        level: 2,
        mode: ::core::option::Option::None,
        points: ::std::vec::Vec::new(),
        flags: ::std::collections::BTreeMap::new(),
        custom: model::Vec { enabled: false },
    };
    ::core::assert!(::data::UiReflect::set_field(
        &mut settings,
        "level",
        ::data::UiValue::I64(7)
    ));
    ::core::assert!(!::data::UiReflect::set_field(
        &mut settings,
        "level",
        ::data::UiValue::I64(8)
    ));
    ::core::assert!(::data::UiReflect::set_present(&mut settings, "mode", true));
    ::core::assert!(::data::UiReflect::list_push_default(
        &mut settings,
        "points"
    ));
    ::core::assert!(::data::UiReflect::set_field(
        &mut settings,
        "points[0]",
        ::data::UiValue::Vec2([1.0, 2.0])
    ));
    ::core::assert!(::data::UiReflect::set_field(
        &mut settings,
        "custom.enabled",
        ::data::UiValue::Bool(true)
    ));
    ::core::assert!(settings.custom.enabled);
    ::core::assert_eq!(
        ::data::UiReflect::map_keys(&settings, "flags"),
        ::core::option::Option::Some(::std::vec::Vec::new())
    );
}

type String = ::std::string::String;
type Option = ::core::primitive::bool;

#[derive(::derive::UiViewModel)]
#[view_model(prefix = "panel", data_crate = ::data, snapshot = PanelState)]
struct Panel {
    r#type: ::core::primitive::u64,
    previous: Option,
    store: String,
    #[view_model(skip)]
    hidden: ::std::cell::Cell<::core::primitive::u8>,
}

#[test]
fn view_model_works_with_aliased_crates_and_shadowed_names() {
    let model = Panel {
        r#type: 42,
        previous: false,
        store: ::core::convert::From::from("Ready"),
        hidden: ::std::cell::Cell::new(1),
    };
    let mut store = ::data::DataStore::new();
    let mut previous = <PanelState as ::core::default::Default>::default();
    ::core::assert_eq!(
        model.sync_to_store(&mut store, &mut previous),
        ::core::result::Result::Ok(3)
    );
    ::core::assert_eq!(model.hidden.get(), 1);
    ::core::assert_eq!(
        Panel::extern_schema_manifest(),
        &[
            ("type", "panel.type", "u64"),
            ("previous", "panel.previous", "Bool"),
            ("store", "panel.store", "String"),
        ]
    );
}
