use fret_core::{ActiveInputDevice, InputEvent, NodeKind, SeatId, UiAction, UiTree, UiValue};
use fret_data::{
    DataStore, SandboxPolicy, parse_blueprint,
    patch::{CompiledIr, patch_blueprint},
};

fn compile(source: &str) -> std::sync::Arc<fret_data::patch::CompiledModule> {
    parse_blueprint(source).unwrap().compile(&[]).unwrap()
}

fn portable(
    program: &fret_data::patch::CompiledModule,
) -> (Vec<u8>, std::sync::Arc<fret_data::patch::CompiledModule>) {
    let digest = "0".repeat(64);
    let manifest = program
        .engine_schema_manifest(
            1,
            fret_data::schema::EngineRegistryPins {
                intrinsics: digest.clone(),
                codecs: digest.clone(),
                directives: digest.clone(),
                capabilities: digest.clone(),
                reflection: digest,
            },
        )
        .unwrap();
    let (ir, _) = program.compiled_ir().unwrap();
    let bytes = ir.to_fretb(&manifest, &[]).unwrap();
    let loaded =
        CompiledIr::load_fretb(&bytes, &manifest, &[], &SandboxPolicy::trusted(), None).unwrap();
    (bytes, loaded)
}

fn rejected(body: &str, message: &str) {
    let source = format!("@fret(1)\n{body}\n");
    let error = parse_blueprint(&source)
        .and_then(|blueprint| blueprint.compile(&[]))
        .unwrap_err();
    assert!(error.message.contains(message), "{body}\n{error:?}");
}

#[test]
fn generic_envelope_infers_value_type_and_projects_typed_slots() {
    let source = r#"@fret(1)
struct User { name: String }
action chosen(String)
export struct SelectOption<T> {
    id: RowKey
    label: String
    value: T
    disabled: Bool = false
}
type Options<T> = List<SelectOption<T>>
export template Select<T> {
    param options: Options<T>
    event select(option: SelectOption<T>)
    for opt in (options) key (opt.id) {
        @bounded(max: 8)
        button { key: "select"; on click => emit self::select(option: opt) }
        slot item(opt) { text(opt.label) }
    }
}
template Main {
    let user: User = {name: "Ada"}
    let options: Options<User> = [{id: "ada", label: "First", value: user}]
    Select(options: options) {
        on select(option) => emit chosen(option.value.name)
        slot item(opt) {
            text(f"{opt.value.name}:{opt.disabled ? "disabled" : "enabled"}") { key: "user" }
        }
    }
    Select::<User>(options: [])
}
"#;
    let program = compile(source);
    let (_, loaded) = portable(&program);
    for program in [program, loaded] {
        let mut tree = UiTree::new();
        let mut store = DataStore::new();
        let mount = program
            .mount(&mut tree, &mut store, "Main", Default::default())
            .unwrap();
        let row = tree.find_by_key(mount.root(), "user").unwrap();
        assert_eq!(tree.kind(row), Some(&NodeKind::Text("Ada:enabled".into())));
        assert!(!program.is_entry_template("Select"));
        let button = tree.find_by_key(mount.root(), "select").unwrap();
        assert!(tree.set_focus_for_seat(mount.root(), SeatId::PRIMARY, button));
        let _ = tree.dispatch(
            mount.root(),
            InputEvent::Confirm {
                seat: SeatId::PRIMARY,
                device: ActiveInputDevice::Keyboard,
            },
            Default::default(),
        );
        let frame = store.publish_frame(&mut tree, []).unwrap();
        assert!(
            matches!(frame.into_actions().collect::<Vec<_>>().as_slice(), [UiAction::Trigger { action, payload: Some(payload), .. }]
        if store.action_interner().resolve(*action) == Some("chosen") && payload == &UiValue::from("Ada"))
        );
    }
}

#[test]
fn generic_functions_and_enums_infer_from_inputs_and_expected_results() {
    let program = compile(
        r#"@fret(1)
enum AsyncState<T> { Idle, Ready(T) }
fn first<T>(list: List<T>) -> T? = list[0]
fn idle<T>() -> AsyncState<T> = AsyncState::Idle
fn eq<T>(x: T, y: T) -> Bool = x == y
const waiting: AsyncState<String> = idle()
const done: AsyncState<String> = AsyncState::Ready("ready")
const explicit: AsyncState<String> = AsyncState::<String>::Idle
const result: String = match (waiting, done, explicit) {
    (AsyncState::Idle, Ready(value), Idle) => first([value]) ?? "empty",
    _ => "error"
}
template Main { text(eq(result, "ready") ? result : "error") { key: "result" } }
"#,
    );
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mount = program
        .mount(&mut tree, &mut store, "Main", Default::default())
        .unwrap();
    let node = tree.find_by_key(mount.root(), "result").unwrap();
    assert_eq!(tree.kind(node), Some(&NodeKind::Text("ready".into())));
}

#[test]
fn generic_rejections_are_link_errors() {
    for (source, diagnostic) in [
        ("fn invalid<T>(x: T) -> Int = x.field", "opaque"),
        ("fn invalid<T>(x: T) -> T = x + x", "opaque"),
        ("fn invalid<T>(x: T) -> T? = x[0]", "opaque"),
        (
            "fn invalid<T>(x: T) -> Int = match (x) { 1 => 1, _ => 0 }",
            "match domain",
        ),
        (
            "fn invalid<T>(x: T) -> T? = null; fn not_optional<T>(x: T) -> T = invalid(x)",
            "expression type does not match its declaration",
        ),
        (
            "extern ambient: Int; fn invalid<T>(x: T) -> Int = ambient",
            "pure expression",
        ),
        ("struct Boxed<T, T> { value: T }", "unique"),
        (
            "enum AsyncState<T> { Idle }; template Main { let s = AsyncState::Idle; box }",
            "turbofish",
        ),
        (
            "template Select<T> { param options: List<T>; box }; template Main { Select(options: []) }",
            "turbofish",
        ),
        (
            "template A<T> { A::<List<T>>() }; template Main { A::<Int>() }",
            "polymorphic recursion",
        ),
        (
            "struct Bad<T> { next: Bad<List<T>>? }; extern bad: Bad<Int>",
            "polymorphic recursion",
        ),
        (
            "fn a<T>(x: T) -> Int = b([x]); fn b<T>(x: T) -> Int = a([x]); const k: Int = a(1)",
            "polymorphic recursion",
        ),
        ("extern value: T", "unknown type"),
        (
            "struct Boxed<T> { item: T }; action report(Boxed<NodeRef>)",
            "non-wire capability",
        ),
        (
            "fn eq<T>(a: T, b: T) -> Bool = a == b; extern a: Texture; template Main { if (eq(a, a)) { box } }",
            "value-comparable",
        ),
    ] {
        rejected(source, diagnostic);
    }
}

#[test]
fn nominal_context_precedence_supports_null_and_lazy_local_defaults() {
    let program = compile(
        r#"@fret(1)
fn base() -> Int = 4
context counter: Int? = base()
template UseDefault {
    consume counter as value
    text(f"{value ?? -1}") { key: "default" }
}
template UseFallback {
    param denominator: Int
    consume counter as value: Int? = 15 % denominator
    text(f"{value ?? -1}") { key: "fallback" }
}
template Main {
    UseDefault()
    UseFallback(denominator: 10)
    box {
        provide counter: 8
        UseDefault() @key("outer")
        box {
            provide counter: null
            UseFallback(denominator: 0)
        }
    }
}
"#,
    );
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mount = program
        .mount(&mut tree, &mut store, "Main", Default::default())
        .unwrap();
    let mut values = Vec::new();
    let mut pending = vec![mount.root()];
    while let Some(node) = pending.pop() {
        if let Some(NodeKind::Text(value)) = tree.kind(node) {
            values.push(value.as_str());
        }
        pending.extend(tree.children(node).iter().rev().copied());
    }
    assert_eq!(values, ["4", "5", "8", "-1"]);
}

#[test]
fn invalid_nominal_context_uses_are_rejected() {
    for (source, diagnostic) in [
        (
            "context count: Int; template Main { consume count as value; box }",
            "fallback",
        ),
        (
            "context count: Int = 0; template Main { consume count as value: Int?; box }",
            "must equal",
        ),
        (
            "context count: Int = 0; template Main { text(count) }",
            "context names",
        ),
        (
            "context count: Int = 0; template Main { button { on click => set count = 4 } }",
            "context names",
        ),
        ("extern a: Int; context count: Int = a", "pure"),
        (
            "template Main { provide missing: 0; box }",
            "unknown, private or ambiguous",
        ),
        (
            "context count: Int = 0; template Main { provide count: false; box }",
            "declared type",
        ),
        (
            "context count: Int = 0; template Main { consume inout! count as value; box }",
            "no writable lexical provider",
        ),
        (
            "context count: Int = 0; template Reader { consume inout! count as value; box }; template Main { provide count: 1; Reader }",
            "no writable lexical provider",
        ),
        (
            "context count: Int = 0; template Reader { consume inout! count as value; box }; template Layer { provide count: 1; Reader() }; template Main { state counter: Int = 0; provide count <=> counter; Layer() }",
            "nearest context provider is read-only",
        ),
    ] {
        rejected(source, diagnostic);
    }
}

#[test]
fn nominal_context_uses_the_nearest_slot_provider_and_writable_route() {
    let program = compile(
        r#"@fret(1)
context count: Int = 0
template Projector {
    state inner: Int = 5
    box {
        provide count <=> inner
        slot content
    }
}
template Main {
    state outer: Int = 1
    provide count <=> outer
    Projector() {
        slot content {
            consume inout! count as current
            button { key: "advance"; on click => set current = current + 1 }
            text(f"{current}") { key: "current" }
        }
    }
    text(f"{outer}") { key: "outer" }
}
"#,
    );
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mut mount = program
        .mount(&mut tree, &mut store, "Main", Default::default())
        .unwrap();
    let button = tree.find_by_key(mount.root(), "advance").unwrap();
    let current = tree.find_by_key(mount.root(), "current").unwrap();
    let outer = tree.find_by_key(mount.root(), "outer").unwrap();
    assert_eq!(tree.kind(current), Some(&NodeKind::Text("5".into())));
    assert!(tree.set_focus_for_seat(mount.root(), SeatId::PRIMARY, button));
    let _ = tree.dispatch(
        mount.root(),
        InputEvent::Confirm {
            seat: SeatId::PRIMARY,
            device: ActiveInputDevice::Keyboard,
        },
        Default::default(),
    );
    store.publish_frame(&mut tree, []).unwrap();
    mount.flush(&mut tree, &mut store).unwrap();
    assert_eq!(tree.kind(current), Some(&NodeKind::Text("6".into())));
    assert_eq!(tree.kind(outer), Some(&NodeKind::Text("1".into())));
}

#[test]
fn context_identity_and_generic_spelling_follow_the_defining_module() {
    use fret_data::asset::{
        AssetBytes, AssetUri, LoadOutcome, MemoryAssetProvider, PackageRoots, load_blueprint,
    };

    let load = |imports: &str, body: &str| {
        let mut assets = MemoryAssetProvider::new(PackageRoots::new());
        for (uri, source) in [
            (
                "alpha.fret",
                "@fret(1)\nexport struct Item<T> { value: T }\nexport context count: Int = 1\ncontext hidden: Int = 2",
            ),
            (
                "beta.fret",
                "@fret(1)\nexport struct User { name: String }\nexport context count: Int = 3",
            ),
        ] {
            assets
                .insert(uri, AssetBytes::Static(source.as_bytes()))
                .unwrap();
        }
        let source = format!("@fret(1)\n{imports}\n{body}");
        assets
            .insert("entry.fret", AssetBytes::Shared(source.into_bytes().into()))
            .unwrap();
        let LoadOutcome::Ready(blueprint) =
            load_blueprint(&mut assets, &AssetUri::new("entry.fret").unwrap()).unwrap()
        else {
            panic!("expected the in-memory module graph");
        };
        blueprint
    };
    let imports = [
        r#"import "alpha.fret" as left"#,
        r#"import "beta.fret" as right"#,
    ];
    let body = r#"
extern item: left::Item<List<right::User?>>
template Main {
    provide left::count: 5
    box {
        consume right::count as right_value
        consume left::count as left_value
        text(f"{left_value}/{right_value}") { key: "values" }
    }
}
"#;
    for imports in [imports, [imports[1], imports[0]]] {
        let blueprint = load(&imports.join("\n"), body);
        let declaration = blueprint.declarations("extern").next().unwrap().span;
        let program = blueprint.compile(&[]).unwrap();
        let graph = program.type_graph();
        let id = graph.declaration_type(declaration).unwrap();
        assert_eq!(
            graph.nominal_type(id).unwrap().0,
            "alpha::Item<List<beta::User?>>"
        );
        let mut tree = UiTree::new();
        let mut store = DataStore::new();
        let mount = program
            .mount(&mut tree, &mut store, "Main", Default::default())
            .unwrap();
        let node = tree.find_by_key(mount.root(), "values").unwrap();
        assert_eq!(tree.kind(node), Some(&NodeKind::Text("5/3".into())));
    }
    let error = load(
        imports[0],
        "template Main { consume left::hidden as hidden; box }",
    )
    .compile(&[])
    .unwrap_err();
    assert!(
        error.message.contains("unknown, private or ambiguous"),
        "{error}"
    );
}

#[test]
fn normalized_match_paths_preserve_state_focus_and_ime() {
    let source = r#"@fret(1)
enum Phase { First(String), Second(String) }
enum State { Ready(Phase), Waiting }
extern current: State
extern visible: Bool
extern unrelated: String
template Editor {
    param caption: String
    state draft: String = "initial"
    row {
        text(caption)
        text_input { key: "editor"; value <=> draft }
    }
}
template Main {
    text(unrelated)
    match (current, visible) @key("match") {
        (Ready(First(label) | Second(label)), true) => { Editor(caption: label) @key("call") }
        _ => { box }
    }
}
"#;
    let mut store = DataStore::new();
    let current = store.path("current");
    let visible = store.path("visible");
    let unrelated = store.path("unrelated");
    let value = |phase: &str, label: &str| -> UiValue {
        [(
            "Ready".into(),
            [(phase.into(), label.into())]
                .into_iter()
                .collect::<std::collections::BTreeMap<_, _>>()
                .into(),
        )]
        .into_iter()
        .collect::<std::collections::BTreeMap<_, _>>()
        .into()
    };
    assert!(store.set(current, value("First", "first")));
    assert!(store.set(visible, true.into()));
    assert!(store.set(unrelated, "something".into()));
    let mut tree = UiTree::new();
    let mut mount = compile(source)
        .mount(&mut tree, &mut store, "Main", Default::default())
        .unwrap();
    let key = |tree: &UiTree, root| tree.find_by_key(root, "editor").unwrap();
    let editor = key(&tree, mount.root());
    let instance = mount.instance(editor).unwrap();
    assert!(mount.set_local(&mut store, instance, "draft", "edited".into()));
    mount.flush(&mut tree, &mut store).unwrap();
    assert!(tree.set_focus_for_seat(mount.root(), SeatId::PRIMARY, editor));
    let _ = tree.dispatch(
        mount.root(),
        InputEvent::ImePreedit {
            text: "入力".into(),
            selection_utf16: None,
        },
        Default::default(),
    );
    let marked = tree.marked_range_utf16(editor);
    assert!(marked.is_some());

    assert!(store.set(unrelated, "changed".into()));
    mount.flush(&mut tree, &mut store).unwrap();
    let assert_survivor =
        |mount: &fret_data::patch::MountedBlueprint, tree: &UiTree, store: &DataStore| {
            assert_eq!(key(tree, mount.root()), editor);
            assert_eq!(tree.focused_for_seat(SeatId::PRIMARY), Some(editor));
            assert_eq!(tree.marked_range_utf16(editor), marked);
            assert_eq!(mount.instance(editor), Some(instance));
            assert_eq!(
                mount.get_local(store, instance, "draft"),
                Some(&"edited".into())
            );
        };
    assert_survivor(&mount, &tree, &store);
    let rewritten = source
        .replace(
            "(Ready(First(label) | Second(label)), true)",
            "(Ready(Second(caption)), true) | (Ready(First(caption)), true)",
        )
        .replace("caption: label", "caption: caption");
    let (declarations, _) = source.split_once("template Main").unwrap();
    let nested = format!(
        r#"{declarations}template Main {{
    text(unrelated)
    match (current) @key("match") {{
        Ready(First(value)) | Ready(Second(value)) => {{
            match (visible) {{
                true => {{ Editor(caption: value) @key("call") }}
                false => {{ box }}
            }}
        }}
        Waiting => {{ box }}
    }}
}}"#
    );
    for revision in [rewritten, nested] {
        patch_blueprint(
            &mut tree,
            &mut store,
            &mut mount,
            parse_blueprint(&revision).unwrap(),
        )
        .unwrap();
        assert_survivor(&mount, &tree, &store);
    }

    assert!(store.set(current, value("Second", "second")));
    mount.flush(&mut tree, &mut store).unwrap();
    let replacement = key(&tree, mount.root());
    assert_ne!(replacement, editor);
    assert_eq!(tree.marked_range_utf16(replacement), None);
    assert_eq!(
        mount.get_local(&store, mount.instance(replacement).unwrap(), "draft"),
        Some(&"initial".into())
    );
}

#[test]
fn generic_argument_reload_preserves_compatible_state_at_the_call_site() {
    let source = r#"@fret(1)
template Editor<T> {
    param initial: T
    state stored: T = initial
    state draft: String = "initial"
    text_input { key: "editor"; value <=> draft }
}
template Main { Editor::<Int>(initial: 7) }
"#;
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mut mount = compile(source)
        .mount(&mut tree, &mut store, "Main", Default::default())
        .unwrap();
    let editor = tree.find_by_key(mount.root(), "editor").unwrap();
    let instance = mount.instance(editor).unwrap();
    assert!(mount.set_local(&mut store, instance, "stored", 9.into()));
    assert!(mount.set_local(&mut store, instance, "draft", "edited".into()));
    mount.flush(&mut tree, &mut store).unwrap();
    let revised = source.replace("::<Int>(initial: 7)", "::<String>(initial: \"new\")");
    patch_blueprint(
        &mut tree,
        &mut store,
        &mut mount,
        parse_blueprint(&revised).unwrap(),
    )
    .unwrap();
    assert_eq!(tree.find_by_key(mount.root(), "editor"), Some(editor));
    assert_eq!(mount.instance(editor), Some(instance));
    assert_eq!(
        mount.get_local(&store, instance, "stored"),
        Some(&"new".into())
    );
    assert_eq!(
        mount.get_local(&store, instance, "draft"),
        Some(&"edited".into())
    );
}

#[test]
fn portable_contexts_and_nominal_instantiations_round_trip() {
    let program = compile(
        r#"@fret(1)
struct Boxed<T, U> { item: T; count: U }
type Counts<T> = Boxed<T, UInt>
fn identity<T>(x: T) -> T = x
context sample: Counts<List<Int?>> = {item: [], count: 2u64}
template Main {
    consume sample as value
    text(f"{identity(value.count)}") { key: "value" }
}
"#,
    );
    let (bytes, loaded) = portable(&program);
    let payload = std::str::from_utf8(&bytes[84..]).unwrap();
    assert!(
        payload.contains("main::Boxed<List<Int?>,UInt>"),
        "{payload}"
    );
    assert!(!payload.contains("@type-params"));
    assert!(!payload.contains("\"identity\"}"));
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mount = loaded
        .mount(&mut tree, &mut store, "Main", Default::default())
        .unwrap();
    let node = tree.find_by_key(mount.root(), "value").unwrap();
    assert_eq!(tree.kind(node), Some(&NodeKind::Text("2".into())));
}
