use std::sync::Arc;

use fret_data::{FieldKind, UiReflect, UiValue};
use fret_derive::UiReflect;
use fret_render::Color;
use smol_str::SmolStr;

#[derive(Debug, PartialEq)]
enum Mode {
    Local,
    World,
}

#[derive(Debug, UiReflect)]
struct Scene<T> {
    enabled: bool,
    #[ui(rename = "scene.name", label = "Display name", category = "Identity")]
    name: String,
    shared: Arc<str>,
    short: SmolStr,
    #[ui(min = -9223372036854775808, max = 9007199254740993)]
    count: i64,
    #[ui(min = -1.5, max = 2, drag_speed = 0.025)]
    gain: f64,
    #[ui(drag_speed = 0.25)]
    offset: [f32; 2],
    position: [f32; 3],
    rotation: [f32; 4],
    tint: Color,
    #[ui(variants(Local, World = "World space"))]
    mode: Mode,
    #[ui(read_only)]
    r#type: i64,
    #[ui(skip)]
    hidden: T,
}

fn scene() -> Scene<Vec<u8>> {
    Scene {
        enabled: false,
        name: "起点".into(),
        shared: "shared".into(),
        short: "short".into(),
        count: 0,
        gain: 0.0,
        offset: [0.0; 2],
        position: [0.0; 3],
        rotation: [0.0; 4],
        tint: Color::BLACK,
        mode: Mode::Local,
        r#type: 42,
        hidden: vec![1],
    }
}

#[test]
fn schema_describes_types_labels_and_access_in_field_order() {
    let schema = scene().schema();
    assert_eq!(schema.type_name, "Scene");
    let fields = schema.into_owned().fields;
    assert_eq!(
        fields
            .iter()
            .map(|field| field.path.as_str())
            .collect::<Vec<_>>(),
        [
            "enabled",
            "scene.name",
            "shared",
            "short",
            "count",
            "gain",
            "offset",
            "position",
            "rotation",
            "tint",
            "mode",
            "type"
        ]
    );
    assert_eq!(fields[1].label, "Display name");
    assert_eq!(fields[1].category.as_deref(), Some("Identity"));
    assert_eq!(
        fields
            .into_iter()
            .map(|field| (field.kind, field.read_only))
            .collect::<Vec<_>>(),
        [
            (FieldKind::Bool, false),
            (FieldKind::String, false),
            (FieldKind::String, false),
            (FieldKind::String, false),
            (
                FieldKind::Int {
                    min: Some(i64::MIN),
                    max: Some(9_007_199_254_740_993)
                },
                false
            ),
            (
                FieldKind::Float {
                    min: Some(-1.5),
                    max: Some(2.0),
                    drag_speed: 0.025
                },
                false
            ),
            (FieldKind::Vec2 { drag_speed: 0.25 }, false),
            (FieldKind::Vec3 { drag_speed: 0.1 }, false),
            (FieldKind::Vec4 { drag_speed: 0.1 }, false),
            (FieldKind::Color, false),
            (
                FieldKind::Enum(vec!["Local".into(), "World space".into()]),
                false
            ),
            (
                FieldKind::Int {
                    min: None,
                    max: None
                },
                true
            ),
        ]
    );
}

#[test]
fn every_supported_field_round_trips_its_canonical_value() {
    let mut model = scene();
    let initial = [
        ("enabled", UiValue::Bool(false)),
        ("scene.name", UiValue::Str("起点".into())),
        ("shared", UiValue::Str("shared".into())),
        ("short", UiValue::Str("short".into())),
        ("count", UiValue::I64(0)),
        ("gain", UiValue::F64(0.0)),
        ("offset", UiValue::Vec2([0.0; 2])),
        ("position", UiValue::Vec3([0.0; 3])),
        ("rotation", UiValue::Vec4([0.0; 4])),
        ("tint", UiValue::Color(Color::BLACK)),
        ("mode", UiValue::Str("Local".into())),
    ];
    let updates = [
        UiValue::Bool(true),
        UiValue::Str("终点".into()),
        UiValue::Str("long enough to use the shared allocation".into()),
        UiValue::Str("new".into()),
        UiValue::I64(9_007_199_254_740_993),
        UiValue::F64(-1.5),
        UiValue::Vec2([1.0, 2.0]),
        UiValue::Vec3([3.0, 4.0, 5.0]),
        UiValue::Vec4([6.0, 7.0, 8.0, 9.0]),
        UiValue::Color(Color::WHITE),
        UiValue::Str("World space".into()),
    ];
    for ((path, original), value) in initial.into_iter().zip(updates) {
        assert_eq!(model.get_field(path), Some(original));
        assert!(model.set_field(path, value.clone()), "{path}");
        assert_eq!(model.get_field(path), Some(value));
    }
    assert_eq!(model.mode, Mode::World);
    assert!(model.set_field("count", UiValue::I64(i64::MIN)));
    assert_eq!(model.count, i64::MIN);
}

#[test]
fn rejected_writes_leave_the_model_unchanged() {
    let mut model = scene();
    for (path, invalid) in [
        ("type", UiValue::I64(1)),
        ("hidden", UiValue::Bool(true)),
        ("name", UiValue::Str("wrong path".into())),
        ("enabled", UiValue::I64(1)),
        ("scene.name", UiValue::Bool(true)),
        ("shared", UiValue::Bool(true)),
        ("short", UiValue::Bool(true)),
        ("count", UiValue::F64(0.0)),
        ("count", UiValue::I64(9_007_199_254_740_994)),
        ("gain", UiValue::I64(1)),
        ("gain", UiValue::F64(f64::NAN)),
        ("gain", UiValue::F64(-1.6)),
        ("gain", UiValue::F64(2.1)),
        ("offset", UiValue::Vec3([0.0; 3])),
        ("offset", UiValue::Vec2([f32::INFINITY, 0.0])),
        ("position", UiValue::Vec2([0.0; 2])),
        ("rotation", UiValue::Vec3([0.0; 3])),
        ("tint", UiValue::Vec4([0.0; 4])),
        ("mode", UiValue::Str("World".into())),
    ] {
        let before = model.get_field(path);
        assert!(!model.set_field(path, invalid), "{path}");
        assert_eq!(model.get_field(path), before);
    }
    assert_eq!(model.get_field("type"), Some(UiValue::I64(42)));
    assert_eq!(model.get_field("hidden"), None);
    assert_eq!(model.hidden, vec![1]);
    assert_eq!(model.get_field("name"), None);
}

#[test]
fn all_read_only_fields_expand_with_an_aliased_data_crate() {
    use fret_data as model_api;

    #[derive(Debug, UiReflect)]
    #[ui(data_crate = model_api)]
    struct Entity {
        #[ui(read_only)]
        active: bool,
    }

    let mut entity = Entity { active: true };
    assert!(!entity.set_field("active", UiValue::Bool(false)));
    assert_eq!(entity.get_field("active"), Some(UiValue::Bool(true)));
}

#[test]
fn reflect_supports_types_and_array_lengths_forwarded_by_macros() {
    macro_rules! model {
        ($scalar:ty, $length:expr, $vector:ty, $plain:ty, $shared:ty) => {
            #[derive(Debug, Default, UiReflect)]
            struct Model {
                offset: [$scalar; $length],
                vector: $vector,
                active: $plain,
                name: Arc<$shared>,
            }
        };
    }
    model!(f32, 2, [f32; 3], bool, str);
    let mut model = Model::default();
    let offset = UiValue::Vec2([3.0, 5.0]);
    assert!(model.set_field("offset", offset.clone()));
    assert!(!model.set_field("offset", UiValue::Vec2([f32::NAN, 0.0])));
    assert_eq!(model.get_field("offset"), Some(offset));
    assert!(model.set_field("vector", UiValue::Vec3([1.0; 3])));
    assert!(model.set_field("active", UiValue::Bool(true)));
    assert!(model.set_field("name", UiValue::Str("macro".into())));
}
