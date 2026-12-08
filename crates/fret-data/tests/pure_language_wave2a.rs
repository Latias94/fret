use fret_core::{NodeKind, UiTree};
use fret_data::{
    BlueprintDraft, DataStore, MountId, SandboxLimit, SandboxPolicy, UiValue, ValidationKind,
    ValueKind,
    expr::{CatalogSignature, ExprType, LocalizationProfile},
    i18n::{L10nRequest, Localizer},
    parse_blueprint,
    patch::CompiledIr,
    schema::EngineRegistryPins,
};

#[test]
fn pure_declarations_fold_and_blocks_keep_lexical_bindings() {
    let source = r#"@fret(1)
type Count = Int
const offset: Count = add(1_000, 2)
fn add(x: Count, y: Int) -> Int = x + y
fn label(x: Count, _: Int, _: Int) -> String {
    let _ignored = x
    let _ = 1
    let _ = 2
    let total: Count = x + offset
    f"{total}"
}
extern n: Count
template Projection {
    param input: String
    out value: String {
        let scoped = f"out {input}"
        scoped
    }
    box
}
template Main {
    computed message: String {
        let n = label(n, 1, 2)
        n
    }
    Projection &projection(input: message)
    text(&projection.value) { key: "message" }
}
"#;
    let program = parse_blueprint(source).unwrap().compile(&[]).unwrap();
    let mut store = DataStore::new();
    let n = store.path("n");
    assert!(store.set(n, UiValue::I64(3)));
    let mut tree = UiTree::new();
    let mount = program
        .mount(&mut tree, &mut store, "Main", Default::default())
        .unwrap();
    let text = tree.find_by_key(mount.root(), "message").unwrap();
    assert_eq!(tree.kind(text), Some(&NodeKind::Text("out 1005".into())));
    for local in ["offset", "_", "_ignored", "total", "scoped"] {
        assert!(store.find_path(&mount.namespace().qualify(local)).is_none());
    }
}

#[test]
fn pure_declarations_preserve_nominal_types_and_check_every_argument() {
    for source in [
        "fn clean(s: Size) -> Length = s ?? 1px",
        "struct A { x: Int }; struct B { x: Int }; fn b(a: A) -> B = a ?? a",
        "enum E { Hit(Int), Miss }; fn bogus() -> E = {oops: 3}",
        r#"enum E { Hit(Int), Miss }; fn bogus() -> E = variant("Oops", 15)"#,
        "struct R { x: Int }; fn missing(r: R) -> Bool = r.typo",
        "const dt: Duration = 90deg",
        "const a: Angle = 5ms",
        "fn take(x: Bool) -> Bool = x; fn wrong() -> Bool = take(abs(true))",
        "template Main { param angle: Angle = 5ms; box }",
    ] {
        assert!(
            parse_blueprint(&format!("@fret(1)\n{source}\n"))
                .unwrap()
                .compile(&[])
                .is_err(),
            "{source}"
        );
    }
    for value in [
        "abs(4)",
        "min(1, 2)",
        "max(1, 2)",
        "clamp(1, 0, 2)",
        "round(1.5)",
        "floor(1.5)",
        "ceil(1.5)",
        "lerp(1, 2, 0.5)",
        "len([1, 2])",
    ] {
        for body in [format!("word({value})"), format!("f\"{{word({value})}}\"")] {
            let source = format!(
                "@fret(1)\nfn word(x: String) -> String = x\nfn wrong() -> String = {body}\n"
            );
            assert!(
                parse_blueprint(&source).unwrap().compile(&[]).is_err(),
                "{body}"
            );
        }
    }
}

#[test]
fn linked_matches_and_calls_use_lexical_bindings_and_full_types() {
    let source = r#"@fret(1)
enum Phase { Idle, Active(Int) }
type Stage = Phase
type Count = Int
action save(Count) = "host.save"
action save_again(Int) = "host.save"
fn select(active: Bool) -> Phase = match (!active, active) {
    (true, _) => Phase::Idle,
    (false, _) => Stage::Active(4)
}
fn keep(k: RowKey) -> RowKey = match (k) { x => x }
fn show(p: Phase) -> String = f"{match (p) { Stage::Idle => 0, Stage::Active(n) => n }}"
fn transparent_value(transparent: Int) -> Int = transparent
const result: Int = match (7) { _n => _n }
extern i: String
template Main {
    text(f"{show(select(true))}:{transparent_value(result)}") { key: "summary" }
    for _row, i in ([1, 2]) key (_row) {
        text(f"{_row}:{i + 1}")
    }
}
"#;
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let i = store.path("i");
    assert!(store.set(i, "outside".into()));
    let mount = parse_blueprint(source)
        .unwrap()
        .compile(&[])
        .unwrap()
        .mount(&mut tree, &mut store, "Main", Default::default())
        .unwrap();
    let summary = tree.find_by_key(mount.root(), "summary").unwrap();
    assert_eq!(tree.kind(summary), Some(&NodeKind::Text("4:7".into())));
}

#[test]
fn enum_match_domain_shares_payload_types() {
    let mut source = String::from("@fret(1)\nenum E0 { Leaf }\n");
    for i in 1..=32 {
        let previous = i - 1;
        use std::fmt::Write;
        writeln!(source, "enum E{i} {{ A(E{previous}), B(E{previous}) }}").unwrap();
    }
    source.push_str("fn get(x: E32) -> Int = match (x) { A(A(_)) => 1, _ => 0 }\n");
    parse_blueprint(&source).unwrap().compile(&[]).unwrap();
}

#[test]
fn pure_calls_share_the_mount_scan_and_string_budgets() {
    let source = r#"@fret(1)
extern caption: String
fn count() -> Int = len(filter_contains([{label: "x"}, {label: "y"}], "label", "x"))
fn twice() -> Int = count() + count()
fn doubled(value: String) -> String = f"{value}{value}"
template Scans { if (twice() == 2) { text("visible") } }
template Strings { text(doubled(caption)) }
"#;
    let draft = BlueprintDraft::new(parse_blueprint(source).unwrap());
    let namespace = MountId("mod.pure-budget".into());
    let mut policy = SandboxPolicy::for_mount(namespace.clone());
    policy.allow_read("caption");
    let mount = |template, policy: &SandboxPolicy| {
        let mut store = DataStore::new();
        let caption = store.path("caption");
        assert!(store.set(caption, "x".repeat(80).into()));
        draft.mount(
            &mut UiTree::new(),
            &mut store,
            template,
            Some(namespace.clone()),
            policy,
        )
    };
    policy.limits.max_for_items = 3;
    let issues = mount("Scans", &policy).unwrap_err();
    assert_eq!(
        issues[0].kind,
        ValidationKind::Limit(SandboxLimit::ForItems)
    );
    policy.limits.max_for_items = 4;
    assert!(mount("Scans", &policy).is_ok());
    policy.limits.max_string_bytes = 128;
    let issues = mount("Strings", &policy).unwrap_err();
    assert_eq!(
        issues[0].kind,
        ValidationKind::Limit(SandboxLimit::StringBytes)
    );
    policy.limits.max_string_bytes = 256;
    mount("Strings", &policy).unwrap();
}

#[test]
fn constant_folding_bounds_string_output() {
    let long = "word".repeat(4500);
    let source =
        format!("@fret(1)\nfn fixed() -> String = \"{long}\"\nconst result: String = fixed()\n");
    let error = parse_blueprint(&source).unwrap().compile(&[]).unwrap_err();
    assert!(error.message.contains("string"), "{error}");
}

#[test]
fn pure_and_alias_cycles_and_ambient_reads_are_link_errors() {
    for (source, message) in [
        ("type A = List<B>\ntype B = A", "cyclic type alias"),
        (
            "const a: Int = f()\nfn f() -> Int = a",
            "cyclic pure declaration",
        ),
        (
            "fn f() -> Int = g()\nfn g() -> Int = f()",
            "cyclic pure declaration",
        ),
        ("extern a: Int\nfn f() -> Int = a", "pure expression"),
        ("fn f() -> Bool = $(env.reduced-motion)", "pure expression"),
        ("fn f() -> NodeRef = &thing", "pure expression"),
    ] {
        let error = parse_blueprint(&format!("@fret(1)\n{source}\n"))
            .and_then(|blueprint| blueprint.compile(&[]))
            .unwrap_err();
        assert!(error.message.contains(message), "{source}: {error}");
    }
}

#[test]
fn nested_patterns_shadow_module_constants_and_fn_faults_recover() {
    let source = r#"@fret(1)
enum ValueBox { Item(Int) }
enum ResultBox { Ok(ValueBox) }
const picked: Int = match (ResultBox::Ok(ValueBox::Item(12)), true) {
    (Ok(Item(picked)), true) => picked,
    _ => 0
}
fn divide(by: Int) -> Number = 1 / by
fn absent() -> Int? = null
template Main {
    text(f"{picked}:{divide(0) recover 4}:{absent() ?? 9}") { key: "result" }
}
"#;
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mount = parse_blueprint(source)
        .unwrap()
        .compile(&[])
        .unwrap()
        .mount(&mut tree, &mut store, "Main", Default::default())
        .unwrap();
    let node = tree.find_by_key(mount.root(), "result").unwrap();
    assert_eq!(tree.kind(node), Some(&NodeKind::Text("12:4:9".into())));
}

#[test]
fn spreads_respect_source_order_and_nominal_field_coverage() {
    let source = r#"@fret(1)
struct Row { count: Int; label: String }
struct Unrelated { count: Int; label: String }
const first: Row = {count: 9, label: "first"}
const last: Row = {count: 17, label: "last"}
const count: Int = 42
const row: Row = { ...first, count, ...last, label: "after" }
const base: List<Int> = [8, 9]
const numbers: List<Int> = [0, ...base, ...[], count]
template Main {
    text(f"{row.label}:{row.count}:{numbers[2] ?? 0}") { key: "spread" }
}
"#;
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mount = parse_blueprint(source)
        .unwrap()
        .compile(&[])
        .unwrap()
        .mount(&mut tree, &mut store, "Main", Default::default())
        .unwrap();
    let node = tree.find_by_key(mount.root(), "spread").unwrap();
    assert_eq!(tree.kind(node), Some(&NodeKind::Text("after:17:9".into())));
    for (old, new, expected) in [
        (
            "{ ...first, count, ...last, label: \"after\" }",
            "{ count }",
            "missing required",
        ),
        (
            "{ ...first, count, ...last, label: \"after\" }",
            "{ ...first, count, count: 2 }",
            "duplicate record field",
        ),
        ("first: Row", "first: Unrelated", "exact same nominal type"),
        (
            "base: List<Int> = [8, 9]",
            "base: List<String> = [\"8\", \"9\"]",
            "list spread element type",
        ),
    ] {
        let error = parse_blueprint(&source.replace(old, new))
            .unwrap()
            .compile(&[])
            .unwrap_err();
        assert!(error.message.contains(expected), "{error}");
    }
}

struct Messages;

impl Localizer for Messages {
    fn revision(&self) -> u64 {
        1
    }

    fn locale(&self) -> &str {
        "en"
    }

    fn direction(&self) -> fret_core::layout::Direction {
        fret_core::layout::Direction::Ltr
    }

    fn format(&self, request: &L10nRequest<'_>, out: &mut String) -> bool {
        assert_eq!(request.key, "measure");
        let args: Vec<_> = request.args().collect();
        assert_eq!(
            args,
            [("count", &UiValue::I64(9)), ("unit", &UiValue::from("px"))]
        );
        out.push_str("9 px");
        true
    }
}

#[test]
fn anonymous_spreads_supply_the_final_shape_to_a_pinned_fluent_catalog() {
    let source = r#"@fret(1)
template Main {
    let defaults = { count: 1, unit: "px" }
    let count = 9
    text(t("measure", args: {...defaults, count})) { key: "localized" }
}
"#;
    let profile = LocalizationProfile {
        strict: true,
        catalogs: Some(
            [CatalogSignature {
                domain: None,
                key: "measure".into(),
                attr: None,
                has_base_message: true,
                arguments: [
                    ("count".into(), ExprType::new(ValueKind::I64, false)),
                    ("unit".into(), ExprType::new(ValueKind::Str, false)),
                ]
                .into(),
            }]
            .into(),
        ),
        ..Default::default()
    };
    let compile = |source: &str| {
        parse_blueprint(source)
            .unwrap()
            .with_localization(0, profile.clone())
            .compile(&[])
    };
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    store.set_localizer(Some(Box::new(Messages)));
    let mount = compile(source)
        .unwrap()
        .mount(&mut tree, &mut store, "Main", Default::default())
        .unwrap();
    let node = tree.find_by_key(mount.root(), "localized").unwrap();
    assert_eq!(tree.kind(node), Some(&NodeKind::Text("9 px".into())));
    let wrong = source.replace("let count = 9", "let count = \"nine\"");
    assert!(
        compile(&wrong)
            .unwrap_err()
            .message
            .contains("pinned catalog")
    );
}

#[test]
fn constants_reach_loop_budgets_and_legacy_choreography_times() {
    let source = r#"@fret(1)
enum Mode { First, Second }
state mode: Mode = First
fn choose_time(instant: Bool, normal: Duration) -> Duration {
    let selected = instant ? 0ms : normal
    selected
}
const duration: Duration = choose_time(false, 1_200ms)
const offset: Duration = 50ms
const maximum: u64 = 2u64
const rows: List<Int> = [1, 2]
keyframes appear { from { opacity: 0 }; to { opacity: 1 } }
template Main {
    choreography flow(mode) {
        from First -> Second {
            handoff: overlap(offset)
            &target { play "appear" duration: duration curve: "linear" at offset }
            cue("motion/arrival") at offset
        }
    }
    box &target {
        for row, _ in (rows) key (row) {
            @bounded(max: maximum)
            text(f"{row}")
        }
    }
}
"#;
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    parse_blueprint(source)
        .unwrap()
        .compile(&[])
        .unwrap()
        .mount(&mut tree, &mut store, "Main", Default::default())
        .unwrap();
    for invalid in [
        source.replace(
            "const offset: Duration = 50ms",
            "const offset: Angle = 1deg",
        ),
        source.replace("duration: duration", "duration: 90deg"),
    ] {
        let error = parse_blueprint(&invalid).unwrap().compile(&[]).unwrap_err();
        assert!(
            error.message.contains("type") || error.message.contains("unit"),
            "{error}"
        );
    }
}

#[test]
fn deprecated_cases_warn_at_nested_patterns_in_all_match_forms() {
    let source = r#"@fret(1)
enum Phase {
    Old @deprecated(note: "Use Ready", since: "2.0.0"),
    Ready
}
enum Packet { Data(Phase) }
action save()
extern current: Packet
computed display: String {
    match (current) { Data(Old) => "old", _ => "ready" }
}
template Main {
    match (current) {
        Data(Old) => { text(display) }
        _ => { box }
    }
    button {
        on click => {
            match (current, true) {
                (Data(Old), true) => emit save()
                _ => emit save()
            }
        }
    }
}
"#;
    let module = parse_blueprint(source).unwrap().compile(&[]).unwrap();
    let warnings = module.type_graph().warnings();
    assert_eq!(warnings.len(), 3, "{warnings:?}");
    for warning in warnings {
        assert_eq!(
            warning.message,
            "`Old` is deprecated since 2.0.0: Use Ready"
        );
        assert!(
            source[warning.span.start..].starts_with("Old)"),
            "{warning}"
        );
    }
}

#[test]
fn deprecation_diagnostics_and_pure_metadata_erase_before_fretb() {
    let source = r#"@fret(1)
type Count = Int @deprecated(note: "Use Int", since: "2.0.0")
const bias: Count = 7 @deprecated(note: "Pass the offset")
fn double(value: Count) -> Int = value + value @deprecated(note: "Use multiplication")
extern n: Count
computed scaled: Int {
    let n = double(n)
    n + bias
}
template Main {
    text { key: "scaled"; value: f"{scaled}" }
}
"#;
    let module = parse_blueprint(source).unwrap().compile(&[]).unwrap();
    let warnings = module.type_graph().warnings();
    for (name, count) in [("Count", 3), ("bias", 1), ("double", 1)] {
        assert_eq!(
            warnings
                .iter()
                .filter(|warning| warning
                    .message
                    .starts_with(&format!("`{name}` is deprecated")))
                .count(),
            count,
            "{warnings:?}"
        );
    }
    let digest = "0".repeat(64);
    let manifest = module
        .engine_schema_manifest(
            1,
            EngineRegistryPins {
                intrinsics: digest.clone(),
                codecs: digest.clone(),
                directives: digest.clone(),
                capabilities: digest.clone(),
                reflection: digest,
            },
        )
        .unwrap();
    let (ir, _) = module.compiled_ir().unwrap();
    let bytes = ir.to_fretb(&manifest, &[]).unwrap();
    let payload = String::from_utf8_lossy(&bytes);
    for metadata in [
        "@deprecated",
        "Use Int",
        "Pass the offset",
        "Use multiplication",
        "Count",
        "double",
        "bias",
    ] {
        assert!(!payload.contains(metadata), "{metadata}");
    }
    let loaded =
        CompiledIr::load_fretb(&bytes, &manifest, &[], &SandboxPolicy::trusted(), None).unwrap();
    let mut store = DataStore::new();
    let n = store.path("n");
    assert!(store.set(n, UiValue::I64(9)));
    let mut tree = UiTree::new();
    let mount = loaded
        .mount(&mut tree, &mut store, "Main", Default::default())
        .unwrap();
    let node = tree.find_by_key(mount.root(), "scaled").unwrap();
    assert_eq!(tree.kind(node), Some(&NodeKind::Text("25".into())));
}

#[test]
fn portable_matches_and_rich_spans_preserve_captures_and_alias_types() {
    let source = r#"@fret(1)
enum Payload { Text(String) }
enum Message { Data(Payload), Missing }
type Incoming = Message
type Placement = "top" | "bottom"
state message: Incoming = Message::Data(Payload::Text("hello"))
extern placement: Placement
template Main {
    rich_text(rich_spans([
        span(match (message) { Incoming::Data(Text(caption)) => caption, _ => "empty" }, underline: true),
        span(match (placement) { "top" => " above", "bottom" => " below" }),
    ])) { key: "result" }
}
"#;
    let module = parse_blueprint(source).unwrap().compile(&[]).unwrap();
    let digest = "0".repeat(64);
    let manifest = module
        .engine_schema_manifest(
            1,
            EngineRegistryPins {
                intrinsics: digest.clone(),
                codecs: digest.clone(),
                directives: digest.clone(),
                capabilities: digest.clone(),
                reflection: digest,
            },
        )
        .unwrap();
    let (ir, _) = module.compiled_ir().unwrap();
    let bytes = ir.to_fretb(&manifest, &[]).unwrap();
    let loaded =
        CompiledIr::load_fretb(&bytes, &manifest, &[], &SandboxPolicy::trusted(), None).unwrap();
    for program in [module, loaded] {
        let mut store = DataStore::new();
        let placement = store.path("placement");
        assert!(store.set(placement, "top".into()));
        let mut tree = UiTree::new();
        let mount = program
            .mount(&mut tree, &mut store, "Main", Default::default())
            .unwrap();
        let node = tree.find_by_key(mount.root(), "result").unwrap();
        let Some(NodeKind::RichText(rich)) = tree.kind(node) else {
            panic!("expected rich text");
        };
        assert_eq!(rich.text, "hello above");
        assert_eq!(rich.spans[0].range, 0..5);
        assert!(rich.spans[0].underline);
    }
}

#[test]
fn coalesce_contextualizes_non_empty_nominal_record_and_list_fallbacks() {
    let source = r#"@fret(1)
struct Tab {
    id: String
    label: String
}
extern tabs: List<Tab>?
extern active_tab: Tab?
template TabStrip {
    param items: List<Tab>
    param current: Tab
    row {
        text(current.label) { key: "current" }
        for item in (items) key (item.id) {
            text(item.label) { key: "label" }
        }
    }
}
template Main {
    TabStrip(
        items: tabs ?? [{ id: "scene", label: "Scene" }],
        current: active_tab ?? { id: "scene", label: "Scene" },
    )
}
"#;
    let module = parse_blueprint(source).unwrap().compile(&[]).unwrap();
    let mut store = DataStore::new();
    let mut tree = UiTree::new();
    let mount = module
        .mount(&mut tree, &mut store, "Main", Default::default())
        .unwrap();
    let current = tree.find_by_key(mount.root(), "current").unwrap();
    assert_eq!(tree.kind(current), Some(&NodeKind::Text("Scene".into())));
}
