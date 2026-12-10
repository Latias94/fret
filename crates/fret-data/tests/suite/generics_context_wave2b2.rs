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
    let payload = &bytes[84..];
    let contains_bytes = |needle: &[u8]| payload.windows(needle.len()).any(|w| w == needle);
    assert!(
        contains_bytes(b"main::Boxed<List<Int?>,UInt>"),
        "{payload:?}"
    );
    assert!(!contains_bytes(b"@type-params"));
    assert!(!contains_bytes(b"identity"));
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mount = loaded
        .mount(&mut tree, &mut store, "Main", Default::default())
        .unwrap();
    let node = tree.find_by_key(mount.root(), "value").unwrap();
    assert_eq!(tree.kind(node), Some(&NodeKind::Text("2".into())));
}

#[test]
fn generic_record_default_cycles_report_the_authored_field() {
    for (body, defaults) in [
        (
            "struct R<T> { x: Int = score({}) }\nfn score(r: R<Int>) -> Int = r.x",
            &["score({})"][..],
        ),
        (
            "struct R<T> { x: Int = score({}) }\nstruct S<T> { x: Int = read({}) }\nfn score(s: S<Int>) -> Int = s.x\nfn read(r: R<Int>) -> Int = r.x",
            &["score({})", "read({})"][..],
        ),
    ] {
        for use_site in ["extern record: R<Int>", "const record: R<Int> = {}"] {
            let source = format!("@fret(1)\n{body}\n{use_site}\n");
            let error = parse_blueprint(&source).unwrap().compile(&[]).unwrap_err();
            assert!(error.message.contains("cyclic field default"), "{error:?}");
            let site = &source[error.span.start..error.span.start + error.span.len];
            assert!(defaults.contains(&site), "{site}\n{error:?}");
        }
    }
}

#[test]
fn generic_record_defaults_are_checked_even_when_never_selected() {
    for source in [
        "struct Boxed<T> { item: T = 1 }",
        "struct Boxed<T> { item: T = 1 }; extern boxed: Boxed<String>",
        "struct Boxed<T> { item: T = 1 }; const full: Boxed<Int> = {item: 2}",
    ] {
        rejected(source, "opaque type parameter");
    }
    let program = compile(
        r#"@fret(1)
fn seed() -> Int = 7
struct Boxed<T> { item: T? = null; count: Int = seed() }
extern empty: Boxed<String>?
const boxed: Boxed<Int> = {}
template Main { text(f"{boxed.count}") { key: "count" } }
"#,
    );
    let (_, loaded) = portable(&program);
    assert_text(&loaded, "count", "7");
    rejected(
        "struct Boxed<T> { item: T? = null; count: Int = 1 % 0 }; extern boxed: Boxed<String>",
        "division or remainder by zero",
    );
}

fn assert_text(
    program: &std::sync::Arc<fret_data::patch::CompiledModule>,
    key: &str,
    expected: &str,
) {
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mount = program
        .mount(&mut tree, &mut store, "Main", Default::default())
        .unwrap();
    let text = tree.find_by_key(mount.root(), key).unwrap();
    assert_eq!(tree.kind(text), Some(&NodeKind::Text(expected.into())));
}

#[test]
fn expected_generic_result_contextualizes_record_and_enum_arguments() {
    let program = compile(
        r#"@fret(1)
struct User { name: String }
enum Status { Ready }
fn identity<T>(x: T) -> T = x
const user: User = identity({name: "Ada"})
const status: Status = identity(Ready)
template Main { text(f"{user.name}:{status}") { key: "result" } }
"#,
    );
    assert_text(&program, "result", "Ada:Ready");
    rejected(
        "struct User { name: String }; fn identity<T>(x: T) -> T = x; const user: User = identity({name: 1})",
        "does not match",
    );
}

#[test]
fn nominal_record_spread_infers_the_generic_parameter() {
    let program = compile(
        r#"@fret(1)
struct Boxed<T> { value: T }
fn unbox<T>(x: Boxed<T>) -> T = x.value
const boxed: Boxed<Int> = {value: 42}
template Main {
    let inferred = unbox({ ...boxed })
    text(f"{inferred}") { key: "result" }
}
"#,
    );
    assert_text(&program, "result", "42");
}

#[test]
fn ordinary_slot_exports_are_linked_before_generic_projections() {
    let outlet = r#"template Outlet { let item: String = "projected"; slot item(item) { box } }"#;
    let wrapper = r#"template Wrapper<T> {
        Outlet() { slot item(item: label) {
            let projected = echo(label)
            text(projected) { key: "projection" }
        } }
    }"#;
    let main = "fn echo<T>(value: T) -> T = value\ntemplate Main { Wrapper::<Int>() }";
    for declarations in [[main, wrapper, outlet], [outlet, wrapper, main]] {
        let program = compile(&format!("@fret(1)\n{}", declarations.join("\n")));
        assert_text(&program, "projection", "projected");
    }
}

#[test]
fn generics_respect_reserved_names_and_declaration_namespaces() {
    rejected("type List<T> = T", "conflicts with an existing type");
    for (ordinary, generic) in [
        ("struct Item { x: Int }", "type Item<T> = T"),
        ("fn read(x: Int) -> Int = x", "fn read<T>(x: T) -> T = x"),
        ("template Demo { box }", "template Demo<T> { box }"),
    ] {
        for declarations in [[ordinary, generic], [generic, ordinary]] {
            rejected(&declarations.join("\n"), "duplicate");
        }
    }
}

#[test]
fn turbofish_requires_a_generic_symbol_even_for_contextual_enum_labels() {
    for source in [
        "enum Mode { Idle }; const mode: Mode = Idle::<Missing>",
        "enum Mode { Idle }; const mode: Mode = Mode::<Int>::Idle",
        "fn read(local_var: Int) -> Int = local_var::<Int>",
    ] {
        rejected(source, "type arguments");
    }
}

#[test]
fn transparent_aliases_keep_wire_capability_restrictions() {
    for declarations in [
        "type Batch<T> = List<T>; extern items: Batch<Texture>",
        "type Batch<T> = List<T>; type Outer<T> = Batch<T>; type Fixed = Outer<Texture>; extern items: Fixed",
        "type Id<T> = T; action report(value: Id<NodeRef>)",
    ] {
        rejected(declarations, "non-wire capability");
    }
    compile("@fret(1)\ntype Batch<T> = List<T>\nextern items: Batch<Int>\nextern image: Texture\n");
}

#[test]
fn generic_intrinsics_require_a_known_operand_shape() {
    for declaration in [
        "fn count<T>(x: T) -> Int = len(x)",
        "fn trim_value<T>(x: T) -> String = trim(x)",
        "fn absolute<T>(x: T) -> T = abs(x)",
    ] {
        rejected(declaration, "opaque");
    }
    let program = compile(
        r#"@fret(1)
fn count<T>(xs: List<T>) -> Int = len(xs)
fn count_map<T>(xs: Map<T>) -> Int = len(xs)
fn count_vector<T>(xs: Vec2, _: T) -> Int = len(xs)
const total: Int = count([true, false]) + count_map::<Int>({one: 1})
template Main { text(f"{total}") { key: "result" } }
"#,
    );
    assert_text(&program, "result", "3");
}

#[test]
fn nested_nominal_instances_round_trip_with_canonical_arguments() {
    let program = compile(
        r#"@fret(1)
struct Inner<T> { value: T }
struct Outer<T> { item: T }
template Main {
    state wrapped: Outer<Inner<Int>> = {item: {value: 7}}
    state list: List<Inner<Int>?> = [null, {value: 8}]
    text(f"{wrapped.item.value}:{len(list)}") { key: "result" }
}
"#,
    );
    let (_, loaded) = portable(&program);
    assert_text(&loaded, "result", "7:2");
}

#[test]
fn virtual_cell_arguments_participate_in_nominal_identity_and_groundness() {
    let blueprint = parse_blueprint(
        r#"@fret(1)
struct Wrapper<T> { value: T }
type WrappedCell<T> = Wrapper<VirtualCell<T>>
extern integer: WrappedCell<Int>?
extern string: WrappedCell<String>?
template Viewer<T> { param input: WrappedCell<T>? = null; box }
template Main { Viewer::<Int>(); Viewer::<String>() }
"#,
    )
    .unwrap();
    let program = blueprint.clone().compile(&[]).unwrap();
    let graph = program.type_graph();
    for (node, expected) in blueprint.declarations("extern").zip(["Int", "String"]) {
        let id = graph.declaration_type(node.span).unwrap();
        let fret_data::schema::Type::Nullable(inner) = graph.get_type(id).unwrap() else {
            panic!("expected nullable wrapper");
        };
        assert_eq!(
            graph.nominal_type(*inner).unwrap().0,
            format!("main::Wrapper<VirtualCell<{expected}>>")
        );
    }
    portable(&program);
    let nested = (0..33).fold("Int".to_string(), |ty, _| format!("VirtualCell<{ty}>"));
    rejected(
        &format!("struct Wrapper<T> {{ value: T }}; extern nested: Wrapper<{nested}>"),
        "max_generic_nesting_depth",
    );
}

const INVALID_CONTEXT_QUERIES: [(&str, &str); 3] = [
    ("Int", "env.high-contrast"),
    ("Angle", "env.dpi"),
    ("String", "env.color-scheme"),
];

#[test]
fn nominal_context_checks_bare_token_types_at_source_link() {
    for (ty, query) in INVALID_CONTEXT_QUERIES {
        for statement in [
            format!("provide sample: $({query})"),
            format!("consume sample as value = $({query})"),
        ] {
            rejected(
                &format!("context sample: {ty}; template Main {{ {statement}; box }}"),
                "context token type does not match its declaration",
            );
        }
    }
    let program = compile(
        r#"@fret(1)
context contrast: Bool = false
context scheme: String? = null
context dpi: Number?
template Main {
    provide contrast: $(env.high-contrast)
    provide scheme: $(env.color-scheme)
    provide dpi: $(env.dpi)
    box {
        consume contrast as provided = $(env.high-contrast)
        consume scheme as colors = $(env.color-scheme)
        consume dpi as density = $(env.dpi)
        text(provided ? "high" : "default") { key: "contrast" }
    }
}
"#,
    );
    portable(&program);
}

#[test]
fn context_alias_spelled_inout_has_no_write_authority() {
    rejected(
        r#"
context count: Int = 0
template Main {
    state source: Int = 1
    provide count <=> source
    box {
        consume count as inout
        button { on click => set inout = 9 }
    }
}
"#,
        "read-only",
    );
}

fn imported_blueprint(
    entry: &str,
    sources: &[(&str, &str)],
    packages: &[&str],
) -> fret_data::UiBlueprint {
    use fret_data::asset::{
        AssetBytes, LoadOutcome, MemoryAssetProvider, PackageRoots, load_blueprint,
    };

    let mut roots = PackageRoots::new();
    for package in packages {
        roots.insert(package).unwrap();
    }
    let uri = roots.resolve(entry).unwrap();
    let mut provider = MemoryAssetProvider::new(roots);
    for &(path, source) in sources {
        provider
            .insert(path, AssetBytes::Shared(source.as_bytes().to_vec().into()))
            .unwrap();
    }
    let LoadOutcome::Ready(blueprint) = load_blueprint(&mut provider, &uri).unwrap() else {
        panic!("expected in-memory modules");
    };
    blueprint
}

#[test]
fn context_types_share_identity_across_import_aliases() {
    let library = r#"@fret(1)
export struct Item { name: String }
export struct Boxed<T> { value: T }
export context current: Item = {name: "default"}
export context boxed: Boxed<Item> = {value: {name: "default"}}
"#;
    let body = r#"
template Reader {
    consume inout! b::current as item: b::Item
    consume b::boxed as wrapped: b::Boxed<b::Item>
    button { key: "change"; on click => set item = {name: "updated"} }
    text(f"{item.name}/{wrapped.value.name}") { key: "result" }
}
template Main {
    state item: a::Item = {name: "seed"}
    provide a::current <=> item
    provide a::boxed: {value: {name: "provided"}}
    Reader()
}
"#;
    let imports = [
        r#"import "library.fret" as a"#,
        r#"import "library.fret" as b"#,
    ];
    for imports in [imports, [imports[1], imports[0]]] {
        let source = format!("@fret(1)\n{}{body}", imports.join("\n"));
        let program = imported_blueprint(
            "entry.fret",
            &[("entry.fret", &source), ("library.fret", library)],
            &[],
        )
        .compile(&[])
        .unwrap();
        let mut tree = UiTree::new();
        let mut store = DataStore::new();
        let mut mount = program
            .mount(&mut tree, &mut store, "Main", Default::default())
            .unwrap();
        let result = tree.find_by_key(mount.root(), "result").unwrap();
        assert_eq!(
            tree.kind(result),
            Some(&NodeKind::Text("seed/provided".into()))
        );
        let change = tree.find_by_key(mount.root(), "change").unwrap();
        assert!(tree.trigger(
            change,
            &fret_core::EventKind::Click,
            fret_core::ChangeSource::Programmatic
        ));
        store.publish_frame(&mut tree, []).unwrap();
        mount.flush(&mut tree, &mut store).unwrap();
        assert_eq!(
            tree.kind(result),
            Some(&NodeKind::Text("updated/provided".into()))
        );
    }
}

#[test]
fn inserting_anonymous_specialization_preserves_the_matching_draft() {
    let source = r#"@fret(1)
template Editor<T> {
    param initial: String
    state draft: String = initial
    text_input { key: initial; value <=> draft }
}
template Main { Editor::<Int>(initial: "old") }
"#;
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mut mount = compile(source)
        .mount(&mut tree, &mut store, "Main", Default::default())
        .unwrap();
    let old = tree.find_by_key(mount.root(), "old").unwrap();
    let instance = mount.instance(old).unwrap();
    assert!(mount.set_local(&mut store, instance, "draft", "my draft".into()));
    let revision = source.replace(
        "Editor::<Int>(initial: \"old\")",
        "Editor::<String>(initial: \"new\"); Editor::<Int>(initial: \"old\")",
    );
    patch_blueprint(
        &mut tree,
        &mut store,
        &mut mount,
        parse_blueprint(&revision).unwrap(),
    )
    .unwrap();
    let inserted = tree.find_by_key(mount.root(), "new").unwrap();
    let survivor = tree.find_by_key(mount.root(), "old").unwrap();
    assert_eq!(mount.instance(survivor), Some(instance));
    assert_eq!(
        mount.get_local(&store, instance, "draft"),
        Some(&"my draft".into())
    );
    let inserted_instance = mount.instance(inserted).unwrap();
    assert_ne!(inserted_instance, instance);
    assert_eq!(
        mount.get_local(&store, inserted_instance, "draft"),
        Some(&"new".into())
    );
}

#[test]
fn private_generic_templates_in_the_same_package_have_distinct_owners() {
    let entry = r#"@fret(1)
import "left.fret" as left
import "right.fret" as right
template Main { left::Panel(); right::Panel() }
"#;
    let left = r#"@fret(1)
template Editor<T> { state draft: String = "left"; text_input { key: "left"; value <=> draft } }
export template Panel { Editor::<Int>() }
"#;
    let right = left.replace("\"left\"", "\"right\"");
    let load = |entry: &str, left| {
        imported_blueprint(
            "@org/ui/main.fret",
            &[
                ("@org/ui/main.fret", entry),
                ("@org/ui/left.fret", left),
                ("@org/ui/right.fret", &right),
            ],
            &["@org/ui"],
        )
    };
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mut mount = load(entry, left)
        .compile(&[])
        .unwrap()
        .mount(&mut tree, &mut store, "Main", Default::default())
        .unwrap();
    let first = tree.find_by_key(mount.root(), "left").unwrap();
    let second = tree.find_by_key(mount.root(), "right").unwrap();
    let a = mount.instance(first).unwrap();
    let b = mount.instance(second).unwrap();
    assert_ne!(a, b);
    assert!(mount.set_local(&mut store, a, "draft", "edited".into()));
    let revised = entry.replace(
        "left::Panel(); right::Panel()",
        "right::Panel(); left::Panel()",
    );
    patch_blueprint(&mut tree, &mut store, &mut mount, load(&revised, left)).unwrap();
    assert_eq!(mount.get_local(&store, a, "draft"), Some(&"edited".into()));
    assert_eq!(mount.get_local(&store, b, "draft"), Some(&"right".into()));
}

#[test]
fn nominal_enum_declarations_distinguish_identically_spelled_match_cases() {
    for (ty, initializer, pattern, revision_ty, revision_initializer) in [
        ("First", "First::Ready", "Ready", "Second", "Second::Ready"),
        (
            "Wrapped<First>",
            "Wrapped::<First>::Active(First::Ready)",
            "Active(Ready)",
            "Wrapped<Second>",
            "Wrapped::<Second>::Active(Second::Ready)",
        ),
    ] {
        let source = format!(
            r#"@fret(1)
enum First {{ Ready }}
enum Second {{ Ready }}
enum Wrapped<T> {{ Active(T) }}
template Editor {{ state draft: String = "initial"; text_input {{ key: "editor"; value <=> draft }} }}
template Main {{
    state current: {ty} = {initializer}
    match (current) {{ {pattern} => {{ Editor() @key("edit") }} }}
}}
"#
        );
        let (mut tree, mut store, mut mount, editor, instance) = edited_match(&source);
        let revised = source.replace(
            &format!("current: {ty} = {initializer}"),
            &format!("current: {revision_ty} = {revision_initializer}"),
        );
        patch_blueprint(
            &mut tree,
            &mut store,
            &mut mount,
            parse_blueprint(&revised).unwrap(),
        )
        .unwrap();
        let next = tree.find_by_key(mount.root(), "editor").unwrap();
        let next_instance = mount.instance(next).unwrap();
        assert_ne!(next_instance, instance);
        assert_eq!(
            mount.get_local(&store, next_instance, "draft"),
            Some(&"initial".into())
        );
        assert_eq!(tree.marked_range_utf16(next), None);
        assert_ne!(tree.focused_for_seat(SeatId::PRIMARY), Some(editor));
    }
}

fn edited_match(
    source: &str,
) -> (
    UiTree,
    DataStore,
    fret_data::patch::MountedBlueprint,
    fret_core::NodeId,
    fret_data::patch::InstanceId,
) {
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mut mount = compile(source)
        .mount(&mut tree, &mut store, "Main", Default::default())
        .unwrap();
    let editor = tree.find_by_key(mount.root(), "editor").unwrap();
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
    assert!(tree.marked_range_utf16(editor).is_some());
    (tree, store, mount, editor, instance)
}

#[test]
fn nested_unkeyed_match_uses_the_outer_payload_projection_after_rename() {
    let source = r#"@fret(1)
enum Result { Ready(Bool), Waiting }
const current: Result = Result::Ready(true)
template Editor { state draft: String = "initial"; text_input { key: "editor"; value <=> draft } }
template Main {
    match (current) {
        Ready(flag) => {
            match (flag) { true => { Editor() @key("edit") }; false => { box } }
        }
        Waiting => { box }
    }
}
"#;
    let (mut tree, mut store, mut mount, editor, instance) = edited_match(source);
    let before = tree.marked_range_utf16(editor);
    patch_blueprint(
        &mut tree,
        &mut store,
        &mut mount,
        parse_blueprint(&source.replace("flag", "value")).unwrap(),
    )
    .unwrap();
    assert_eq!(tree.find_by_key(mount.root(), "editor"), Some(editor));
    assert_eq!(
        mount.get_local(&store, instance, "draft"),
        Some(&"edited".into())
    );
    assert_eq!(tree.focused_for_seat(SeatId::PRIMARY), Some(editor));
    assert_eq!(tree.marked_range_utf16(editor), before);
}

#[test]
fn numerically_equal_match_literals_preserve_the_editor() {
    let source = r#"@fret(1)
const current: Float = 1.0
template Editor { state draft: String = "initial"; text_input { key: "editor"; value <=> draft } }
template Main { match (current) { 1 => { Editor() @key("edit") }; _ => { box } } }
"#;
    let (mut tree, mut store, mut mount, editor, instance) = edited_match(source);
    let before = tree.marked_range_utf16(editor);
    for revision in [source.replace("1 =>", "1.0 =>"), source.to_owned()] {
        patch_blueprint(
            &mut tree,
            &mut store,
            &mut mount,
            parse_blueprint(&revision).unwrap(),
        )
        .unwrap();
        assert_eq!(tree.find_by_key(mount.root(), "editor"), Some(editor));
        assert_eq!(
            mount.get_local(&store, instance, "draft"),
            Some(&"edited".into())
        );
        assert_eq!(tree.focused_for_seat(SeatId::PRIMARY), Some(editor));
        assert_eq!(tree.marked_range_utf16(editor), before);
    }
}

#[test]
fn generic_instance_source_spans_and_reload_sites_are_authored() {
    let old = r#"@fret(1)
template Editor<T> { state draft: String = "seed"; text_input { key: "editor"; value <=> draft } }
template Main { Editor::<Int>() }
"#;
    let new = old
        .replace(
            "template Editor",
            "\n\n// Different revision.\ntemplate Editor",
        )
        .replace("\"seed\"", "\"changed\"");
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mut mount = compile(old)
        .mount(&mut tree, &mut store, "Main", Default::default())
        .unwrap();
    let editor = tree.find_by_key(mount.root(), "editor").unwrap();
    let site = mount.source_span(editor).unwrap();
    assert_eq!(site.start, old.find("text_input").unwrap());
    assert!(old[site.start..site.start + site.len].starts_with("text_input"));
    patch_blueprint(
        &mut tree,
        &mut store,
        &mut mount,
        parse_blueprint(&new).unwrap(),
    )
    .unwrap();
    let impact = mount
        .reload_impact()
        .unwrap()
        .survivors
        .iter()
        .find(|site| site.previous == editor)
        .unwrap();
    assert_eq!(impact.site, site);
    let current = impact.current_site.unwrap();
    assert_eq!(impact.current, Some(editor));
    assert_eq!(current, mount.source_span(editor).unwrap());
    assert_eq!(current.start, new.find("text_input").unwrap());
    assert!(new[current.start..current.start + current.len].starts_with("text_input"));

    let bad = "@fret(1)\ntemplate Broken<T> { text(f\"prefix {unknown_intrinsic(1)}\") }\ntemplate Main { Broken::<Int>() }";
    let error = parse_blueprint(bad).unwrap().compile(&[]).unwrap_err();
    assert!(error.message.contains("intrinsic"), "{error:?}");
    assert_eq!(error.span.start, bad.find("unknown_intrinsic").unwrap());
    assert!(error.span.start + error.span.len <= bad.len());
}

#[test]
fn nested_consume_scope_validates_port_write_domains_in_inactive_branches() {
    use fret_data::{
        patch::CustomTagSpec,
        schema::{ControlPortSpec, PortDomainSpec, PortKind, PropSpec, PropType},
    };
    const NUMBER: ControlPortSpec = ControlPortSpec::value(PortKind::Number);
    const TAG: CustomTagSpec = CustomTagSpec::new("scrubber", &[])
        .with_properties(&[
            NUMBER.value_properties()[0],
            NUMBER.value_properties()[1],
            PropSpec::new("whole", PropType::Bool),
        ])
        .with_control_metadata(&[NUMBER], &[])
        .with_port_domains(&[PortDomainSpec::new("value").with_integer_prop("whole")]);
    let source = r#"@fret(1)
context count: Int
template Main {
    state initial: Int = 3
    provide count <=> initial
    if (false) {
        consume inout! count as current
        scrubber { value <=> current; whole: true }
    }
}
"#;
    parse_blueprint(source).unwrap().compile(&[TAG]).unwrap();
    let error = parse_blueprint(&source.replace("whole: true", "whole: false"))
        .unwrap()
        .compile(&[TAG])
        .unwrap_err();
    assert!(error.message.contains("two-way write domain"), "{error:?}");
}

#[test]
fn generic_inout_and_nominal_contexts_write_keyed_row_fields() {
    let source = r#"@fret(1)
struct Row { id: String; caption: String }
context caption: String
template Edit<T> {
    param inout! input: T
    text(input) { key: "generic" }
}
template Reader {
    consume inout! caption as current
    button { key: "edit"; on click => set current = "updated" }
}
template Main {
    state rows: List<Row> = [{id: "a", caption: "initial"}]
    for row in (rows) key (row.id) {
        Edit(input <=> row.caption)
        box {
            provide caption <=> row.caption
            Reader()
        }
    }
}
"#;
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mut mount = compile(source)
        .mount(&mut tree, &mut store, "Main", Default::default())
        .unwrap();
    let generic = tree.find_by_key(mount.root(), "generic").unwrap();
    assert_eq!(tree.kind(generic), Some(&NodeKind::Text("initial".into())));
    let edit = tree.find_by_key(mount.root(), "edit").unwrap();
    assert!(tree.trigger(
        edit,
        &fret_core::EventKind::Click,
        fret_core::ChangeSource::Programmatic
    ));
    store.publish_frame(&mut tree, [&mut mount]).unwrap();
    assert_eq!(tree.kind(generic), Some(&NodeKind::Text("updated".into())));
}

#[test]
fn generic_descriptor_arguments_use_the_registered_package_name() {
    use fret_data::{
        patch::CustomTagSpec,
        schema::{FieldDescriptor, TagDescriptor, TypeDescriptor},
    };
    fn descriptor() -> TagDescriptor {
        let mut descriptor =
            CustomTagSpec::new("audit_tag", &[]).descriptor("audit", 1, "audit.tag");
        descriptor.types.push(TypeDescriptor {
            id: "AuditRecord".into(),
            codec: "filter-text".into(),
            fields: vec![FieldDescriptor {
                key: "label".into(),
                kind: "String".into(),
                nullable: false,
                required: true,
                writable: false,
            }],
        });
        descriptor
    }
    let tags = [CustomTagSpec::new("audit_tag", &[]).with_authoring_descriptor(descriptor)];
    let blueprint = parse_blueprint("@fret(1)\nstruct Boxed<T> { value: T }\nextern item: Boxed<AuditRecord>\ntemplate Main { box }").unwrap();
    let span = blueprint.declarations("extern").next().unwrap().span;
    let program = blueprint.compile(&tags).unwrap();
    let graph = program.type_graph();
    let ty = graph.declaration_type(span).unwrap();
    assert_eq!(
        graph.nominal_type(ty).unwrap().0,
        "main::Boxed<audit::AuditRecord>"
    );
    let (ir, _) = program.compiled_ir().unwrap();
    let wire = serde_json::to_string(&ir).unwrap();
    assert!(wire.contains("main::Boxed<audit::AuditRecord>"));
}

#[test]
fn required_context_routes_check_the_actual_parameter_supply() {
    let source = |calls: &str| {
        format!(
            r#"@fret(1)
context count: Int = 0
extern readonly locked: Int
template Reader {{
    consume inout! count as current
    button {{ on click => set current = 4 }}
}}
template Wrapper {{
    param inout input: Int = 0
    provide count <=> input
    Reader()
}}
template Forwarder {{
    param inout input: Int = 0
    Wrapper(input <=> input)
}}
template Main {{
    state counter: Int = 0
    {calls}
}}
"#
        )
    };
    for callee in ["Wrapper", "Forwarder"] {
        let writable = format!("{callee}(input <=> counter)");
        for actual in ["input: counter", "input: 2", "", "input <=> locked"] {
            let calls = format!("{writable}\n    {callee}({actual})");
            let Err(error) = parse_blueprint(&source(&calls)).unwrap().compile(&[]) else {
                panic!("accepted {callee}({actual}) without a writer");
            };
            assert!(
                error.message.contains("no writable lexical provider"),
                "{callee}({actual}): {error:?}"
            );
        }
        let program = parse_blueprint(&source(&writable))
            .unwrap()
            .compile(&[])
            .unwrap();
        let manifest = program.manifest("Main").unwrap();
        assert!(
            manifest
                .write_paths
                .iter()
                .any(|entry| entry.name == "counter" && entry.instance_local)
        );
    }
}

#[test]
fn required_context_routes_follow_every_relayed_slot_outlet() {
    let source = |alternate_provider, relay_provider, outer_provider| {
        format!(
            r#"@fret(1)
context count: Int = 0
extern use_alternate: Bool
template Outlet {{
    state primary: Int = 0
    state alternate: Int = 0
    if (use_alternate) {{
        {alternate_provider}
        slot editor
    }} else {{
        provide count <=> primary
        slot editor
    }}
}}
template Relay {{
    {relay_provider}
    Outlet() {{ slot editor(relay: true) }}
}}
template Outer {{
    Relay() {{ slot editor(relay: true) }}
}}
template Main {{
    {outer_provider}
    Outer() {{
        slot editor {{
            consume inout! count as current
            button {{ on click => set current = 4 }}
        }}
    }}
}}
"#
        )
    };
    for (alternate_provider, relay_provider, expected) in [
        ("provide count <=> alternate", "", ["alternate", "primary"]),
        (
            "",
            "state inherited: Int = 0; provide count <=> inherited",
            ["inherited", "primary"],
        ),
    ] {
        let valid = parse_blueprint(&source(alternate_provider, relay_provider, "")).unwrap();
        for manifest in [
            valid.extract_manifest().unwrap(),
            valid.compile(&[]).unwrap().manifest("Main").unwrap(),
        ] {
            let mut writers: Vec<_> = manifest
                .write_paths
                .iter()
                .filter(|entry| entry.instance_local)
                .map(|entry| entry.name.as_str())
                .collect();
            writers.sort_unstable();
            writers.dedup();
            assert_eq!(writers, expected);
        }
    }

    for (provider, outer_provider, diagnostic) in [
        ("", "", "no writable lexical provider"),
        (
            "provide count: 1",
            "state outer: Int = 0; provide count <=> outer",
            "nearest context provider is read-only",
        ),
    ] {
        let source = source(provider, "", outer_provider);
        let Err(error) = parse_blueprint(&source).unwrap().compile(&[]) else {
            panic!("accepted an outlet without a writer for {provider:?}");
        };
        assert!(
            error.message.contains(diagnostic),
            "{provider:?}: {error:?}"
        );
    }
}

#[test]
fn manifest_reads_the_entire_selected_context_fallback() {
    for provider in ["", "provide contrast: false"] {
        let source = format!(
            r#"@fret(1)
context contrast: Bool = false
template Query {{
    consume contrast as enabled = $(env.high-contrast)
    if (enabled) {{ box }}
}}
template Compound {{
    consume contrast as enabled = $(env.reduced-motion) && !$(env.reduced-transparency)
    box
}}
template Main {{
    {provider}
    Query()
    Compound()
}}
"#
        );
        let blueprint = parse_blueprint(&source).unwrap();
        for manifest in [
            blueprint.extract_manifest().unwrap(),
            blueprint.compile(&[]).unwrap().manifest("Main").unwrap(),
        ] {
            for path in [
                "$env.high-contrast",
                "$env.reduced-motion",
                "$env.reduced-transparency",
            ] {
                assert_eq!(
                    manifest.read_paths.iter().any(|entry| entry.name == path),
                    provider.is_empty(),
                    "{path}: {:?}",
                    manifest.read_paths
                );
            }
        }
    }
}

#[test]
fn required_context_routes_check_only_reachable_relay_defaults() {
    let source = |provider| {
        format!(
            r#"@fret(1)
context count: Int = 0
extern show_default: Bool
template Reader {{
    consume inout! count as current
    button {{ on click => set current = 4 }}
}}
template Outlet {{
    slot editor {{ Reader() }}
}}
template Relay {{
    Outlet() {{ slot editor(relay: true) }}
}}
template Outer {{
    Relay() {{ slot editor(relay: true) }}
}}
template Main {{
    state value: Int = 0
    Outer() {{ slot editor {{}} }}
    if (show_default) {{
        {provider}
        Outer()
    }}
}}
"#
        )
    };
    let program = parse_blueprint(&source("provide count <=> value"))
        .unwrap()
        .compile(&[])
        .unwrap();
    assert!(
        program
            .manifest("Main")
            .unwrap()
            .write_paths
            .iter()
            .any(|entry| entry.name == "value" && entry.instance_local)
    );
    let error = parse_blueprint(&source(""))
        .unwrap()
        .compile(&[])
        .unwrap_err();
    assert!(error.message.contains("no writable lexical provider"));
}

#[test]
fn selected_context_fallback_reads_only_its_callers_vector_channel() {
    use fret_core::value::VectorChannel;

    let blueprint = parse_blueprint(
        r#"@fret(1)
context position: Float = 0.0
extern fallback_point: Vec2
extern provided_point: Vec2
template Reader {
    param point: Vec2
    consume position as x = point.x
    box
}
template Main {
    Reader(point: fallback_point)
    box {
        provide position: 8.0
        Reader(point: provided_point)
    }
}
"#,
    )
    .unwrap();
    for manifest in [
        blueprint.extract_manifest().unwrap(),
        blueprint.compile(&[]).unwrap().manifest("Main").unwrap(),
    ] {
        let reads_x = |name| {
            manifest
                .read_paths
                .iter()
                .any(|entry| entry.name == name && entry.channel == Some(VectorChannel::X))
        };
        assert!(reads_x("fallback_point"));
        assert!(!reads_x("provided_point"));
    }
}

#[test]
fn required_context_routes_distinguish_keyed_rows_from_immutable_fields() {
    let source = |body| {
        format!(
            r#"@fret(1)
struct Entry {{ id: String; caption: String }}
context caption: String
template Reader {{
    consume inout! caption as current
    button {{ on click => set current = "updated" }}
}}
template Main {{
    state rows: List<Entry> = [{{ id: "row", caption: "draft" }}]
    {body}
}}
"#
        )
    };
    let writable = r#"for row, idx in (rows) key (row.id) {
        provide caption <=> row.caption
        Reader()
    }"#;
    parse_blueprint(&source(writable))
        .unwrap()
        .compile(&[])
        .unwrap();

    for body in [
        r#"let row: Entry = { id: "one", caption: "immutable" }
        box { provide caption <=> row.caption; Reader() }"#,
        r#"for row in (rows) key (row.id) {
            let row: Entry = { id: "shadow", caption: "immutable" }
            box { provide caption <=> row.caption; Reader() }
        }"#,
        r#"for row in (rows) key (row.id) {
            provide caption <=> row.id
            Reader()
        }"#,
        r#"for row in ([{ id: "one", caption: "immutable" }]) key (row.id) {
            provide caption <=> row.caption
            Reader()
        }"#,
    ] {
        let error = parse_blueprint(&source(body))
            .unwrap()
            .compile(&[])
            .unwrap_err();
        assert!(
            error.message.contains("no writable lexical provider"),
            "{body}\n{error:?}"
        );
    }
}

fn verify_edited_portable_ir(
    program: &fret_data::patch::CompiledModule,
    edit: impl FnOnce(&mut serde_json::Value),
) -> Result<(), fret_data::patch::FretbError> {
    let (ir, _) = program.compiled_ir().unwrap();
    let mut wire = serde_json::to_value(ir).unwrap();
    edit(&mut wire);
    let ir: CompiledIr = serde_json::from_value(wire).unwrap();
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
    ir.to_fretb(&manifest, &[]).map(|_| ())
}

fn replace_portable_type(node: &mut serde_json::Value, ty: &str) {
    let entry = node["entries"]
        .as_array_mut()
        .unwrap()
        .iter_mut()
        .find(|entry| entry["name"] == "@type")
        .unwrap();
    assert!(entry["value"].get("Type").is_some());
    entry["value"]["Type"] = if let Some(inner) = ty.strip_suffix('?') {
        serde_json::json!({"Nullable": {"Name": inner}})
    } else {
        serde_json::json!({"Name": ty})
    };
}

#[test]
fn portable_writable_providers_require_exact_linked_types() {
    use fret_data::patch::FretbError;

    for (storage, ty, target, invalid_types) in [
        ("Int", "Int", "value", ["Float", "Int?"]),
        ("Vec2", "Float", "value.x", ["Angle", "Float?"]),
        ("Vec2?", "Float?", "value.x", ["Angle?", "Float"]),
    ] {
        let body = format!(
            "extern value: {storage}\ncontext sample: {ty}\n\
             template Main {{ provide sample <=> {target}; box }}",
        );
        let program = compile(&format!("@fret(1)\n{body}"));
        portable(&program);
        for invalid in invalid_types {
            let changed = body.replace(&format!("sample: {ty}\n"), &format!("sample: {invalid}\n"));
            rejected(
                &changed,
                "writable provider must match the declared context type",
            );
            let result = verify_edited_portable_ir(&program, |ir| {
                let context = &mut ir["declarations"][1];
                assert_eq!(context["tag"], "@context");
                replace_portable_type(context, invalid);
            });
            assert!(
                matches!(result, Err(FretbError::Invalid(ref error)) if error.contains("writable context provider type mismatch")),
                "{storage} ({target}) -> {invalid}: {result:?}"
            );
        }
    }

    let readable = compile(
        "@fret(1)\nextern value: Int\ncontext sample: Float\n\
         template Main { provide sample: value; box }",
    );
    portable(&readable);
}

#[test]
fn portable_slot_projections_recover_callee_export_types() {
    let source = r#"@fret(1)
context headline: String = "fallback"
template Show {
    consume headline as caption
    text(caption) { key: "caption" }
}
template Main {
    Project(label: "projected") {
        slot body(label: item) {
            provide headline: item
            Show()
        }
    }
}
template Project<T> {
    param label: T
    slot body(label)
}
"#;
    let implicit = source
        .replace("slot body(label: item)", "box")
        .replace("provide headline: item", "provide headline: label")
        .replace("slot body(label)", "slot default(label)");
    for source in [source, implicit.as_str()] {
        let (_, loaded) = portable(&compile(source));
        let mut tree = UiTree::new();
        let mut store = DataStore::new();
        let mount = loaded
            .mount(&mut tree, &mut store, "Main", Default::default())
            .unwrap();
        let node = tree.find_by_key(mount.root(), "caption").unwrap();
        assert_eq!(tree.kind(node), Some(&NodeKind::Text("projected".into())));
    }
}

#[test]
fn portable_loop_index_and_inferred_lets_are_typed_in_lexical_scope() {
    let program = compile(
        r#"@fret(1)
extern rows: List<RowKey>
context number: Int = -1
template Show {
    consume number as current
    text(f"{current}") { key: "index" }
}
template Main {
    let active = true
    if (active) {
        for item, index in (rows) key (item) {
            provide number: index
            Show()
            let next = index + 1
            box {
                provide number: next
                Show()
            }
        }
    }
}
"#,
    );
    let (_, loaded) = portable(&program);
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let rows = store.path("rows");
    assert!(store.set(rows, vec![UiValue::from("first")].into()));
    let mount = loaded
        .mount(&mut tree, &mut store, "Main", Default::default())
        .unwrap();
    let mut texts = Vec::new();
    let mut pending = vec![mount.root()];
    while let Some(node) = pending.pop() {
        if let Some(NodeKind::Text(text)) = tree.kind(node) {
            texts.push(text.as_str());
        }
        pending.extend(tree.children(node).iter().rev().copied());
    }
    assert_eq!(texts, ["0", "1"]);

    let result = verify_edited_portable_ir(&program, |ir| {
        let binding = &mut ir["declarations"][3]["children"][0];
        assert_eq!(binding["tag"], "let");
        binding["entries"][1]["value"]["Literal"] =
            serde_json::to_value(UiValue::from("invalid")).unwrap();
    });
    assert!(
        matches!(result, Err(fret_data::patch::FretbError::Invalid(ref error))
            if error.contains("let initializer type mismatch") || error.contains("non-null Boolean")),
        "{result:?}"
    );
}

#[test]
fn portable_field_keys_accept_each_non_null_row_key_representation() {
    use fret_data::patch::FretbError;

    for (ty, key) in [
        ("String", UiValue::from("key")),
        ("Int", UiValue::I64(-42)),
        ("UInt", UiValue::U64(u64::MAX)),
        ("RowKey", UiValue::from("key")),
    ] {
        let source = format!(
            "@fret(1)\nstruct Item {{ id: {ty} }}\nextern rows: List<Item>\n\
             template Main {{ for item in (rows) key (item.id) {{ text(\"row\") {{ key: \"row\" }} }} }}",
        );
        let program = compile(&source);
        let (_, loaded) = portable(&program);
        let mut tree = UiTree::new();
        let mut store = DataStore::new();
        let rows = store.path("rows");
        let row: UiValue = [("id".into(), key)]
            .into_iter()
            .collect::<std::collections::BTreeMap<_, _>>()
            .into();
        assert!(store.set(rows, vec![row].into()));
        let mount = loaded
            .mount(&mut tree, &mut store, "Main", Default::default())
            .unwrap();
        assert!(tree.find_by_key(mount.root(), "row").is_some());

        let result = verify_edited_portable_ir(&program, |ir| {
            let record = &mut ir["declarations"][0];
            assert_eq!(record["tag"], "@struct");
            replace_portable_type(&mut record["children"][0], &format!("{ty}?"));
        });
        assert!(
            matches!(result, Err(FretbError::Invalid(ref error)) if error.contains("non-null RowKey")),
            "{ty}: {result:?}"
        );
    }
}

#[test]
fn context_writer_requires_explicit_two_way_parameter_supply() {
    use fret_core::{ChangeSource, EventKind};
    use fret_data::patch::mount_blueprint;

    let source = r#"@fret(1)
context count: Int = 0
template Reader {
    consume inout! count as current
    button { key: "advance"; on click => set current = current + 1 }
}
template Wrapper {
    param inout input: Int = 0
    provide count <=> input
    Reader()
}
template Main {
    state counter: Int = 7
    Wrapper(input <=> counter)
}
"#;
    for argument in ["input: counter", "input: 7"] {
        let invalid = source.replace("input <=> counter", argument);
        let mut tree = UiTree::new();
        let Err(error) = mount_blueprint(
            &mut tree,
            &mut DataStore::new(),
            parse_blueprint(&invalid).unwrap(),
            "Main",
            None,
        ) else {
            panic!("mounted a writable context through one-way supply `{argument}`");
        };
        assert!(
            error.message.contains("writ") || error.message.contains("read-only"),
            "{error}"
        );
        assert!(tree.is_empty());
    }

    // An optional reader leaves validation of the provider's live writer to mount admission.
    let read_only = source
        .replace("consume inout! count", "consume count")
        .replace("on click => set current = current + 1", "")
        .replace("input <=> counter", "input: counter");
    let program = compile(&read_only);
    let error = program
        .mount(
            &mut UiTree::new(),
            &mut DataStore::new(),
            "Main",
            Default::default(),
        )
        .unwrap_err();
    assert!(error.message.contains("writable provider"), "{error}");

    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mount = compile(source)
        .mount(&mut tree, &mut store, "Main", Default::default())
        .unwrap();
    let button = tree.find_by_key(mount.root(), "advance").unwrap();
    assert!(tree.trigger(button, &EventKind::Click, ChangeSource::Programmatic));
    store.publish_frame(&mut tree, []).unwrap();
    assert_eq!(
        mount.get_local(&store, mount.root_instance(), "counter"),
        Some(&8.into())
    );
}

#[test]
fn context_fallback_binds_instance_paths_before_initializing_dependents() {
    let program = compile(
        r#"@fret(1)
context count: Int
template Reader {
    param start: Int
    state seed: Int = start
    computed adjusted: Int = seed + 1
    out doubled: Int = adjusted * 2
    consume count as current = seed + adjusted + doubled
    state initial: Int = current
    computed caption: String = f"{current}/{initial}"
    text(caption)
}
template Main {
    Reader(start: 7) @key("left")
    Reader(start: 20) @key("right")
}
"#,
    );
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mut mount = program
        .mount(&mut tree, &mut store, "Main", Default::default())
        .unwrap();
    let [left, right]: [_; 2] = tree.children(mount.root()).try_into().unwrap();
    let left_instance = mount.instance(left).unwrap();
    let right_instance = mount.instance(right).unwrap();
    assert_ne!(left_instance, right_instance);
    assert_ne!(
        mount.local_path(left_instance, "seed"),
        mount.local_path(right_instance, "seed")
    );
    assert_eq!(tree.kind(left), Some(&NodeKind::Text("31/31".into())));
    assert_eq!(tree.kind(right), Some(&NodeKind::Text("83/83".into())));

    assert!(mount.set_local(&mut store, left_instance, "seed", 10.into()));
    mount.flush(&mut tree, &mut store).unwrap();
    assert_eq!(tree.kind(left), Some(&NodeKind::Text("43/31".into())));
    assert_eq!(tree.kind(right), Some(&NodeKind::Text("83/83".into())));
}

#[test]
fn forwarded_context_preserves_writer_channel_and_commit_policy() {
    use fret_core::{CommitPolicy, value::VectorChannel};
    use fret_data::patch::mount_blueprint;

    let source = r#"@fret(1)
context position: Number
context forwarded: Number
extern target: Vec3
template Input {
    param inout! model: Number
    text_input { key: "input"; value <=> model }
}
template Reader {
    consume inout! forwarded as current
    Input(model <=> current)
}
template Relay {
    consume inout! position as incoming
    provide forwarded <=> incoming
    Reader()
}
template Wrapper {
    param inout! point: Vec3
    provide position <=> point.x
    Relay()
}
template Main { Wrapper(point <=> target using enter) }
"#;
    for operator in ["<=>", "<=>?"] {
        let source = source.replace("model <=> current", &format!("model {operator} current"));
        let mut tree = UiTree::new();
        let mut store = DataStore::new();
        let target = store.path("target");
        assert!(store.set(target, UiValue::Vec3([1., 2., 3.])));
        let mount = compile(&source)
            .mount(&mut tree, &mut store, "Main", Default::default())
            .unwrap();
        let input = tree.find_by_key(mount.root(), "input").unwrap();
        let route = mount.write_binding(input, "value").unwrap();
        assert_eq!(
            store.vector_projection(route.path),
            Some((target, VectorChannel::X))
        );
        assert_eq!(route.commit, CommitPolicy::Enter);
        assert_eq!(tree.kind(input), Some(&NodeKind::Text("1".into())));

        let argument = format!("model {operator} current");
        for (target, replacement) in [
            (argument.as_str(), format!("{argument} using blur")),
            ("value <=> model", "value <=> model using blur".to_owned()),
        ] {
            let invalid = source.replace(target, &replacement);
            let mut rejected = UiTree::new();
            let mut scratch_store = DataStore::new();
            let path = scratch_store.path("target");
            assert!(scratch_store.set(path, UiValue::Vec3([1., 2., 3.])));
            let error = mount_blueprint(
                &mut rejected,
                &mut scratch_store,
                parse_blueprint(&invalid).unwrap(),
                "Main",
                None,
            )
            .unwrap_err();
            assert!(
                error.message.contains("conflicting commit policies"),
                "{error}"
            );
            assert!(rejected.is_empty());
        }
    }
}

#[test]
fn generic_reload_resets_only_state_with_changed_nominal_type() {
    let source = r#"@fret(1)
enum First { Idle, Done }
enum Second { Idle, Done }
template Editor<T> {
    param initial: T
    state stored: T = initial
    state draft: String = "initial"
    text_input { key: "editor"; value <=> draft }
}
template Main { Editor::<First>(initial: First::Done) @key("call") }
"#;
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mut mount = compile(source)
        .mount(&mut tree, &mut store, "Main", Default::default())
        .unwrap();
    let editor = tree.find_by_key(mount.root(), "editor").unwrap();
    let instance = mount.instance(editor).unwrap();
    let stored = mount.local_path(instance, "stored").unwrap();
    let draft = mount.local_path(instance, "draft").unwrap();
    assert!(mount.set_local(&mut store, instance, "stored", "Idle".into()));
    assert!(mount.set_local(&mut store, instance, "draft", "edited".into()));

    let reordered = source.replace("enum First", "enum Unrelated { Only }\nenum First");
    patch_blueprint(
        &mut tree,
        &mut store,
        &mut mount,
        parse_blueprint(&reordered).unwrap(),
    )
    .unwrap();
    assert_eq!(mount.local_path(instance, "stored"), Some(stored));
    assert_eq!(
        mount.get_local(&store, instance, "stored"),
        Some(&"Idle".into())
    );

    let revised = reordered.replace(
        "::<First>(initial: First::Done)",
        "::<Second>(initial: Second::Done)",
    );
    patch_blueprint(
        &mut tree,
        &mut store,
        &mut mount,
        parse_blueprint(&revised).unwrap(),
    )
    .unwrap();
    assert_eq!(tree.find_by_key(mount.root(), "editor"), Some(editor));
    assert_eq!(mount.instance(editor), Some(instance));
    assert_ne!(mount.local_path(instance, "stored"), Some(stored));
    assert_eq!(
        mount.get_local(&store, instance, "stored"),
        Some(&"Done".into())
    );
    assert_eq!(mount.local_path(instance, "draft"), Some(draft));
    assert_eq!(
        mount.get_local(&store, instance, "draft"),
        Some(&"edited".into())
    );
}

#[test]
fn generic_locals_are_accessible_through_the_authored_template_name() {
    let program = compile(
        r#"@fret(1)
template Editor<T> {
    param initial: T
    state stored: T = initial
    text("editor")
}
template Main {
    Editor::<Int>(initial: 7) @key("int")
    Editor::<String>(initial: "seed") @key("string")
}
"#,
    );
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mount = program
        .mount(&mut tree, &mut store, "Main", Default::default())
        .unwrap();
    let [int, string]: [_; 2] = tree.children(mount.root()).try_into().unwrap();
    let int = mount.instance(int).unwrap();
    let string = mount.instance(string).unwrap();
    let int_path = mount.local_path_for("Editor", int, "stored").unwrap();
    let string_path = mount.local_path_for("Editor", string, "stored").unwrap();
    assert_ne!(int_path, string_path);
    assert!(mount.set_local_for(&mut store, "Editor", int, "stored", 9.into()));
    assert_eq!(
        mount.get_local_for(&store, "Editor", int, "stored"),
        Some(&9.into())
    );
    assert_eq!(
        mount.get_local_for(&store, "Editor", string, "stored"),
        Some(&"seed".into())
    );
    assert!(mount.local_path_for("Main", int, "stored").is_none());
    assert!(!mount.set_local_for(&mut store, "Main", int, "stored", 11.into()));
}

#[test]
fn portable_nominal_context_checks_bare_token_types() {
    use fret_data::patch::FretbError;

    for (ty, query) in INVALID_CONTEXT_QUERIES {
        for (statement, tag) in [
            ("provide sample: initial", "provide"),
            ("consume sample as value = initial", "consume"),
        ] {
            let program = compile(&format!(
                "@fret(1)\nextern initial: {ty}\ncontext sample: {ty}\n\
                 template Main {{ {statement}; box }}"
            ));
            let result = verify_edited_portable_ir(&program, |ir| {
                let main = ir["declarations"]
                    .as_array_mut()
                    .unwrap()
                    .iter_mut()
                    .find(|node| node["tag"] == "template")
                    .unwrap();
                let context = main["children"]
                    .as_array_mut()
                    .unwrap()
                    .iter_mut()
                    .find(|node| node["tag"] == tag)
                    .unwrap();
                let entries = context["entries"].as_array_mut().unwrap();
                let entry = if tag == "provide" {
                    entries
                        .iter_mut()
                        .filter(|entry| entry["name"].is_null())
                        .nth(1)
                } else {
                    entries.iter_mut().find(|entry| entry["name"] == "default")
                }
                .unwrap();
                entry["value"] = serde_json::json!({"ReadToken": format!("${query}")});
            });
            assert!(
                matches!(result, Err(FretbError::Invalid(ref error)) if error == "IR context value type mismatch"),
                "{tag}: {query} -> {ty}: {result:?}"
            );
        }
    }
}

#[test]
fn deprecated_context_warns_on_provide_and_consume() {
    let source = r#"@fret(1)
context old_theme: String = "light" @deprecated(note: "use new_theme", since: "1.1")
template Leaf {
    consume old_theme as theme
    text(theme)
}
template Main {
    provide old_theme: "dark"
    Leaf()
}
"#;
    let module = parse_blueprint(source).unwrap().compile(&[]).unwrap();
    let warnings = module.type_graph().warnings();
    assert_eq!(
        warnings.len(),
        2,
        "expected provide + consume warnings: {warnings:?}"
    );
    assert!(
        warnings.iter().all(|warning| warning
            .message
            .contains("`old_theme` is deprecated since 1.1: use new_theme")),
        "{warnings:?}"
    );
    assert_ne!(warnings[0].span, warnings[1].span);
}
