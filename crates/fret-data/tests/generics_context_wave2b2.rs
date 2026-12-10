//! Generic specialization and its ABI v1 projections.

use fret_compiler::{CompileOptions, MemoryPackageFs, compile_package};
use fret_core::{NodeId, UiTree};
use fret_data::{DataStore, UiValue, omega::OmegaBundle};
use fret_loader::{MountProfile, NominalTypeKind};

mod support;

fn text(tree: &UiTree, node: NodeId) -> &str {
    tree.text_content(node).unwrap().as_str()
}

#[test]
fn inferred_and_explicit_generic_components_project_their_typed_slots() {
    let source = r#"@fret(1)
struct User { name: String }
struct OptionRow<T> { id: u64, label: String, value: T, disabled: Bool = false }
type Options<T> = List<OptionRow<T>>
component Select<T>(options: Options<T>) {
    col {
        for opt in options key opt.id {
            slot item(option: opt) { text(opt.label) }
        }
    }
}
export component Main() {
    let options: Options<User> = [{id: 1u64, label: "First", value: {name: "Ada"}}]
    Select &inferred(options: options) {
        fill item(option: opt) {
            text(f"{opt.value.name}:{opt.disabled ? "disabled" : "enabled"}")
        }
    }
    Select::<User> &explicit(options: options)
    Select::<User> &empty(options: [])
}
"#;
    let mut fs = MemoryPackageFs::new();
    fs.insert_text(
        "fret.toml",
        "[package]\nname = 'generic_app'\nversion = '1.0.0'\nrole = 'app'\nentry = 'main.fret'\n",
    );
    fs.insert_text("main.fret", source);
    let image = compile_package(&fs, "", None, &CompileOptions::default());
    let bytes = image
        .fretb
        .unwrap_or_else(|| panic!("{:#?}", image.diagnostics));
    for bundle in [
        OmegaBundle::compile_single_module(source).unwrap(),
        OmegaBundle::from_fretb(&bytes, &MountProfile::default()).unwrap(),
    ] {
        let mut tree = UiTree::new();
        let mut store = DataStore::new();
        let mount = bundle
            .mount("Main", &mut tree, &mut store, Default::default())
            .unwrap();
        for (name, value) in [("inferred", "Ada:enabled"), ("explicit", "First")] {
            let col = mount.named_node(name).unwrap();
            let &[child] = tree.children(col) else {
                panic!("one row for {name}")
            };
            assert_eq!(text(&tree, child), value);
        }
        assert!(tree.children(mount.named_node("empty").unwrap()).is_empty());
    }
}

#[test]
fn generic_function_arguments_infer_from_inputs_and_enums_from_expected_results() {
    let value = support::evaluate(
        r#"
enum AsyncState<T> { Idle, Ready(T) }
fn first<T>(values: List<T>) -> T? = values[0]
fn idle<T>() -> AsyncState<T> = .Idle
const waiting: AsyncState<String> = idle::<String>()
const done: AsyncState<String> = .Ready("ready")
"#,
        "String",
        r#"match (waiting, done) { (.Idle, .Ready(value)) => first([value]) ?? "empty", _ => "error" }"#,
    );
    assert_eq!(value, UiValue::from("ready"));
}

#[test]
fn generic_defaults_and_spreads_keep_the_instantiated_field_type() {
    let value = support::evaluate(
        r#"
struct Boxed<T> { value: T, count: Int = 7 }
fn unbox<T>(item: Boxed<T>) -> T = item.value
const seed: Boxed<Int> = {value: 42}
const copy: Boxed<Int> = {count: 3, ...seed}
"#,
        "(Int, Int, Int)",
        "(unbox(copy), seed.count, copy.count)",
    );
    assert_eq!(value, UiValue::List([42.into(), 7.into(), 7.into()].into()));
}

#[test]
fn generic_signature_rejects_opaque_operations_and_unsupported_instantiations() {
    for body in [
        "fn invalid<T>(x: T) -> Int = x.field\nconst rejected: Int = invalid(1)",
        "fn invalid<T>(x: T) -> T = x + x\nconst rejected: Bool = invalid(false)",
        "fn invalid<T>(x: T) -> T? = x[0]\nconst rejected: Int? = invalid(1)",
        "fn invalid<T>(x: T) -> Int = match x { 1 => 1, _ => 0 }\nconst rejected: Int = invalid(false)",
        "fn optional<T>(x: T) -> T? = null\nfn invalid<T>(x: T) -> T = optional(x)\nconst rejected: Int = invalid(1)",
        "extern readonly ambient: Int\nfn invalid<T>(x: T) -> Int = ambient\nconst rejected: Int = invalid(1)",
        "struct Boxed<T, T> { value: T }",
        "component Select<T>(items: List<T>) { row }\nexport component Entry() { Select(items: []) }",
        "component Recurse<T>() { Recurse::<List<T>>() }\nexport component Entry() { Recurse::<Int>() }",
        "struct Bad<T> { next: Bad<List<T>>? }\nextern readonly bad: Bad<Int>",
        "extern readonly unknown: T",
    ] {
        let source = format!("@fret(1)\n{body}\nexport component Main() {{ row }}");
        let error = OmegaBundle::compile_single_module(&source)
            .expect_err(&format!("expected rejection: {body}"));
        assert!(error.diagnostic_code().starts_with('E'), "{body}: {error}");
    }
}

#[test]
fn context_type_is_resolved_before_lexical_channels_are_used() {
    let valid = r#"@fret(1)
context counter: Int? = null
component Reader() {
    consume counter as current: Int? = 5
    text(f"{current ?? -1}")
}
export component Main() {
    state count: Int? = 8
    provide counter <=> count
    Reader()
}
"#;
    OmegaBundle::compile_single_module(valid).unwrap();
    for (before, after) in [
        ("current: Int?", "current: Bool"),
        ("current: Int? = 5", "current: Int? = false"),
        ("provide counter <=> count", "provide counter: true"),
        ("provide counter <=> count", "provide unknown: 6"),
    ] {
        let edited = valid.replace(before, after);
        assert!(
            OmegaBundle::compile_single_module(&edited).is_err(),
            "{edited}"
        );
    }
}

#[test]
fn generic_instance_state_migrates_independently_per_specialization() {
    let source = r#"@fret(1)
component Counter<T>(initial: T, title: String) {
    state value: T = initial
    text(f"{title}: {value}")
}
export component Main() {
    Counter::<Int> &left(initial: 7, title: "count")
    Counter::<String> &right(initial: "seed", title: "draft")
}
"#;
    let bundle = OmegaBundle::compile_single_module(source).unwrap();
    let revised = OmegaBundle::compile_single_module(
        &source
            .replace("initial: 7", "initial: 99")
            .replace("count\"", "total\""),
    )
    .unwrap();
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mut mount = bundle
        .mount("Main", &mut tree, &mut store, Default::default())
        .unwrap();
    let left = mount.named_node("left").unwrap();
    let right = mount.named_node("right").unwrap();
    assert_eq!(text(&tree, left), "count: 7");
    assert_eq!(text(&tree, right), "draft: seed");
    mount
        .reload(&revised, "Main", &mut tree, &mut store, Default::default())
        .unwrap();
    assert_eq!(mount.named_node("left"), Some(left));
    assert_eq!(mount.named_node("right"), Some(right));
    assert_eq!(text(&tree, left), "total: 7");
    assert_eq!(text(&tree, right), "draft: seed");
}

#[test]
fn nested_generic_record_and_enum_keep_their_shapes_in_abi_v1() {
    let bundle = OmegaBundle::compile_single_module(
        r#"@fret(1)
struct Boxed<T> { item: T, count: u64 }
enum Status<T> { Empty, Ready(T) }
export component Main() {
    out sample: Status<Boxed<List<Int?>>> = .Ready({item: [null, 1], count: 2u64})
    row
}
"#,
    )
    .unwrap();
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mount = bundle
        .mount("Main", &mut tree, &mut store, Default::default())
        .unwrap();
    let [port] = mount.entry_ports() else {
        panic!("one exported output")
    };
    let output_type = (0..)
        .map_while(|id| bundle.dag(id))
        .map(|dag| dag.result_ty)
        .find(|&ty| bundle.nominal_kind(ty) == Some(NominalTypeKind::Enum))
        .expect("the enum output has a typed DAG");
    let record = bundle.child_type(output_type, 1).unwrap();
    assert_eq!(bundle.nominal_kind(record), Some(NominalTypeKind::Struct));
    let list = bundle.child_type(record, 0).unwrap();
    assert_eq!(bundle.nominal_kind(list), Some(NominalTypeKind::List));
    let expected = UiValue::List(
        [
            UiValue::U64(1),
            UiValue::List(
                [
                    UiValue::List([UiValue::Null, 1.into()].into()),
                    UiValue::U64(2),
                ]
                .into(),
            ),
        ]
        .into(),
    );
    assert_eq!(mount.output(port.port_id), Some(&expected));
}
