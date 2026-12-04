use std::{
    borrow::Cow,
    collections::{BTreeMap, HashMap},
    sync::Arc,
};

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

#[test]
fn integer_widths_and_f32_use_checked_canonical_values() {
    #[derive(Default, UiReflect)]
    struct Numbers {
        #[ui(min = -0x7f, max = 0o77)]
        tiny: i8,
        short: i16,
        medium: i32,
        wide: i128,
        size: isize,
        #[ui(max = 0b1111_1111)]
        byte: u8,
        word: u16,
        dword: u32,
        qword: u64,
        largest: u128,
        length: usize,
        #[ui(min = -0x2, max = 0.1)]
        gain: f32,
        unbounded: f32,
        tint: Color,
    }

    let mut model = Numbers::default();
    for (path, number) in [
        ("tiny", -127),
        ("short", i64::from(i16::MIN)),
        ("medium", i64::from(i32::MAX)),
        ("wide", i64::MIN),
        ("size", 12),
        ("byte", 255),
        ("word", i64::from(u16::MAX)),
        ("dword", i64::from(u32::MAX)),
        ("qword", i64::MAX),
        ("largest", i64::MAX),
        ("length", 64),
    ] {
        let value = if matches!(path, "qword" | "length") {
            UiValue::U64(number as u64)
        } else {
            UiValue::I64(number)
        };
        assert!(model.set_field(path, value.clone()), "{path}");
        assert_eq!(model.get_field(path), Some(value), "{path}");
    }
    for (path, value) in [
        ("tiny", UiValue::I64(-128)),
        ("tiny", UiValue::I64(64)),
        ("short", UiValue::I64(32_768)),
        ("byte", UiValue::I64(256)),
        ("word", UiValue::I64(-1)),
        ("length", UiValue::I64(-1)),
        ("qword", UiValue::F64(1.0)),
        ("gain", UiValue::F64(0.1001)),
        ("unbounded", UiValue::F64(f64::MAX)),
        ("unbounded", UiValue::F64(f64::NAN)),
        (
            "tint",
            UiValue::Color(Color::from_linear(0.0, 0.0, 0.0, -0.1)),
        ),
        (
            "tint",
            UiValue::Color(Color::from_linear(0.0, 0.0, 0.0, 1.1)),
        ),
    ] {
        let before = model.get_field(path);
        assert!(!model.set_field(path, value), "{path}");
        assert_eq!(model.get_field(path), before, "{path}");
    }
    model.wide = i128::MIN;
    model.qword = u64::MAX;
    model.largest = u128::MAX;
    assert_eq!(model.get_field("wide"), None);
    assert_eq!(model.get_field("qword"), Some(UiValue::U64(u64::MAX)));
    assert_eq!(model.get_field("largest"), None);
    assert!(model.set_field("gain", UiValue::F64(0.1)));
    assert_eq!(
        model.get_field("gain"),
        Some(UiValue::F64(f64::from(0.1_f32)))
    );
    assert!(model.set_field(
        "tint",
        UiValue::Color(Color::from_linear(2.0, 0.0, 0.0, 1.0))
    ));
}

#[derive(Debug, Default, UiReflect)]
struct Entry {
    #[ui(min = 0x0, label = "Count")]
    count: u16,
    names: Vec<String>,
}

#[test]
fn nested_paths_and_collection_history_restore_without_partial_writes() {
    #[derive(Default, UiReflect)]
    struct Collections {
        #[ui(rename = "scene.items")]
        items: Option<Vec<Entry>>,
        entries: Vec<Option<Entry>>,
        #[ui(read_only)]
        frozen: Option<Vec<Entry>>,
    }

    let mut model = Collections {
        frozen: Some(vec![Entry::default()]),
        ..Collections::default()
    };
    let first = model.schema();
    let second = Collections::default().schema();
    assert!(
        matches!((&first, &second), (Cow::Borrowed(left), Cow::Borrowed(right)) if std::ptr::eq(*left, *right))
    );
    assert!(matches!(&first.fields[0].kind,
        FieldKind::Optional(inner) if matches!(&**inner,
            FieldKind::List(inner) if matches!(&**inner,
                FieldKind::Record(schema) if schema.fields[0].label == "Count"))));

    assert_eq!(model.get_field("scene.items"), Some(UiValue::Null));
    assert!(!model.is_present("scene.items"));
    assert_eq!(model.list_len("scene.items"), None);
    assert!(model.set_present("scene.items", true));
    assert!(model.is_present("scene.items"));
    assert_eq!(model.list_len("scene.items"), Some(0));
    assert!(model.list_push_default("scene.items"));
    assert!(model.list_push_default("scene.items"));
    assert!(model.set_field("scene.items[0].count", UiValue::I64(7)));
    assert!(model.list_push_default("scene.items[0].names"));
    assert!(model.set_field("scene.items[0].names[0]", UiValue::from("name")));
    assert!(model.list_move("scene.items", 0, 1));
    assert_eq!(
        model.get_field("scene.items[1].names[0]"),
        Some(UiValue::from("name"))
    );
    let before = model.get_field("scene.items").unwrap();
    assert!(!model.set_field(
        "scene.items",
        UiValue::from(vec![before.as_list().unwrap()[0].clone(), UiValue::I64(1)])
    ));
    assert_eq!(model.get_field("scene.items"), Some(before.clone()));
    assert!(model.list_remove("scene.items", 1));
    assert!(model.set_field("scene.items", before.clone()));
    assert_eq!(model.get_field("scene.items"), Some(before));
    assert!(model.set_present("scene.items", false));
    assert_eq!(model.get_field("scene.items[0].count"), None);
    assert!(!model.set_field("scene.items[0].count", UiValue::I64(9)));

    assert!(model.list_push_default("entries"));
    assert_eq!(model.get_field("entries[0]"), Some(UiValue::Null));
    assert!(model.set_present("entries[0]", true));
    assert!(model.set_field("entries[0].count", UiValue::I64(4)));
    assert_eq!(model.list_len("entries[0].names"), Some(0));
    assert!(!model.set_field("entries[0]count", UiValue::I64(9)));
    assert!(!model.list_remove("entries", 1));
    assert!(!model.list_move("entries", 0, 1));
    assert!(!model.set_present("frozen", false));
    assert!(!model.list_push_default("frozen"));
    assert!(!model.set_field("frozen[0].count", UiValue::I64(9)));
    assert_eq!(model.get_field("frozen[0].count"), Some(UiValue::I64(0)));
}

#[test]
fn maps_route_canonical_escaped_and_numeric_keys() {
    #[derive(Default, UiReflect)]
    struct Maps {
        table: HashMap<String, Entry>,
        indexed: BTreeMap<i16, Vec<bool>>,
    }

    let key = "name.[]\"\\\n\0\u{7f}λ";
    let mut model = Maps {
        table: HashMap::from([(key.into(), Entry::default())]),
        indexed: BTreeMap::from([(-27, vec![false])]),
    };
    let entry = fret_data::reflect::map_entry_path("table", key);
    let count = format!("{entry}.count");
    assert_eq!(model.map_keys("table"), Some(vec![SmolStr::new(key)]));
    assert!(model.set_field(&count, UiValue::I64(12)));
    assert_eq!(model.get_field(&count), Some(UiValue::I64(12)));
    assert!(!model.set_field(&format!("{entry}count"), UiValue::I64(9)));
    assert_eq!(model.get_field("table[\"bad\\q\"].count"), None);
    assert_eq!(model.map_keys("indexed"), Some(vec![SmolStr::new("-27")]));
    let indexed = fret_data::reflect::map_entry_path("indexed", "-27");
    assert!(model.list_push_default(&indexed));
    assert!(model.set_field(&format!("{indexed}[1]"), UiValue::Bool(true)));
    assert_eq!(model.indexed[&-27], [false, true]);
    assert_eq!(model.get_field("indexed[-27][0]"), None);
    assert_eq!(model.get_field("indexed[\"-027\"][0]"), None);
    let snapshot = model.get_field("indexed").unwrap();
    model.indexed.clear();
    assert!(model.set_field("indexed", snapshot.clone()));
    assert_eq!(model.get_field("indexed"), Some(snapshot));
}

#[test]
fn map_keys_and_presence_do_not_depend_on_encodable_values() {
    #[derive(UiReflect)]
    struct Maps {
        large: BTreeMap<u128, u128>,
        optional: Option<i128>,
    }

    let model = Maps {
        large: BTreeMap::from([(u128::MAX, u128::MAX)]),
        optional: Some(i128::MIN),
    };
    assert_eq!(model.get_field("large"), None);
    assert_eq!(model.get_field("optional"), None);
    assert!(model.is_present("optional"));
    assert_eq!(
        model.map_keys("large"),
        Some(vec![SmolStr::new(u128::MAX.to_string())]),
    );
}

#[test]
fn tuple_const_array_and_non_exhaustive_enum_are_reflectable() {
    #[non_exhaustive]
    #[derive(Debug, UiReflect)]
    enum Axis {
        Local,
        #[ui(label = "World space")]
        World,
    }

    const OFFSET: usize = 1;
    #[non_exhaustive]
    #[derive(UiReflect)]
    struct Tuple(
        Axis,
        #[ui(skip)] bool,
        #[ui(rename = "external")]
        #[ui(non_exhaustive, variants(NotFound, PermissionDenied = "Denied"))]
        std::io::ErrorKind,
        [::core::primitive::f32; OFFSET + 2],
    );

    let mut model = Tuple(
        Axis::Local,
        false,
        std::io::ErrorKind::Interrupted,
        [0.0; 3],
    );
    assert_eq!(model.get_field("1"), None);
    assert!(!model.1);
    assert_eq!(model.get_field("external"), None);
    assert!(model.set_field("external", UiValue::from("Denied")));
    assert_eq!(model.2, std::io::ErrorKind::PermissionDenied);
    assert!(model.set_field("0.variant", UiValue::from("World space")));
    assert!(matches!(model.0, Axis::World));
    assert_eq!(
        model.get_field("0.variant"),
        Some(UiValue::from("World space"))
    );
    assert!(model.set_field("3", UiValue::Vec3([1.0; 3])));
    assert_eq!(model.3, [1.0; 3]);
}

#[test]
fn const_generic_vector_schemas_do_not_leak_between_instantiations() {
    #[derive(UiReflect)]
    struct Vector<const LENGTH: usize>([f32; LENGTH]);

    let mut two = Vector([0.0; 2]);
    let mut four = Vector([0.0; 4]);
    assert_eq!(
        two.schema().fields[0].kind,
        FieldKind::Vec2 { drag_speed: 0.1 }
    );
    assert_eq!(
        four.schema().fields[0].kind,
        FieldKind::Vec4 { drag_speed: 0.1 }
    );
    assert!(!two.set_field("0", UiValue::Vec4([1.0; 4])));
    assert!(!four.set_field("0", UiValue::Vec4([f32::NAN; 4])));
    assert!(four.set_field("0", UiValue::Vec4([1.0; 4])));
    assert_eq!(two.get_field("0"), Some(UiValue::Vec2([0.0; 2])));
    assert_eq!(four.get_field("0"), Some(UiValue::Vec4([1.0; 4])));
}
