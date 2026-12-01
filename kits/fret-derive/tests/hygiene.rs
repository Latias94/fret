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
