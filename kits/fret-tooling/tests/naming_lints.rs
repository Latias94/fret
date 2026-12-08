use fret_tooling::{
    Applicability, ByteSpan, Diagnostic, DocumentIndex, Severity,
    catalog::{TagScope, standard_descriptor_catalog},
    projection_diagnostics,
    semantic::Projection,
    source_diagnostics,
};

fn check(projection: &Projection<'_>, documents: &[Projection<'_>]) -> Vec<Diagnostic> {
    let index = projection.index;
    assert!(index.parse().is_ok(), "{:?}", index.parse().diagnostics());
    let diagnostics = projection_diagnostics(
        projection,
        documents,
        &standard_descriptor_catalog(),
        &TagScope::default(),
    );
    diagnostics
        .into_iter()
        .map(|diagnostic| diagnostic.into_diagnostic())
        .filter(|diagnostic| {
            matches!(
                diagnostic.code,
                "non_standard_acronym"
                    | "unused_binding"
                    | "non_snake_module_filename"
                    | "rust_keyword_collision"
            )
        })
        .inspect(|diagnostic| {
            assert_eq!(diagnostic.severity, Severity::Warning);
            assert_eq!(diagnostic.uri, index.uri());
            assert_eq!(diagnostic.version.as_deref(), Some(index.revision()));
            if !diagnostic.edits.is_empty() {
                assert_eq!(diagnostic.code, "unused_binding");
                assert_eq!(
                    diagnostic.applicability,
                    Some(Applicability::MachineApplicable)
                );
            }
        })
        .collect()
}

fn naming(uri: &str, source: &str) -> Vec<Diagnostic> {
    check(
        &Projection {
            index: &DocumentIndex::new(uri, source),
            imports: Default::default(),
        },
        &[],
    )
}

fn subjects<'a>(source: &'a str, diagnostics: &[Diagnostic], code: &str) -> Vec<&'a str> {
    assert!(
        diagnostics.iter().all(|item| item.code == code),
        "{diagnostics:?}"
    );
    diagnostics
        .iter()
        .map(|item| &source[item.span.start..item.span.end])
        .collect()
}

#[test]
fn acronym_warnings_cover_type_declarations_variants_and_parameters() {
    let source = r#"@fret(1)
template HUDPhase<KV> { box }
export struct UIButton<T> { item: T }
enum SRGBColor { RGB, HDRHeadroom, legacy }
type RowID<IO> = Other::ID
type HTTPServer = String
struct HTML5Parser {}
fn identity<ID>(_item: ID) -> Int = 0
keymap URLParser {}
"#;
    let diagnostics = naming("naming.fret", source);
    assert_eq!(
        subjects(source, &diagnostics, "non_standard_acronym"),
        [
            "HUDPhase",
            "KV",
            "UIButton",
            "SRGBColor",
            "RGB",
            "HDRHeadroom",
            "RowID",
            "IO",
            "HTTPServer",
            "HTML5Parser",
            "ID",
            "URLParser"
        ]
    );
    for (diagnostic, suggestion) in diagnostics.iter().zip([
        "HudPhase",
        "Kv",
        "UiButton",
        "SrgbColor",
        "Rgb",
        "HdrHeadroom",
        "RowId",
        "Io",
        "HttpServer",
        "Html5Parser",
        "Id",
        "UrlParser",
    ]) {
        assert!(diagnostic.compact().contains(&format!("`{suggestion}`")));
    }
}

#[test]
fn conventional_pascal_case_legacy_cases_and_type_references_are_quiet() {
    let source = r#"@fret(1)
template HudPhase<T, U, K, V, E> { box }
struct HdrHeadroom { color: SrgbColor }
enum SrgbColor { Button, T, legacy }
type RowId = old::URL
struct XAxis {}
struct TBox {}
struct Vec2DArray {}
fn identity<T>(item: T) -> T = item
keymap Shortcuts {}
"#;
    assert!(naming("naming.fret", source).is_empty());
}

#[test]
fn invalid_filename_stems_have_valid_snake_case_suggestions() {
    for (uri, expected) in [
        ("MyButton.fret", "my_button.fret"),
        ("example-1.fret", "example_1.fret"),
        ("@acme/ui/components/nav-bar.fret", "nav_bar.fret"),
        ("/workspace/HUDPanel.fret", "hud_panel.fret"),
        ("file:///workspace/Nav%20Bar.fret#selection", "nav_bar.fret"),
        ("asset://MyButton.fret", "my_button.fret"),
        ("C:MyButton.fret", "my_button.fret"),
        ("untitled:/draft/MyButton.fret", "my_button.fret"),
        (r"C:\workspace\_page__2.fret", "page_2.fret"),
        ("pages/2fast.fret", "module_2fast.fret"),
        ("pages/___ .fret", "module.fret"),
        ("pages/_con.fret", "module_con.fret"),
        ("pages/LPT1.fret", "module_lpt1.fret"),
    ] {
        let diagnostics = naming(uri, "@fret(1)\n");
        assert_eq!(diagnostics.len(), 1, "{uri}: {diagnostics:?}");
        let warning = &diagnostics[0];
        assert_eq!(warning.code, "non_snake_module_filename");
        assert_eq!(warning.span, ByteSpan::default());
        assert!(warning.compact().contains(&format!("`{expected}`")));
        assert!(fret_data::asset::AssetUri::new(expected).is_ok());
        assert!(naming(expected, "@fret(1)\n").is_empty());
    }
}

#[test]
fn snake_case_filenames_and_documents_without_fret_paths_are_quiet() {
    for uri in [
        "button.fret",
        "file:///some/UPPER_DIR/log_console.fret",
        "@acme/ui/index.fret",
        "three_kingdoms_menu.fret",
        "item2_3d.fret",
        "",
        "<memory>",
        "untitled:Untitled-1",
        "https://MyButton.fret",
        "https://example.fret/",
        "SomeModule.txt",
    ] {
        assert!(naming(uri, "@fret(1)\n").is_empty(), "{uri}");
    }
}

#[test]
fn filename_warnings_apply_to_package_and_disk_paths() {
    let source = "@fret(1)\n";
    for (path, package) in [
        ("themes/high-contrast.fret", "@fret-ui/app"),
        ("app/_craft_page.fret", "@fret-ui/stories"),
    ] {
        let disk = naming(path, source);
        let package = naming(&format!("{package}/{path}"), source);
        assert_eq!(disk.len(), 1, "{path}");
        assert_eq!(disk[0].code, "non_snake_module_filename");
        assert_eq!(package.len(), 1);
        assert_eq!(package[0].message, disk[0].message);
    }
}

#[test]
fn rust_keywords_on_exported_contracts_and_host_declarations_warn() {
    let source = r#"@fret(1)
export template Self {
    param inout! async: Int
    event await(type: Int)
    out gen: Int = 0
}
export struct Self { type: String; match: Int }
export enum Self { Ready(ref: Int, move: Int), Idle }
export type Self = Int
export const dyn: Int = 0
export context crate: Int
export fn override() -> Int = 0
export(package) const mod: Int = 0
export theme type {}
export struct Wrap<Self, T> { item: Self; other: T }
extern readonly secret super: String = "outside"
action do(match: Int)
"#;
    let diagnostics = naming("naming.fret", source);
    assert_eq!(
        subjects(source, &diagnostics, "rust_keyword_collision"),
        [
            "Self", "async", "await", "type", "gen", "Self", "type", "match", "Self", "ref",
            "move", "Self", "dyn", "crate", "override", "mod", "type", "Self", "super", "do",
            "match"
        ]
    );
    for item in diagnostics {
        assert!(item.message.contains("Rust 2024 keyword"));
    }
}

#[test]
fn rust_keyword_set_includes_strict_and_reserved_keywords() {
    let keywords = "as async await break const continue crate dyn else enum extern false fn for gen if impl in let loop match mod move mut pub ref return self Self static struct super trait true type unsafe use where while abstract become box do final macro override priv try typeof unsized virtual yield";
    let fields = keywords
        .split_whitespace()
        .filter(|word| *word != "Self")
        .map(|word| format!("{word}: Int;"))
        .collect::<Vec<_>>()
        .join(" ");
    let source = format!("@fret(1)\nexport struct Self {{ {fields} }}\n");
    let mut actual = subjects(
        &source,
        &naming("naming.fret", &source),
        "rust_keyword_collision",
    );
    actual.sort_unstable();
    let mut expected: Vec<_> = keywords.split_whitespace().collect();
    expected.sort_unstable();
    assert_eq!(actual, expected);
}

#[test]
fn legacy_registry_sites_warn_under_package_uris() {
    let source = r#"@fret(1)
export template AssetGrid { param virtual: Bool = false; param gen: Int = 0 }
export template Other { param virtual: Bool = false }
"#;
    assert_eq!(
        subjects(
            source,
            &naming("@fret-ui/studio/components/asset_grid.fret", source),
            "rust_keyword_collision",
        ),
        ["virtual", "gen", "virtual"],
    );
    assert_eq!(naming("asset_grid.fret", source).len(), 3);

    let source = r#"@fret(1)
template Inspector {
    text_input {
        placeholder: match (text) { Same(value) => "" }
        value: match (text) { Same(value) => "" }
    }
}
"#;
    let diagnostics = naming(
        "@fret-ui/studio/components/workbench_inspector.fret",
        source,
    );
    assert_eq!(
        subjects(source, &diagnostics, "unused_binding"),
        ["value", "value"]
    );
    assert_eq!(naming("workbench_inspector.fret", source).len(), 2);
}

#[test]
fn rust_keywords_in_types_reachable_from_exports_and_host_signatures_warn_once() {
    let source = r#"@fret(1)
export struct Public { detail: List<Detail> }
export enum Direction { Self, Other }
type Detail = Private
struct Private { type: Int; next: Nested? }
struct Nested { ref: Int; prev: Private? }
enum HostInput { Send(try: Int), self }
struct HostOutput { crate: Int }
struct Unreachable { match: Int }
action choose(Direction)
action send(HostInput)
action repeat(Detail)
extern readonly value: HostOutput = "host.value"
"#;
    let diagnostics = naming("naming.fret", source);
    assert_eq!(
        subjects(source, &diagnostics, "rust_keyword_collision"),
        ["Self", "type", "ref", "try", "self", "crate"]
    );
    for diagnostic in [&diagnostics[0], &diagnostics[4]] {
        assert!(diagnostic.message.contains("`Self`"));
        assert!(diagnostic.message.contains("different name"));
    }
}

#[test]
fn private_names_contextual_rust_words_and_internal_template_members_are_quiet() {
    let source = r#"@fret(1)
template Self {
    param gen: Int
    event await()
    out async: Int = gen
}
struct Private { type: String }
enum Choice { Ready(type: String), gen }
type Self = String
const ref: Int = 0
context mod: String
fn dyn() -> Int = 0
export struct Data { union: Int; macro_rules: Int; raw: Bool; safe: Bool; value: String }
export template Public { state gen: Int = 0; computed async: Int = gen; box }
"#;
    assert!(naming("naming.fret", source).is_empty());
}

#[test]
fn unused_binding_reports_all_local_declaration_kinds() {
    let source = r#"@fret(1)
fn example(unused_param: Int) -> Int {
    let unused_pure = 0
    1
}
template Main {
    let unused_let = 0
    for unused_item, unused_index in ([]) key (0) { box }
    box {
        on press(unused_positional) => emit signal()
        on release(src: unused_target, unused_shorthand) => {
            let unused_handler_let = 0
            match (event) { Wrapped(unused_handler_arm) => emit signal() }
        }
        match (subject) { unused_node_arm => { box } }
        text(match (subject) { Wrapped(unused_value_arm) => "text" })
    }
}
"#;
    let diagnostics = naming("naming.fret", source);
    let names = subjects(source, &diagnostics, "unused_binding");
    assert_eq!(
        names,
        [
            "unused_param",
            "unused_pure",
            "unused_let",
            "unused_item",
            "unused_index",
            "unused_positional",
            "unused_target",
            "unused_shorthand",
            "unused_handler_let",
            "unused_handler_arm",
            "unused_node_arm",
            "unused_value_arm",
        ]
    );
    for (item, name) in diagnostics.iter().zip(names) {
        let suggested = if matches!(name, "unused_positional" | "unused_shorthand") {
            format!("`{name}: _{name}`")
        } else {
            format!("`_{name}`")
        };
        assert!(item.message.contains(&suggested), "{item}");
        assert!(item.message.contains("discard with `_`"));
        if name == "unused_positional" {
            assert!(item.edits.is_empty());
        } else if name == "unused_shorthand" {
            assert_eq!(
                item.edits[0].replacement,
                "unused_shorthand: _unused_shorthand"
            );
        }
    }
}

#[test]
fn discard_and_underscore_prefix_quiet_all_binding_forms() {
    let source = r#"@fret(1)
fn example(_: Int, _param: Int) -> Int {
    let _ = 0
    let _local = 1
    2
}
template Main {
    for _item, _index in ([]) key (0) { box }
    for _, _ in ([]) key (0) { box }
    box {
        on press(_) => emit signal()
        on release(first: _, second: _second) => {
            match (event) {
                Wrapped(_) => emit signal()
                Other(_unused) => emit signal()
                _ => emit signal()
            }
        }
        match (subject) { _whole => { box } }
        text(match (subject) { Wrapped(_value) => "text", _ => "other" })
    }
}
"#;
    assert!(naming("naming.fret", source).is_empty());
}

#[test]
fn value_reads_in_expressions_directives_and_handlers_mark_bindings_used() {
    let source = r#"@fret(1)
fn show(fn_param: Int) -> String = f"{fn_param}"
template Card { forward root: Props<Layout>; box ...root }
template Main {
    let formatted = "name"
    let record = "value"
    let widened = 12px
    let condition = true
    let fact_value = true
    let duration = 1ms
    let restart = 1
    let focus_request = 1
    let set_value = 1
    let emit_value = 2
    let route = local_route(selection)
    let opt = 1
    let items = [{ id: 1 }]
    slot item(opt)
    for item, index in (items) key (item.id) { text(f"{index}") }
    for row in (items) key (0) { box { on press => set row.value = 1 } }
    Card { root { width: widened } }
    box @class(active, condition) @fact(visible, fact_value) @animation(frames: pulse, track: "main", duration: duration, curve: "linear", restart: restart) {
        @focus { request: focus_request }
        on change(src: selected) => {
            set state_value = set_value + selected
            emit (route)(value: emit_value)
        }
        text(f"{formatted}: {len({ record })}")
    }
}
"#;
    assert!(naming("naming.fret", source).is_empty());
}

#[test]
fn only_value_positions_count_as_reads() {
    let source = r#"@fret(1)
action action_name(Int)
template Main {
    let field = 0
    let action_name = 0
    let duration = 0
    let len = 0
    let catalog = 0
    let handle = 0
    let label = 0
    box &handle @class(label, true) @animation(frames: duration, track: "main", duration: 1ms, curve: "linear") {
        field: ({ field: 1 }).field
        text(f"field {len([1])} {catalog::field} {&handle.field} {$(label)}")
        on press(field: _) => emit action_name(field: 1)
    }
}
"#;
    let diagnostics = naming("naming.fret", source);
    assert_eq!(
        subjects(source, &diagnostics, "unused_binding"),
        [
            "field",
            "action_name",
            "duration",
            "len",
            "catalog",
            "handle",
            "label"
        ]
    );
}

#[test]
fn emit_uses_lexical_action_values_with_static_action_precedence() {
    let source = r#"@fret(1)
action run()
template Main {
    param route: Action
    let go = route
    let paren = route
    let run = route
    event run()
    box {
        on first => emit go()
        on second => emit (paren)()
        on third => emit run()
        on fourth => emit self::run()
        on fifth => {
            let run = route
            emit (run)()
        }
    }
}
"#;
    let diagnostics = naming("naming.fret", source);
    assert_eq!(subjects(source, &diagnostics, "unused_binding"), ["run"]);
    assert_eq!(
        diagnostics[0].span.start,
        source.find("run = route").unwrap()
    );
}

#[test]
fn input_prompt_action_and_seat_are_static_and_alt_is_a_value() {
    let source = r#"@fret(1)
action go()
fn prompt(go: Int, hud: Int, label: String) -> String = input_prompt(go, seat: hud, alt: label)
"#;
    let diagnostics = naming("naming.fret", source);
    assert_eq!(
        subjects(source, &diagnostics, "unused_binding"),
        ["go", "hud"]
    );
}

#[test]
fn nested_scopes_shadow_only_for_their_lexical_lifetime() {
    let source = r#"@fret(1)
fn nested(param: Int) -> Int {
    let param = param + 1
    let old = 1
    let old = 2
    param + old
}
template Main {
    let item = [{ id: 1 }]
    let index = 1
    let payload = 1
    let branch = 1
    for item, index in (item) key (item.id) { text(f"{index}") }
    box {
        on change(payload) => emit signal(payload)
        if (true) {
            let branch = 2
            text(f"{branch}")
        } else { text(f"{branch}") }
    }
}
"#;
    let diagnostics = naming("naming.fret", source);
    assert_eq!(
        subjects(source, &diagnostics, "unused_binding"),
        ["old", "index", "payload"]
    );
    assert_eq!(diagnostics[0].span.start, source.find("old = 1").unwrap());
    assert_eq!(diagnostics[1].span.start, source.find("index = 1").unwrap());
    assert_eq!(
        diagnostics[2].span.start,
        source.find("payload = 1").unwrap()
    );
}

#[test]
fn match_bindings_follow_tuple_nested_named_and_alternative_patterns() {
    let source = r#"@fret(1)
fn display(subject: Reply, flag: Bool) -> Int = match (subject, flag) {
    (Ready(data: Nested(used), extra: skipped, ...), false) |
    (Failed(data: Nested(used), extra: skipped, ...), true) => used,
    _ => 0,
}
template Main {
    let payload = 1
    match (subject) {
        Wrapped(payload) => { text(f"{payload}") }
        Other(dead) => { text("other arm") }
        Fallback => { text(f"{dead}") }
    }
}
"#;
    let diagnostics = naming("naming.fret", source);
    assert_eq!(
        subjects(source, &diagnostics, "unused_binding"),
        ["skipped", "payload", "dead"]
    );
    assert_eq!(
        diagnostics[1].span.start,
        source.find("payload = 1").unwrap()
    );
}

#[test]
fn legacy_lowercase_enum_cases_remain_nominal_in_existing_sources() {
    let library = DocumentIndex::new("library.fret", "@fret(1)\nexport enum Tone { quiet, loud }");
    let source = r#"@fret(1)
import "library.fret"
enum Local { idle }
fn unrelated(value: Int) -> Int = match (value) { quiet => 0 }
template Main {
    param tone: Tone
    param phase: Local
    text(match (tone) { quiet => "quiet", loud => "loud" })
    match (phase) { idle => { box } }
}
"#;
    let index = DocumentIndex::new("naming.fret", source);
    let docs = [
        Projection {
            index: &index,
            imports: [("library.fret".into(), "library.fret".into())].into(),
        },
        Projection {
            index: &library,
            imports: Default::default(),
        },
    ];
    assert_eq!(
        subjects(source, &check(&docs[0], &docs), "unused_binding"),
        ["quiet"],
    );
}

#[test]
fn legacy_cases_resolve_against_each_scrutinee_and_local_type() {
    let source = r#"@fret(1)
enum Mode { idle }
enum T { paused }
type Alias = Mode
type Forward<T> = T
fn alias(value: Alias) -> Int = match (value) { idle => 0 }
fn generic(value: Forward<Alias>) -> Int = match (value) { idle => 0 }
fn generic_shadow<T>(value: Forward<T>) -> Int = match (value) { paused => 0 }
fn combined(mode: Mode, count: Int) -> Int = match (mode, count) { (idle, idle) => 1 }
fn unknown(n: Int) -> Int = match (n + 1) { idle => 0 }
fn inferred() -> Int {
    let count = 0
    match (count) { idle => 0 }
}
"#;
    let diagnostics = naming("naming.fret", source);
    assert_eq!(
        subjects(source, &diagnostics, "unused_binding"),
        ["paused", "idle", "idle", "idle"]
    );
    assert_eq!(diagnostics[0].span.start, source.find("paused =>").unwrap());
    assert_eq!(diagnostics[1].span.start, source.find("idle)").unwrap());
    assert_eq!(
        diagnostics[2].span.start,
        source.find("{ idle => 0 }\nfn inferred").unwrap() + 2
    );
    assert_eq!(diagnostics[3].span.start, source.rfind("idle =>").unwrap());
}

#[test]
fn legacy_cases_use_the_types_of_record_fields_and_loop_items() {
    let source = r#"@fret(1)
enum Mode { idle }
type Alias = Mode
struct Row { id: RowKey; mode: Alias }
type Rows<T> = List<T>
fn select(row: Row) -> Int = match (row.mode) { idle => 0 }
template Main {
    param rows: Rows<Row>
    for row in (rows) key (row.id) {
        match (row.mode) { idle => { box } }
    }
}
"#;
    assert!(naming("naming.fret", source).is_empty());
}

#[test]
fn named_pattern_shorthand_suggests_preserving_the_field_name() {
    let source = r#"@fret(1)
enum Message { Drop(src: Int, dst: Int), Move(Int) }
fn shorthand(value: Message) -> Int = match (value) { Drop(src, dst) => dst }
fn explicit(value: Message) -> Int = match (value) { Drop(src: source, dst) => dst }
fn positional(value: Message) -> Int = match (value) { Move(index) => 0 }
"#;
    let diagnostics = naming("naming.fret", source);
    assert_eq!(
        subjects(source, &diagnostics, "unused_binding"),
        ["src", "source", "index"]
    );
    for (warning, hint) in diagnostics
        .iter()
        .zip(["`src: _`", "`_source`", "`_index`"])
    {
        assert!(warning.message.contains(hint), "{warning}");
    }
}

#[test]
fn slot_exports_read_values_and_explicit_slot_imports_shadow_outer_bindings() {
    let source = r#"@fret(1)
template Callee {
    let opt = "value"
    slot item(opt)
}

template Caller {
    let opt = "outer"
    let alias = "outer alias"
    Callee { slot item(opt) { text(opt) } }
    Callee { slot item(opt: alias) { text(alias) } }
}
"#;
    let diagnostics = naming("naming.fret", source);
    assert_eq!(
        subjects(source, &diagnostics, "unused_binding"),
        ["opt", "alias"]
    );
    assert_eq!(
        diagnostics[0].span.start,
        source.find("opt = \"outer\"").unwrap()
    );
}

#[test]
fn slot_projections_inherit_all_exports_and_call_site_members_keep_caller_scope() {
    let source = r#"@fret(1)
action signal(Int)
template Callee {
    param width: Length
    event changed()
    col {
        slot row(item: 1, other: 2)
        slot default(default_value: 3, width: 4, style_value: 5, event_value: 6)
    }
}
template Caller {
    let item = 0
    let other = 0
    let alias = 0
    let default_value = 0
    let width = 1px
    let style_value = 1px
    let event_value = 0
    Callee { slot row { text(f"{item} {other}") } }
    Callee { slot row(item: alias) { text(f"{alias} {other}") } }
    Callee {
        text(f"{default_value} {width} {style_value} {event_value}")
        on changed => emit signal(event_value)
        style { width: style_value }
        root { width: width }
    }
}
"#;
    let diagnostics = naming("naming.fret", source);
    assert_eq!(
        subjects(source, &diagnostics, "unused_binding"),
        ["item", "other", "alias", "default_value"]
    );
}

#[test]
fn selective_imports_and_barrel_reexports_resolve_slot_aliases() {
    let cards = DocumentIndex::new(
        "cards.fret",
        "@fret(1)\nexport template Card { slot row(item: 0) }",
    );
    let barrel = DocumentIndex::new(
        "barrel.fret",
        "@fret(1)\nexport import { Card as Panel } from \"cards.fret\"",
    );
    for (import, tag) in [
        ("import { Card as Panel } from \"cards.fret\"", "Panel"),
        ("import { Panel as View } from \"barrel.fret\"", "View"),
        ("import \"barrel.fret\" as ui", "ui::Panel"),
    ] {
        let source = format!(
            "@fret(1)\n{import}\ntemplate Main {{\n    let item = 1\n    {tag} {{ slot row(item) {{ text(f\"{{item}}\") }} }}\n}}\n"
        );
        let index = DocumentIndex::new("entry.fret", &source);
        let entry = Projection {
            index: &index,
            imports: [
                ("cards.fret".into(), cards.uri().into()),
                ("barrel.fret".into(), barrel.uri().into()),
            ]
            .into(),
        };
        let documents = [
            Projection {
                index: &cards,
                imports: Default::default(),
            },
            Projection {
                index: &barrel,
                imports: [("cards.fret".into(), cards.uri().into())].into(),
            },
        ];
        assert_eq!(
            subjects(&source, &check(&entry, &documents), "unused_binding"),
            ["item"],
            "{import}"
        );
    }
}

#[test]
fn diagnostic_entry_points_share_named_warnings_and_check_filenames_on_invalid_syntax() {
    let catalog = standard_descriptor_catalog();
    let scope = TagScope::default();
    for (source, expected) in [
        (
            "@fret(1)\nexport struct UIButton { type: Int }\nfn identity(item: Int) -> Int = 0\n",
            vec![
                "non_snake_module_filename",
                "non_standard_acronym",
                "rust_keyword_collision",
                "unused_binding",
            ],
        ),
        (
            "@fret(1)\nexport struct UIButton { type: Int }\nfn identity(item: Int) -> Int =\n",
            vec!["non_snake_module_filename"],
        ),
    ] {
        let index = DocumentIndex::new("MyModule.fret", source);
        let projection = Projection {
            index: &index,
            imports: Default::default(),
        };
        let diagnostics = source_diagnostics(&index, &catalog, &scope);
        assert_eq!(
            diagnostics,
            projection_diagnostics(&projection, &[], &catalog, &scope)
        );
        assert_eq!(
            diagnostics
                .iter()
                .filter(|item| item.severity == Severity::Warning)
                .map(|item| item.code.as_str())
                .collect::<Vec<_>>(),
            expected
        );
        assert_eq!(
            diagnostics
                .iter()
                .any(|item| item.severity == Severity::Error),
            !index.parse().is_ok()
        );
    }
}
