use fret_core::{NodeKind, UiTree, layout::Length};
use fret_data::asset::{
    AssetBytes, AssetUri, LoadOutcome, MemoryAssetProvider, PackageRoots, load_blueprint,
};
use fret_data::{BlueprintError, DataStore, UiBlueprint};

fn load(entry: &str, files: &[(&str, &str)]) -> Result<UiBlueprint, BlueprintError> {
    let mut packages = PackageRoots::new();
    packages.insert("@example/inside").unwrap();
    packages.insert("@example/outside").unwrap();
    let mut provider = MemoryAssetProvider::new(packages);
    for &(path, text) in files {
        provider
            .insert(path, AssetBytes::Shared(text.as_bytes().into()))
            .unwrap();
    }
    let LoadOutcome::Ready(source) = load_blueprint(&mut provider, &AssetUri::new(entry).unwrap())?
    else {
        panic!("all sources are in memory");
    };
    Ok(source)
}

const SURFACE: &str = r#"@fret(1)
export(package) theme dark { export style (.panel) { opacity: 0.25 } }
export(package) keyframes fade { to { opacity: 0.5 } }
export template Panel { box { key: "panel"; class: "panel" } }
export template Spare { box; }
template Internal { box; }
@tokens { export glow: Number = 0.8 }
export style (.public-skin) { opacity: $(glow) }
"#;

#[test]
fn package_names_link_through_a_selective_barrel() {
    let entry = r#"@fret(1)
import { Panel as Card, night, appear } from "index.fret"
template Main {
    Card @theme(apply: night);
    box @animation(track: "entry", frames: appear, duration: 100ms, curve: "linear");
    box { key: "public_skin"; class: "public-skin" }
}
"#;
    let barrel = r#"@fret(1)
export import { Panel } from "surface.fret"
export(package) import { dark as night, fade as appear } from "surface.fret"
"#;
    let source = load(
        "@example/inside/main.fret",
        &[
            ("@example/inside/main.fret", entry),
            ("@example/inside/index.fret", barrel),
            ("@example/inside/surface.fret", SURFACE),
        ],
    )
    .unwrap();
    let program = source.compile(&[]).unwrap();
    assert!(program.is_entry_template("Card"));
    assert!(!program.is_entry_template("Panel"));
    assert!(!program.is_entry_template("Spare"));
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mounted = program
        .mount(&mut tree, &mut store, "Main", Default::default())
        .unwrap();
    for (key, opacity) in [("panel", 0.25), ("public_skin", 0.8)] {
        let node = tree.find_by_key(mounted.root(), key).unwrap();
        assert_eq!(tree.style(node).unwrap().opacity, opacity);
    }
    program
        .mount(&mut tree, &mut store, "Card", Default::default())
        .unwrap();
}

#[test]
fn qualified_theme_names_apply_in_list_order() {
    let entry = r#"@fret(1)
import "surface.fret" as accent
theme base { style (.panel) { opacity: 0.6 } }
template Main { box @theme(apply: [base, accent::dark]) { class: "panel" } }
"#;
    let program = load(
        "@example/inside/main.fret",
        &[
            ("@example/inside/main.fret", entry),
            ("@example/inside/surface.fret", SURFACE),
        ],
    )
    .unwrap()
    .compile(&[])
    .unwrap();
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mount = program
        .mount(&mut tree, &mut store, "Main", Default::default())
        .unwrap();
    let panel = tree.children(mount.root())[0];
    assert_eq!(tree.style(panel).unwrap().opacity, 0.25);
}

#[test]
fn selective_import_diagnostics_point_to_the_requested_name() {
    for (entry_uri, import, name, message) in [
        (
            "@example/inside/main.fret",
            "import { Missing as Card } from \"surface.fret\"",
            "Missing",
            "unknown",
        ),
        (
            "@example/inside/main.fret",
            "import { Internal } from \"surface.fret\"",
            "Internal",
            "private",
        ),
        (
            "@example/outside/main.fret",
            "import { dark } from \"@example/inside/surface.fret\"",
            "dark",
            "package",
        ),
        (
            "@example/inside/main.fret",
            "export import { fade } from \"surface.fret\"",
            "fade",
            "package",
        ),
    ] {
        let text = format!("@fret(1)\n{import}\n");
        let error = load(
            entry_uri,
            &[
                (entry_uri, &text),
                ("@example/inside/surface.fret", SURFACE),
            ],
        )
        .unwrap_err();
        assert!(error.message.contains(message), "{error}");
        assert_eq!(
            &text[error.span.start..error.span.start + error.span.len],
            name
        );
    }
}

#[test]
fn a_dependent_sheet_outranks_its_dependency_in_both_import_orders() {
    let base = "@fret(1)\nexport style (.panel) { width: 10px }\n";
    let pro = "@fret(1)\nimport \"base.fret\" as inner\nexport style (.panel) { width: 20px }\n";
    for imports in [
        "import \"base.fret\" as base\nimport \"pro.fret\"",
        "import \"pro.fret\"\nimport \"base.fret\" as base",
    ] {
        let root = format!("@fret(1)\n{imports}\ntemplate Main {{ box {{ class: \"panel\" }} }}");
        let program = load(
            "main.fret",
            &[("main.fret", &root), ("base.fret", base), ("pro.fret", pro)],
        )
        .unwrap()
        .compile(&[])
        .unwrap();
        let mut tree = UiTree::new();
        let mut store = DataStore::new();
        let mounted = program
            .mount(&mut tree, &mut store, "Main", Default::default())
            .unwrap();
        let panel = tree.children(mounted.root())[0];
        assert_eq!(tree.style(panel).unwrap().width, Length::Px(20.0));
    }
}

#[test]
fn unrelated_sheets_keep_their_own_tokens_in_both_import_orders() {
    let a = "@fret(1)\n@tokens { shade: 0.25 }\nexport style (.foo) { opacity: $(shade) }";
    let b = "@fret(1)\n@tokens { shade: 0.75 }\nexport style (.bar) { opacity: $(shade) }";
    for imports in [
        "import \"a.fret\"\nimport \"b.fret\"",
        "import \"b.fret\"\nimport \"a.fret\"",
    ] {
        let root = format!(
            "@fret(1)\n{imports}\ntemplate Main {{ box {{ class: \"foo\" }}; box {{ class: \"bar\" }} }}"
        );
        let program = load(
            "main.fret",
            &[("main.fret", &root), ("a.fret", a), ("b.fret", b)],
        )
        .unwrap()
        .compile(&[])
        .unwrap();
        let mut tree = UiTree::new();
        let mut store = DataStore::new();
        let mount = program
            .mount(&mut tree, &mut store, "Main", Default::default())
            .unwrap();
        let actual: Vec<_> = tree
            .children(mount.root())
            .iter()
            .map(|&node| tree.style(node).unwrap().opacity)
            .collect();
        assert_eq!(actual, [0.25, 0.75]);
    }
}

#[test]
fn incomparable_selectors_can_conflict_through_a_logical_edge() {
    let a = "@fret(1)\nexport style (.foo) { padding-inline-start: 2px }\n";
    for (physical, direction) in [("padding-left", "LTR"), ("padding-right", "RTL")] {
        let b = format!("@fret(1)\nexport style (.bar) {{ {physical}: 4px }}");
        let root = "@fret(1)\nimport \"a.fret\"\nimport \"b.fret\"\ntemplate Main { box { class: \"foo bar\" } }";
        let error = load(
            "main.fret",
            &[("main.fret", root), ("a.fret", a), ("b.fret", &b)],
        )
        .and_then(|source| source.compile(&[]))
        .unwrap_err();
        for expected in [
            "cascade ambiguity",
            "a.fret",
            "b.fret",
            ".foo",
            ".bar",
            physical,
            direction,
        ] {
            assert!(error.message.contains(expected), "{expected}: {error}");
        }
    }
}

#[test]
fn selective_barrels_do_not_publish_companion_tokens() {
    let barrel = "@fret(1)\nexport import { Panel } from \"surface.fret\"\n";
    for (import, token) in [
        ("import \"index.fret\"", "glow"),
        ("import \"index.fret\" as ui", "ui::glow"),
    ] {
        let entry =
            format!("@fret(1)\n{import}\ntemplate Main {{ box {{ opacity: $({token}) }} }}");
        let error = load(
            "main.fret",
            &[
                ("main.fret", &entry),
                ("index.fret", barrel),
                ("surface.fret", SURFACE),
            ],
        )
        .and_then(|source| source.compile(&[]))
        .unwrap_err();
        assert!(
            error.message.contains(&format!("`${token}` is outside")),
            "{error}"
        );
    }
}

#[test]
fn package_barrels_cap_public_symbols_and_sheets() {
    let barrel = "@fret(1)\nexport(package) import \"@example/outside/skin.fret\"\n";
    let skin = "@fret(1)\nexport template Panel { box; }\nexport style (.panel) { opacity: 0.4 }\n";
    for (uri, import, expected) in [
        (
            "@example/inside/test.fret",
            "import { Panel } from \"index.fret\"",
            Some(0.4),
        ),
        (
            "@example/outside/test.fret",
            "import \"@example/inside/index.fret\"",
            Some(1.0),
        ),
        (
            "@example/outside/test.fret",
            "import { Panel } from \"@example/inside/index.fret\"",
            None,
        ),
    ] {
        let entry = format!("@fret(1)\n{import}\ntemplate Main {{ box {{ class: \"panel\" }} }}");
        let source = load(
            uri,
            &[
                (uri, &entry),
                ("@example/inside/index.fret", barrel),
                ("@example/outside/skin.fret", skin),
            ],
        );
        let Some(expected) = expected else {
            assert!(
                source
                    .unwrap_err()
                    .message
                    .contains("restricted to its package")
            );
            continue;
        };
        let program = source.unwrap().compile(&[]).unwrap();
        assert_eq!(program.is_entry_template("Panel"), expected == 0.4);
        let mut tree = UiTree::new();
        let mut store = DataStore::new();
        let mount = program
            .mount(&mut tree, &mut store, "Main", Default::default())
            .unwrap();
        let node = tree.children(mount.root())[0];
        assert_eq!(tree.style(node).unwrap().opacity, expected);
    }
}

#[test]
fn selective_type_and_value_aliases_keep_their_definition_scope() {
    let source = load("@example/inside/main.fret", &[
        ("@example/inside/main.fret", r#"@fret(1)
import { Duty as Status, Mode, Item, default_width as inset, twice as scaled } from "definitions.fret"
template Main {
    let _duty: Status = Status::Ready
    let _mode: Mode = "compact"
    let item: Item = { size: 1 }
    text(f"{scaled(inset + item.size)}") { key: "target" }
}
"#),
        ("@example/inside/definitions.fret", r#"@fret(1)
export(package) enum Duty { Ready, Busy }
export(package) type Mode = "compact" | "roomy"
export(package) struct Item { size: Int }
export(package) const default_width: Int = 7
export(package) fn twice(x: Int) -> Int = x * 2
"#),
    ]).unwrap();
    let program = source.compile(&[]).unwrap();
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mount = program
        .mount(&mut tree, &mut store, "Main", Default::default())
        .unwrap();
    let node = tree.find_by_key(mount.root(), "target").unwrap();
    assert_eq!(tree.kind(node), Some(&NodeKind::Text("16".into())));
}

#[test]
fn package_exported_context_works_with_selective_alias_and_blocks_external_packages() {
    let same_package = load(
        "@example/inside/main.fret",
        &[
            (
                "@example/inside/main.fret",
                r#"@fret(1)
import { tone as palette } from "ctx.fret"
template Child {
    consume palette as label
    text(label) { key: "out" }
}
template Main {
    provide palette: "ember"
    Child()
}
"#,
            ),
            (
                "@example/inside/ctx.fret",
                r#"@fret(1)
export(package) context tone: String = "fallback"
"#,
            ),
        ],
    )
    .unwrap();
    let program = same_package.compile(&[]).unwrap();
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mount = program
        .mount(&mut tree, &mut store, "Main", Default::default())
        .unwrap();
    let node = tree.find_by_key(mount.root(), "out").unwrap();
    assert_eq!(tree.kind(node), Some(&NodeKind::Text("ember".into())));

    let cross_package = load(
        "@other/app/main.fret",
        &[
            (
                "@other/app/main.fret",
                r#"@fret(1)
import { tone } from "@example/inside/ctx.fret"
template Main {
    consume tone as label
    text(label) { key: "out" }
}
"#,
            ),
            (
                "@example/inside/ctx.fret",
                r#"@fret(1)
export(package) context tone: String = "fallback"
"#,
            ),
        ],
    );
    let err = cross_package
        .and_then(|source| source.compile(&[]).map(|_| ()))
        .expect_err("external package must not import export(package) context");
    assert!(
        err.to_string().contains("package")
            || err.to_string().contains("export")
            || err.to_string().contains("unknown")
            || err.to_string().contains("private"),
        "unexpected error: {err}"
    );
}

#[test]
fn static_class_sets_preserve_exclusive_choices() {
    let a = "@fret(1)\nexport style (.foo) { width: 2px }\n";
    let b = "@fret(1)\nexport style (.bar) { width: 4px }\n";
    for (input, node, conflict) in [
        (
            "extern choice: \"foo\" | \"bar\"",
            "box { class: choice }",
            false,
        ),
        (
            "extern toggle: Bool",
            "box @class(foo, toggle) @class(bar, !toggle);",
            false,
        ),
        (
            "extern mode: String",
            "box @class(foo, mode == \"a\") @class(bar, mode == \"b\");",
            false,
        ),
        (
            "extern toggle: Bool",
            "box @class(foo, toggle) @class(bar, toggle);",
            true,
        ),
        (
            "extern toggle: Bool",
            "box { class: f\"foo {toggle ? \"bar\" : \"\"}\" }",
            true,
        ),
        (
            "extern toggle: Bool",
            "match (toggle) { true => { box @class(bar, !toggle) { class: \"foo\" } }; false => { box; } }",
            false,
        ),
        (
            "extern toggle: Bool",
            "match (toggle) { true => { box @class(bar, toggle) { class: \"foo\" } }; false => { box; } }",
            true,
        ),
        (
            "",
            "for item in ([\"foo\", \"bar\"]) key (item.self) { box { class: item } }",
            false,
        ),
    ] {
        let root = format!(
            "@fret(1)\nimport \"a.fret\"\nimport \"b.fret\"\n{input}\ntemplate Main {{ {node} }}"
        );
        let result = load(
            "main.fret",
            &[("main.fret", &root), ("a.fret", a), ("b.fret", b)],
        )
        .and_then(|source| source.compile(&[]));
        if conflict {
            assert!(result.unwrap_err().message.contains("cascade ambiguity"));
        } else {
            result.unwrap();
        }
    }
    let source = "@fret(1)\nextern classes: String\ntemplate Main { box { class: classes } }";
    let error = fret_data::parse_blueprint(source)
        .unwrap()
        .compile(&[])
        .unwrap_err();
    assert!(error.message.contains("@class(key, bool_expr)"));
    assert_eq!(
        &source[error.span.start..error.span.start + error.span.len],
        "classes"
    );
}

#[test]
fn style_matching_uses_forwarded_class_part_and_pseudo_domains() {
    let surface = r#"@fret(1)
export template Badge {
    param class: String = ""
    box export @part(face) { class: "face" }
}
"#;
    let first = "@fret(1)\nexport import \"surface.fret\"\nexport style (Badge::part(face).face:hover) { opacity: 0.3 }\n";
    for (second_selector, expected) in [
        ("Badge::part(face).caller:not(:hover)", false),
        ("Badge::part(face).caller:hover", true),
    ] {
        let second = format!(
            "@fret(1)\nimport \"surface.fret\"\nexport style ({second_selector}) {{ opacity: 0.6 }}\n"
        );
        let root = "@fret(1)\nimport \"first.fret\"\nimport \"second.fret\"\ntemplate Main { Badge(class: \"caller\"); }";
        let result = load(
            "main.fret",
            &[
                ("main.fret", root),
                ("first.fret", first),
                ("second.fret", &second),
                ("surface.fret", surface),
            ],
        )
        .and_then(|source| source.compile(&[]));
        if expected {
            assert!(result.unwrap_err().message.contains("cascade ambiguity"));
        } else {
            result.unwrap();
        }
    }
}

#[test]
fn runtime_selector_attributes_participate_in_co_matching() {
    let first = "@fret(1)\nexport style (.panel[data-state=\"open\"]) { opacity: 0.5 }";
    let root = "@fret(1)\nimport \"first.fret\"\nimport \"second.fret\"\ntemplate Main { box { class: \"panel\" } }";
    for (predicate, conflict) in [
        ("[data-state=\"closed\"]", true),
        ("[data-state=\"open\"]", true),
        ("[data-highlight]", true),
        (":not([data-state=\"open\"])", false),
    ] {
        let second = format!("@fret(1)\nexport style (.panel{predicate}) {{ opacity: 0.6 }}");
        let result = load(
            "main.fret",
            &[
                ("main.fret", root),
                ("first.fret", first),
                ("second.fret", &second),
            ],
        )
        .and_then(|source| source.compile(&[]));
        if conflict {
            assert!(result.unwrap_err().message.contains("cascade ambiguity"));
        } else {
            result.unwrap();
        }
    }

    let program = fret_data::parse_blueprint(
        r#"@fret(1)
style (.panel[data-state="open"]) { opacity: 0.5 }
style (.panel[data-state="closed"]) { width: 25px }
template Main { box { class: "panel" } }
"#,
    )
    .unwrap()
    .compile(&[])
    .unwrap();
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mut mounted = program
        .mount(&mut tree, &mut store, "Main", Default::default())
        .unwrap();
    let panel = tree.children(mounted.root())[0];
    let open = tree.intern_state_attr_channel("open owner");
    let closed = tree.intern_state_attr_channel("closed owner");
    assert!(tree.set_state_attr(panel, open, "data-state", Some("open")));
    assert!(tree.set_state_attr(panel, closed, "data-state", Some("closed")));
    mounted.flush(&mut tree, &mut store).unwrap();
    assert!(tree.state_attr_matches(panel, "data-state", Some("open")));
    assert!(tree.state_attr_matches(panel, "data-state", Some("closed")));
    let style = tree.style(panel).unwrap();
    assert_eq!(style.opacity, 0.5);
    assert_eq!(style.width, Length::Px(25.0));
}

fn competing_styles(
    body: &str,
    first: &str,
    second: &str,
) -> Result<std::sync::Arc<fret_data::patch::CompiledModule>, BlueprintError> {
    let entry = format!("@fret(1)\nimport \"a.fret\"\nimport \"b.fret\"\n{body}");
    let first = format!("@fret(1)\n{first}");
    let second = format!("@fret(1)\n{second}");
    load(
        "main.fret",
        &[
            ("main.fret", &entry),
            ("a.fret", &first),
            ("b.fret", &second),
        ],
    )?
    .compile(&[])
}

#[test]
fn a_root_class_parameter_uses_its_declared_domain() {
    for ty in ["String", "String?"] {
        let source = format!(
            "@fret(1)\ntemplate Main {{ param skin: {ty} = \"base\"; box {{ class: skin }} }}"
        );
        let error = fret_data::parse_blueprint(&source)
            .unwrap()
            .compile(&[])
            .unwrap_err();
        assert!(
            error.message.contains("`class:` requires a finite set"),
            "{error}"
        );
    }

    let definitions = r#"@fret(1)
export template Badge { param skin: String = "base"; box { class: skin } }
"#;
    for actual in ["", "skin: \"custom\""] {
        let entry = format!(
            "@fret(1)\nimport \"badge.fret\" as b\ntemplate Main {{ b::Wrapper({actual}); }}"
        );
        let wrapper = r#"@fret(1)
import "defs.fret"
export template Wrapper { param skin: "custom"? = null; Badge(skin: skin ?? "base"); }
"#;
        load(
            "main.fret",
            &[
                ("main.fret", &entry),
                ("badge.fret", wrapper),
                ("defs.fret", definitions),
            ],
        )
        .unwrap()
        .compile(&[])
        .unwrap();
    }
}

#[test]
fn physical_aliases_compete_on_the_concrete_node_tag() {
    let error = competing_styles(
        r#"template Main { text { class: "a b" } }"#,
        r#"export style (.a) { text: "A" }"#,
        r#"export style (.b) { value: "B" }"#,
    )
    .unwrap_err();
    assert!(error.message.contains("cascade ambiguity") && error.message.contains("`value`"));
}

#[test]
fn cue_exit_and_layout_effects_compete_for_their_own_slots() {
    let body = r#"template Main { box { class: "panel" } }"#;
    let click = r#"export style (.panel) { @cue(click, "sounds/click.ogg") }"#;
    for (first, second, slot) in [
        (
            click,
            r#"export style (.panel) { @cue(click, "sounds/other.ogg") }"#,
            "cue Click",
        ),
        (
            "export style (.panel) { layout-transition: 100ms }",
            "export style (.panel) { layout-transition: 200ms }",
            "layout-transition",
        ),
        (
            r#"keyframes a { to { opacity: 0.1 } }
export style (.panel) { @animation(track: "one", frames: a, phase: "exit", duration: 100ms, curve: "linear") }"#,
            r#"keyframes b { to { opacity: 0.2 } }
export style (.panel) { @animation(track: "two", frames: b, phase: "exit", duration: 200ms, curve: "linear") }"#,
            "exit",
        ),
    ] {
        let error = competing_styles(body, first, second).unwrap_err();
        assert!(
            error.message.contains("cascade ambiguity") && error.message.contains(slot),
            "{error}"
        );
    }
    competing_styles(
        body,
        click,
        r#"export style (.panel) { @cue(hover, "sounds/other.ogg") }"#,
    )
    .unwrap();
}

#[test]
fn transform_origin_winners_apply_per_axis_and_keep_their_bindings() {
    let base = r#"@fret(1)
extern losing: Number
export style (.panel) { origin-x: losing }
"#;
    let pro = r#"@fret(1)
import "base.fret"
extern pivot: "right bottom" | "left top"
export style (.panel) { transform-origin: pivot }
"#;
    let entry = r#"@fret(1)
import "pro.fret"
extern own_y: Number
template Main {
    box { key: "both"; class: "panel" }
    box { key: "one"; class: "panel"; origin-y: own_y }
}
"#;
    let program = load(
        "main.fret",
        &[("main.fret", entry), ("base.fret", base), ("pro.fret", pro)],
    )
    .unwrap()
    .compile(&[])
    .unwrap();
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let losing = store.key::<f64>("losing");
    let y = store.key::<f64>("own_y");
    let pivot = store.key::<smol_str::SmolStr>("pivot");
    assert!(store.set_typed(losing, 0.25));
    assert!(store.set_typed(y, 0.4));
    assert!(store.set_typed(pivot, "right bottom".into()));
    let mut mounted = program
        .mount(&mut tree, &mut store, "Main", Default::default())
        .unwrap();
    let both = tree.find_by_key(mounted.root(), "both").unwrap();
    let one = tree.find_by_key(mounted.root(), "one").unwrap();
    assert_eq!(tree.transform(both).unwrap().origin, [1.0, 1.0]);
    assert_eq!(tree.transform(one).unwrap().origin, [1.0, 0.4]);
    assert!(store.set_typed(losing, 0.75));
    assert!(store.set_typed(y, 0.6));
    assert!(store.set_typed(pivot, "left top".into()));
    mounted.flush(&mut tree, &mut store).unwrap();
    assert_eq!(tree.transform(both).unwrap().origin, [0.0, 0.0]);
    assert_eq!(tree.transform(one).unwrap().origin, [0.0, 0.6]);
}

#[test]
fn open_attribute_domain_includes_a_non_null_value() {
    let error = competing_styles(
        r#"extern title: String
template Main { box { class: "a b"; aria-label: title } }"#,
        r#"export style (.a:not([aria-label=null])) { opacity: 0.3 }"#,
        r#"export style (.b:not([aria-label=null])) { opacity: 0.7 }"#,
    )
    .unwrap_err();
    assert!(error.message.contains("cascade ambiguity"), "{error}");
}

#[test]
fn finite_class_survives_fretb_round_trip() {
    use fret_data::{SandboxPolicy, patch::CompiledIr, schema::EngineRegistryPins};

    let program = fret_data::parse_blueprint(
        r#"@fret(1)
extern flag: Bool
template Main { box { class: flag ? "a" : "b" } }
"#,
    )
    .unwrap()
    .compile(&[])
    .unwrap();
    let digest = "0".repeat(64);
    let manifest = program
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
    let bytes = program
        .compiled_ir()
        .unwrap()
        .0
        .to_fretb(&manifest, &[])
        .unwrap();
    let restored =
        CompiledIr::load_fretb(&bytes, &manifest, &[], &SandboxPolicy::trusted(), None).unwrap();
    for program in [program, restored] {
        let mut tree = UiTree::new();
        let mut store = DataStore::new();
        let flag = store.key::<bool>("flag");
        assert!(store.set_typed(flag, true));
        let mut mounted = program
            .mount(&mut tree, &mut store, "Main", Default::default())
            .unwrap();
        let node = tree.children(mounted.root())[0];
        assert_eq!(mounted.active_prop(&store, node, "class"), Some("a".into()));
        assert!(store.set_typed(flag, false));
        mounted.flush(&mut tree, &mut store).unwrap();
        assert_eq!(mounted.active_prop(&store, node, "class"), Some("b".into()));
    }
}

#[test]
fn open_comparisons_and_match_arms_exclude_impossible_class_pairs() {
    for body in [
        r#"extern n: Number
template Main { box @class(a, n < 0) @class(b, n >= 0); }"#,
        r#"extern mode: String
template Main {
    match (mode) {
        "on" => { box @class(b, mode != "on") { class: "a" } }
        _ => { box @class(b, mode == "on") { class: "a" } }
    }
}"#,
    ] {
        competing_styles(
            body,
            "export style (.a) { opacity: 0.3 }",
            "export style (.b) { opacity: 0.7 }",
        )
        .unwrap();
    }
}

#[test]
fn a_shared_extern_keeps_its_identity_across_template_calls() {
    for (condition, conflict) in [("!toggle", false), ("toggle", true)] {
        let body = format!(
            r#"extern toggle: Bool
template Badge {{
    param class: "" | "a" = ""
    box @class(b, {condition});
}}
template Main {{ Badge(class: toggle ? "a" : ""); }}
"#
        );
        let result = competing_styles(
            &body,
            "export style (.a) { opacity: 0.3 }",
            "export style (.b) { opacity: 0.7 }",
        );
        if conflict {
            assert!(result.unwrap_err().message.contains("cascade ambiguity"));
        } else {
            result.unwrap();
        }
    }
}

#[test]
fn finite_interpolation_uses_runtime_integer_precision() {
    for class in ["n1.00", "n2.00"] {
        let error = competing_styles(
            &format!(
                r#"extern toggle: Bool
template Main {{
    let label = f"n{{toggle ? 1 : 2:.2}}"
    box @class(formatted, label == "{class}") {{ class: "anchor" }}
}}"#
            ),
            "export style (.formatted) { opacity: 0.3 }",
            "export style (.anchor) { opacity: 0.7 }",
        )
        .unwrap_err();
        assert!(error.message.contains("cascade ambiguity"), "{error}");
    }
}

#[test]
fn class_accepts_a_match_with_finite_string_results() {
    let program = competing_styles(
        r#"extern mode: String
template Main { box { class: match (mode) { "on" => "a", _ => "b" } } }"#,
        "export style (.a) { opacity: 0.3 }",
        "export style (.b) { opacity: 0.7 }",
    )
    .unwrap();
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mode = store.key::<smol_str::SmolStr>("mode");
    assert!(store.set_typed(mode, "on".into()));
    let mut mounted = program
        .mount(&mut tree, &mut store, "Main", Default::default())
        .unwrap();
    let node = tree.children(mounted.root())[0];
    assert_eq!(tree.style(node).unwrap().opacity, 0.3);
    assert!(store.set_typed(mode, "other".into()));
    mounted.flush(&mut tree, &mut store).unwrap();
    assert_eq!(tree.style(node).unwrap().opacity, 0.7);
}

#[test]
fn authored_classes_are_checked_in_unreachable_branches() {
    let error = fret_data::parse_blueprint(
        r#"@fret(1)
extern classes: String
template Main { if (false) { box { class: classes } } }
"#,
    )
    .unwrap()
    .compile(&[])
    .unwrap_err();
    assert!(
        error.message.contains("`class:` requires a finite set"),
        "{error}"
    );
}

#[test]
fn a_large_class_condition_and_diamond_of_calls_link_without_enumeration() {
    use std::fmt::Write;

    let mut entry = String::from("@fret(1)\n");
    for index in 0..28 {
        writeln!(entry, "extern flag{index}: Bool").unwrap();
    }
    let condition = (0..28)
        .map(|index| format!("flag{index}"))
        .collect::<Vec<_>>()
        .join(" || ");
    writeln!(
        entry,
        "template Leaf {{ box {{ class: ({condition}) ? \"a\" : \"b\" }} }}"
    )
    .unwrap();
    let mut callee = "Leaf".to_owned();
    for index in 0..24 {
        let next = format!("Branch{index}");
        writeln!(entry, "template {next} {{ {callee}; {callee}; }}").unwrap();
        callee = next;
    }
    writeln!(entry, "template Main {{ {callee}; }}").unwrap();
    fret_data::parse_blueprint(&entry)
        .unwrap()
        .compile(&[])
        .unwrap();
}

#[test]
fn cascade_domain_enumeration_stops_at_a_diagnostic_budget() {
    use std::fmt::Write;

    let mut entry = String::new();
    for index in 0..23 {
        writeln!(entry, "extern flag{index}: Bool").unwrap();
    }
    let sum = (0..23)
        .map(|index| format!("(flag{index} ? 1 : 0)"))
        .collect::<Vec<_>>()
        .join(" + ");
    writeln!(
        entry,
        "template Main {{ if ({sum} > 0) {{ box {{ class: \"a b\" }} }} }}"
    )
    .unwrap();
    let error = competing_styles(
        &entry,
        "export style (.a) { opacity: 0.3 }",
        "export style (.b) { opacity: 0.7 }",
    )
    .unwrap_err();
    assert!(
        error
            .message
            .contains("cascade co-matching exceeds the link-time work limit"),
        "{error}"
    );
    assert!(error.span.len > 0);
}

#[test]
fn row_template_references_preserve_the_selected_declaration() {
    use fret_data::{
        ValueKind,
        patch::{
            CustomPropSpec, CustomTagSpec, MountPublication, MountedBlueprint,
            ResidentMountCandidate,
        },
    };

    struct Rows {
        node: fret_core::NodeId,
        resolved: Option<String>,
    }

    impl MountPublication for Rows {
        fn has_resident_mounts(&self, _: &MountedBlueprint, _: bool) -> bool {
            true
        }

        fn prepare_resident_mounts(
            &mut self,
            _: &mut UiTree,
            _: &mut DataStore,
            _: &MountedBlueprint,
            candidate: &ResidentMountCandidate<'_>,
        ) -> Result<smallvec::SmallVec<[fret_core::NodeId; 4]>, BlueprintError> {
            self.resolved = candidate
                .resolve_entry_template(self.node, "Row")
                .map(str::to_owned);
            Ok(smallvec::SmallVec::new())
        }
    }

    let entry = r#"@fret(1)
import { Row as ItemRow } from "rows.fret"
import { Row } from "other.fret"
import { View } from "view.fret"
template Main { View; }
"#;
    let view = r#"@fret(1)
import "rows.fret"
export template View { test_rows { key: "rows"; row-template: "Row" } }
"#;
    let rows = r#"@fret(1)
export template Row { box { key: "right-row" } }
"#;
    let unrelated = r#"@fret(1)
export template Row { box { key: "wrong-row" } }
"#;
    let tag = CustomTagSpec::new(
        "test_rows",
        &[CustomPropSpec {
            name: "row-template",
            kind: ValueKind::Str,
            required: true,
        }],
    )
    .with_template_ref_props(&["row-template"]);
    let program = load(
        "main.fret",
        &[
            ("main.fret", entry),
            ("view.fret", view),
            ("rows.fret", rows),
            ("other.fret", unrelated),
        ],
    )
    .unwrap()
    .compile(&[tag])
    .unwrap();
    let templates = program.manifest("Main").unwrap().templates;
    let rows = templates
        .iter()
        .filter(|entry| entry.name == "Row")
        .collect::<Vec<_>>();
    let [row] = rows.as_slice() else {
        panic!("expected exactly one reachable Row: {templates:?}")
    };
    assert_eq!(
        program
            .documents()
            .source_snapshot(row.span.file_id)
            .unwrap()
            .uri()
            .unwrap()
            .as_str(),
        "rows.fret"
    );

    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mut mounted = program
        .mount(&mut tree, &mut store, "Main", Default::default())
        .unwrap();
    let node = tree.find_by_key(mounted.root(), "rows").unwrap();
    let mut rows = Rows {
        node,
        resolved: None,
    };
    store
        .reload_mount_with(
            &mut tree,
            &mut mounted,
            program.documents().clone(),
            &mut rows,
        )
        .unwrap();
    assert_eq!(rows.resolved.as_deref(), Some("ItemRow"));
}

#[test]
fn host_theme_switches_use_visible_entry_spellings() {
    let entry = r#"@fret(1)
import { dark as night } from "barrel.fret"
template Main { box { class: "panel" } }
"#;
    let barrel = r#"@fret(1)
export import { dark } from "@example/inside/skin.fret"
"#;
    let skin = r#"@fret(1)
export theme dark { export style (.panel) { opacity: 0.4 } }
export(package) theme internal { export style (.panel) { opacity: 0.2 } }
"#;
    let program = load(
        "@example/outside/main.fret",
        &[
            ("@example/outside/main.fret", entry),
            ("@example/outside/barrel.fret", barrel),
            ("@example/inside/skin.fret", skin),
        ],
    )
    .unwrap()
    .compile(&[])
    .unwrap();
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mut mount = program
        .mount(&mut tree, &mut store, "Main", Default::default())
        .unwrap();
    let panel = tree.children(mount.root())[0];
    mount
        .set_themes(&mut tree, &mut store, ["night".into()])
        .unwrap();
    assert_eq!(tree.style(panel).unwrap().opacity, 0.4);
    for name in ["dark", "internal"] {
        let error = mount
            .set_themes(&mut tree, &mut store, [name.into()])
            .unwrap_err();
        assert!(
            error.message.contains(&format!("unknown theme `{name}`")),
            "{error}"
        );
        assert_eq!(tree.style(panel).unwrap().opacity, 0.4);
    }
    let renamed_barrel = barrel.replace("dark", "dusk");
    let renamed_skin = skin.replace("dark", "dusk").replace("0.4", "0.6");
    let renamed_entry = entry.replace("dark", "dusk");
    let reload = |entry, barrel, skin| {
        load(
            "@example/outside/main.fret",
            &[
                ("@example/outside/main.fret", entry),
                ("@example/outside/barrel.fret", barrel),
                ("@example/inside/skin.fret", skin),
            ],
        )
        .unwrap()
    };
    store
        .reload_mount_with(
            &mut tree,
            &mut mount,
            reload(&renamed_entry, &renamed_barrel, &renamed_skin),
            &mut (),
        )
        .unwrap();
    assert_eq!(tree.style(panel).unwrap().opacity, 0.6);
    let hidden_barrel = renamed_barrel.replace("export import", "import");
    let without_alias =
        "@fret(1)\nimport \"barrel.fret\"\ntemplate Main { box { class: \"panel\" } }";
    store
        .reload_mount_with(
            &mut tree,
            &mut mount,
            reload(without_alias, &hidden_barrel, &renamed_skin),
            &mut (),
        )
        .unwrap();
    assert_eq!(tree.style(panel).unwrap().opacity, 1.0);
    mount.set_themes(&mut tree, &mut store, []).unwrap();
    assert_eq!(tree.style(panel).unwrap().opacity, 1.0);
}

#[test]
fn import_permutations_preserve_canonical_rule_order_and_winners() {
    let base = "@fret(1)\nexport style (.panel) { width: 10px }";
    let pro = "@fret(1)\nimport \"base.fret\"\nexport style (.panel) { width: 20px }";
    let skin = "@fret(1)\nexport style (.panel) { opacity: 0.4 }";
    let snapshots = [
        "import \"base.fret\"\nimport \"pro.fret\"\nimport \"skin.fret\"",
        "import \"skin.fret\"\nimport \"pro.fret\"\nimport \"base.fret\"",
    ]
    .map(|imports| {
        let entry = format!("@fret(1)\n{imports}\ntemplate Main {{ box {{ class: \"panel\" }} }}");
        let program = load(
            "main.fret",
            &[
                ("main.fret", &entry),
                ("base.fret", base),
                ("pro.fret", pro),
                ("skin.fret", skin),
            ],
        )
        .unwrap()
        .compile(&[])
        .unwrap();
        let mut tree = UiTree::new();
        let mut store = DataStore::new();
        let mount = program
            .mount(&mut tree, &mut store, "Main", Default::default())
            .unwrap();
        let panel = tree.children(mount.root())[0];
        let style = tree.style(panel).unwrap();
        assert_eq!((style.width, style.opacity), (Length::Px(20.0), 0.4));
        mount
            .cascade_trace(&tree, &store, panel)
            .into_iter()
            .map(|property| {
                let declarations = property
                    .declarations
                    .into_iter()
                    .map(|rule| {
                        let span = rule.source.unwrap();
                        let uri = program
                            .documents()
                            .source_snapshot(span.file_id)
                            .unwrap()
                            .uri()
                            .unwrap();
                        (uri.as_str().to_owned(), rule.selector)
                    })
                    .collect::<Vec<_>>();
                (property.property, declarations, property.winner)
            })
            .collect::<Vec<_>>()
    });
    assert_eq!(snapshots[0], snapshots[1]);
    let (_, declarations, winner) = snapshots[0]
        .iter()
        .find(|(property, ..)| property == "width")
        .unwrap();
    assert_eq!(
        declarations
            .iter()
            .map(|rule| rule.0.as_str())
            .collect::<Vec<_>>(),
        ["base.fret", "pro.fret"]
    );
    assert_eq!(*winner, Some(1));
}

#[test]
fn declared_string_unions_update_classes_after_mount() {
    let program = fret_data::parse_blueprint(
        r#"@fret(1)
extern swatch: "" | "swatch"
extern size: "" | "resized"
style (.swatch) { opacity: 0.5 }
style (.resized) { width: 80px }
template Main { box { class: f"{swatch} {size}" } }
"#,
    )
    .unwrap()
    .compile(&[])
    .unwrap();
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let swatch = store.key::<smol_str::SmolStr>("swatch");
    let size = store.key::<smol_str::SmolStr>("size");
    assert!(store.set_typed(swatch, "".into()));
    assert!(store.set_typed(size, "".into()));
    let mut mount = program
        .mount(&mut tree, &mut store, "Main", Default::default())
        .unwrap();
    let node = tree.children(mount.root())[0];
    assert_eq!(tree.style(node).unwrap().opacity, 1.0);
    assert!(store.set_typed(swatch, "swatch".into()));
    assert!(store.set_typed(size, "resized".into()));
    mount.flush(&mut tree, &mut store).unwrap();
    let style = tree.style(node).unwrap();
    assert_eq!((style.opacity, style.width), (0.5, Length::Px(80.0)));
}

#[test]
fn public_part_animation_authorizes_the_linked_keyframes_tracks() {
    let entry = r#"@fret(1)
import { fade as appear } from "./motion.fret"
style (Card::part(face)) {
    @animation(track: "part", frames: appear, duration: 1s, curve: "linear")
}
template Card { box export @part(face) { key: "face" } }
template Main { Card; }
"#;
    let motion = "@fret(1)\nexport keyframes fade { from { opacity: 0.25 } to { opacity: 0.75 } }";
    let program = load(
        "main.fret",
        &[("main.fret", entry), ("motion.fret", motion)],
    )
    .unwrap()
    .compile(&[])
    .unwrap();
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mount = program
        .mount(&mut tree, &mut store, "Main", Default::default())
        .unwrap();
    let face = tree.find_by_key(mount.root(), "face").unwrap();
    assert!(tree.tick_animations(0.5));
    assert_eq!(tree.style(face).unwrap().opacity, 0.5);

    let entry = entry.replace("style (Card", "import \"unrelated.fret\"\nstyle (Card");
    let unrelated = "@fret(1)\nkeyframes appear { from { opacity: 0.5 } }";
    for track in ["translate-x: 20px", "@cue(marker, \"motion/disallowed\")"] {
        let motion = format!("@fret(1)\nexport keyframes fade {{ from {{ {track} }} }}");
        let error = load(
            "main.fret",
            &[
                ("main.fret", &entry),
                ("motion.fret", &motion),
                ("unrelated.fret", unrelated),
            ],
        )
        .unwrap()
        .compile(&[])
        .unwrap_err();
        assert!(
            error
                .message
                .contains("does not grant style property group"),
            "{track}: {error}"
        );
    }
}

const WAVE2B1_PACKAGE_KEYFRAMES: &str = r#"@fret(1)
export(package) keyframes pulse {
    from { opacity: 0.25; @cue(marker, "motion/package") }
    to { opacity: 0.75 }
}
"#;

#[test]
fn nominal_play_and_animation_link_package_keyframes_through_both_import_forms() {
    let root = "@example/inside/main.fret";
    for (import, reference) in [
        (r#"import "./motion.fret" as motion"#, "motion::pulse"),
        (r#"import { pulse as p } from "./motion.fret""#, "p"),
    ] {
        let entry = format!(
            r#"@fret(1)
{import}
enum Mode {{ A, B }}
state mode: Mode = A
template Main {{
    choreography flow(mode) {{
        from A -> B {{ &panel {{ play {reference} duration: 1s curve: "linear" }} }}
    }}
    box &panel;
    box @animation(track: "entry", frames: {reference}, duration: 1s, curve: "linear");
}}
"#
        );
        let program = load(
            root,
            &[
                (root, &entry),
                ("@example/inside/motion.fret", WAVE2B1_PACKAGE_KEYFRAMES),
            ],
        )
        .unwrap()
        .compile(&[])
        .unwrap();
        let mut tree = UiTree::new();
        tree.set_cue_capacity(4);
        let mut store = DataStore::new();
        let mut mount = program
            .mount(&mut tree, &mut store, "Main", Default::default())
            .unwrap();
        let cues = |tree: &mut UiTree| tree.drain_cues().map(|cue| cue.cue.0).collect::<Vec<_>>();
        let expected = ["@example/inside/motion/package"];
        assert_eq!(cues(&mut tree), expected, "@animation via {import}");
        let mode = store.find_path(&mount.namespace().qualify("mode")).unwrap();
        assert!(store.set(mode, "B".into()));
        mount.flush(&mut tree, &mut store).unwrap();
        assert_eq!(cues(&mut tree), expected, "play via {import}");
    }
}

#[test]
fn package_keyframes_stay_hidden_across_packages_and_public_re_exports() {
    let root = "@example/outside/main.fret";
    let motion = "@example/inside/motion.fret";
    for body in [
        r#"box @animation(track: "entry", frames: motion::pulse, duration: 1s, curve: "linear");"#,
        r#"choreography flow(mode) {
        from A -> B { &panel { play motion::pulse duration: 1s curve: "linear" } }
    }
    box &panel;"#,
    ] {
        let entry = format!(
            r#"@fret(1)
import "{motion}" as motion
enum Mode {{ A, B }}
state mode: Mode = A
template Main {{ {body} }}
"#
        );
        let error = load(root, &[(root, &entry), (motion, WAVE2B1_PACKAGE_KEYFRAMES)])
            .unwrap()
            .compile(&[])
            .unwrap_err();
        assert!(
            error.message.contains("unknown keyframes `motion::pulse`"),
            "{error}"
        );
        assert_eq!(
            &entry[error.span.start..error.span.start + error.span.len],
            "motion::pulse"
        );
    }

    let entry = format!("@fret(1)\nimport {{ pulse as p }} from \"{motion}\"\n");
    let error = load(root, &[(root, &entry), (motion, WAVE2B1_PACKAGE_KEYFRAMES)]).unwrap_err();
    assert!(error.message.contains("package"), "{error}");
    assert_eq!(
        &entry[error.span.start..error.span.start + error.span.len],
        "pulse"
    );

    let index = "@example/inside/index.fret";
    let entry = format!("@fret(1)\nimport \"{index}\" as barrel\n");
    for re_export in [
        r#"export import "./motion.fret" as motion"#,
        r#"export import { pulse as p } from "./motion.fret""#,
    ] {
        let barrel = format!("@fret(1)\n{re_export}\n");
        let error = load(
            root,
            &[
                (root, &entry),
                (index, &barrel),
                (motion, WAVE2B1_PACKAGE_KEYFRAMES),
            ],
        )
        .unwrap_err();
        assert!(
            error.message.contains("public import cannot re-export"),
            "{error}"
        );
    }
}

#[test]
fn theme_list_spreads_link_nominal_names_in_source_order() {
    let entry = r#"@fret(1)
theme early { style (.panel) { opacity: 0.125 } }
theme base { style (.panel) { opacity: 0.25; width: 22px } }
theme overlay { style (.panel) { opacity: 0.5; height: 34px } }
theme high_contrast { style (.panel) { opacity: 0.75 } }
const base: String = "Base palette"
const overlay: String = "Overlay palette"
const overrides: List<String> = [overlay]
const base_layers: List<String> = [base, ...overrides]
template Main {
    box @theme(apply: [early, ...base_layers, high_contrast]) { key: "full"; class: "panel" }
    box @theme(apply: [early, ...[base, ...[overlay]]]) { key: "spread"; class: "panel" }
    box @theme(apply: [...[base], early]) { key: "inline"; class: "panel" }
}
"#;
    let program = fret_data::parse_blueprint(entry)
        .unwrap()
        .compile(&[])
        .unwrap();
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mount = program
        .mount(&mut tree, &mut store, "Main", Default::default())
        .unwrap();
    for (key, opacity) in [("full", 0.75), ("spread", 0.5), ("inline", 0.125)] {
        let node = tree.find_by_key(mount.root(), key).unwrap();
        let style = tree.style(node).unwrap();
        assert_eq!(style.opacity, opacity, "{key}");
        assert_eq!(style.width, Length::Px(22.0), "{key}");
        if key != "inline" {
            assert_eq!(style.height, Length::Px(34.0), "{key}");
        }
    }
}

#[test]
fn theme_list_spreads_report_unknown_or_unsupported_operands_at_their_spans() {
    for (declaration, operand, message) in [
        ("", "missing", "local const list"),
        ("extern title: List<String>\n", "title", "local const list"),
        (
            "const count: Int = 1\n",
            "count",
            "list literal initializer",
        ),
        ("", "1", "list literal"),
    ] {
        let entry = format!(
            "@fret(1)\n{declaration}theme base {{}}\ntemplate Main {{ box @theme(apply: [...{operand}, base]); }}"
        );
        let error = fret_data::parse_blueprint(&entry).unwrap_err();
        assert!(error.message.contains(message), "{error}");
        assert_eq!(
            &entry[error.span.start..error.span.start + error.span.len],
            operand
        );
    }
}

#[test]
fn theme_application_rejects_a_quoted_item_in_a_const_spread() {
    let entry = r#"@fret(1)
theme base {}
const layers: List<String> = ["base"]
template Main { box @theme(apply: [...layers]); }
"#;
    let error = fret_data::parse_blueprint(entry).unwrap_err();
    assert!(error.message.contains("expected a theme name"), "{error}");
    assert_eq!(
        &entry[error.span.start..error.span.start + error.span.len],
        "\"base\""
    );
}

#[test]
fn disjoint_public_token_definitions_bind_in_both_import_orders() {
    let a = r#"@fret(1)
import "a-palette.fret"
export template A { box { key: "a"; opacity: $(shade) } }
"#;
    let b = r#"@fret(1)
import "b-palette.fret"
export template B { box { key: "b"; opacity: $(shade) } }
"#;
    for imports in [
        "import \"a.fret\"\nimport \"b.fret\"",
        "import \"b.fret\"\nimport \"a.fret\"",
    ] {
        let main = format!("@fret(1)\n{imports}\ntemplate Main {{ A; B; }}");
        let program = load(
            "main.fret",
            &[
                ("main.fret", &main),
                ("a.fret", a),
                ("b.fret", b),
                (
                    "a-palette.fret",
                    "@fret(1)\n@tokens { export shade: Number = 0.25 }",
                ),
                (
                    "b-palette.fret",
                    "@fret(1)\n@tokens { export shade: Number = 0.75 }",
                ),
            ],
        )
        .unwrap()
        .compile(&[])
        .unwrap();
        let mut tree = UiTree::new();
        let mut store = DataStore::new();
        let mount = program
            .mount(&mut tree, &mut store, "Main", Default::default())
            .unwrap();
        for (key, expected) in [("a", 0.25), ("b", 0.75)] {
            let node = tree.find_by_key(mount.root(), key).unwrap();
            assert_eq!(tree.style(node).unwrap().opacity, expected, "{imports}");
        }
    }
}

#[test]
fn token_overrides_follow_the_import_dag_and_reject_incomparable_winners() {
    let base = "@fret(1)\n@tokens { export shade: Number = 0.125 }";
    let a = "@fret(1)\nimport \"base.fret\" as palette\n@tokens { override palette::shade: 0.25 }";
    for imports in [
        "import \"a.fret\"\nimport \"b.fret\"",
        "import \"b.fret\"\nimport \"a.fret\"",
    ] {
        for (dependency, expected) in [("import \"a.fret\"", Some(0.75)), ("", None)] {
            let b = format!(
                "@fret(1)\n{dependency}\nimport \"base.fret\" as palette\n@tokens {{ override palette::shade: 0.75 }}"
            );
            let main = format!(
                "@fret(1)\n{imports}\nimport \"base.fret\" as palette\ntemplate Main {{ box {{ opacity: $(palette::shade) }} }}"
            );
            let compiled = load(
                "main.fret",
                &[
                    ("main.fret", &main),
                    ("a.fret", a),
                    ("b.fret", &b),
                    ("base.fret", base),
                ],
            )
            .and_then(|source| source.compile(&[]));
            if let Some(expected) = expected {
                let mut tree = UiTree::new();
                let mut store = DataStore::new();
                let mount = compiled
                    .unwrap()
                    .mount(&mut tree, &mut store, "Main", Default::default())
                    .unwrap();
                let node = tree.children(mount.root())[0];
                assert_eq!(tree.style(node).unwrap().opacity, expected);
            } else {
                let error = compiled.unwrap_err();
                assert!(
                    error.message.contains("ambiguous token override"),
                    "{error}"
                );
                assert_eq!(error.diagnostics.len(), 2);
            }
        }
    }
}

#[test]
fn private_and_package_barrel_tokens_do_not_leak_into_an_unbound_read() {
    let entry = "@fret(1)\nimport \"@example/inside/view.fret\"\ntemplate Main { box { opacity: $(shade) } }";
    for (view, palette) in [
        (
            "@fret(1)\nimport \"barrel.fret\"\nexport template View { box { opacity: $(shade) } }",
            "@fret(1)\n@tokens { export shade: Number = 0.25 }",
        ),
        (
            "@fret(1)\n@tokens { shade: 0.25 }\nexport template View { box { opacity: $(shade) } }",
            "@fret(1)\n",
        ),
    ] {
        let error = load(
            "@example/outside/main.fret",
            &[
                ("@example/outside/main.fret", entry),
                ("@example/inside/view.fret", view),
                (
                    "@example/inside/barrel.fret",
                    "@fret(1)\nexport(package) import \"palette.fret\"",
                ),
                ("@example/inside/palette.fret", palette),
            ],
        )
        .and_then(|source| source.compile(&[]))
        .unwrap_err();
        assert!(error.message.contains("`$shade` is outside"), "{error}");
        assert_eq!(error.span.file_id, 0);
    }
}

#[test]
fn named_theme_imports_validate_the_selected_name_and_alias_spans() {
    let skin = "@fret(1)\nexport template Panel { box; }";
    for (imports, spelling, message) in [
        (
            "import { Missing } from \"skin.fret\"",
            "Missing",
            "unknown imported symbol",
        ),
        (
            "import \"skin.fret\" as ui;\nimport \"other.fret\" as ui",
            "ui",
            "ambiguous import alias",
        ),
    ] {
        let main = format!("@fret(1)\ntheme night {{ {imports} }}\ntemplate Main {{ box; }}");
        let error = load(
            "main.fret",
            &[
                ("main.fret", &main),
                ("skin.fret", skin),
                ("other.fret", skin),
            ],
        )
        .unwrap_err();
        assert!(error.message.contains(message), "{error}");
        assert_eq!(error.span.file_id, 0);
        assert_eq!(
            &main[error.span.start..error.span.start + error.span.len],
            spelling
        );
        assert_eq!(error.span.start, main.rfind(spelling).unwrap());
    }
}

#[test]
fn a_public_external_barrel_cannot_return_package_rules_to_their_package() {
    let entry = "@fret(1)\nimport \"@example/outside/index.fret\"\ntemplate Main { box { class: \"target\" } }";
    let source = load(
        "@example/inside/main.fret",
        &[
            ("@example/inside/main.fret", entry),
            ("@example/outside/index.fret", "@fret(1)\nexport import \"@example/inside/skin.fret\""),
            ("@example/inside/skin.fret", "@fret(1)\nexport style (.target) { width: 20px }\nexport(package) style (.target) { opacity: 0.25 }"),
        ],
    )
    .unwrap();
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mount = source
        .compile(&[])
        .unwrap()
        .mount(&mut tree, &mut store, "Main", Default::default())
        .unwrap();
    let style = tree.style(tree.children(mount.root())[0]).unwrap();
    assert_eq!(style.width, Length::Px(20.0));
    assert_eq!(style.opacity, 1.0);
}

#[test]
fn exported_theme_tokens_keep_their_typed_override_identity() {
    let entry = "@fret(1)\nimport \"@example/inside/skin.fret\" as ui\n@tokens { override ui::alpha: 0.25 }\ntemplate Main { box @theme(apply: ui::night) { opacity: $(ui::alpha) } }";
    let mount = |qualifier| {
        let skin = format!(
            "@fret(1)\n{qualifier} theme night {{ @tokens {{ export alpha: Number = 0.8 }} }}"
        );
        load(
            "@example/outside/main.fret",
            &[
                ("@example/outside/main.fret", entry),
                ("@example/inside/skin.fret", &skin),
            ],
        )
        .and_then(|source| source.compile(&[]))
    };
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mounted = mount("export")
        .unwrap()
        .mount(&mut tree, &mut store, "Main", Default::default())
        .unwrap();
    assert_eq!(
        tree.style(tree.children(mounted.root())[0])
            .unwrap()
            .opacity,
        0.25
    );
    let error = mount("export(package)").unwrap_err();
    assert!(
        error.message.contains("unknown or private token override"),
        "{error}"
    );
}

#[test]
fn selective_imports_filter_inaccessible_names_before_checking_ambiguity() {
    let surface =
        "@fret(1)\nexport template Panel { box; }\nexport(package) struct Panel { title: String }";
    for (entry_uri, path) in [
        ("@example/outside/main.fret", "@example/inside/surface.fret"),
        ("@example/inside/main.fret", "surface.fret"),
    ] {
        let entry =
            format!("@fret(1)\nimport {{ Panel }} from \"{path}\"\ntemplate Main {{ Panel; }}");
        let source = load(
            entry_uri,
            &[
                (entry_uri, &entry),
                ("@example/inside/surface.fret", surface),
            ],
        );
        if entry_uri.starts_with("@example/outside") {
            assert!(
                source
                    .unwrap()
                    .compile(&[])
                    .unwrap()
                    .is_entry_template("Panel")
            );
        } else {
            let error = source.unwrap_err();
            assert!(
                error.message.contains("ambiguous imported symbol `Panel`"),
                "{error}"
            );
        }
    }
}

#[test]
fn selective_type_aliases_cannot_shadow_builtin_types() {
    let entry = "@fret(1)\nimport { Choice as String } from \"types.fret\"\n";
    let error = load(
        "main.fret",
        &[
            ("main.fret", entry),
            ("types.fret", "@fret(1)\nexport enum Choice { Ready }"),
        ],
    )
    .unwrap_err();
    assert!(
        error.message.contains("conflicts with a built-in type"),
        "{error}"
    );
    assert_eq!(
        &entry[error.span.start..error.span.start + error.span.len],
        "String"
    );
}

#[test]
fn library_layer_validation_checks_the_effective_exported_sheet_surface() {
    for (style_visibility, library_visibility, rejected) in [
        ("export(package)", "export", false),
        ("export", "export(package)", true),
    ] {
        let mut packages = PackageRoots::new();
        packages.insert_library("@example/inside").unwrap();
        packages.insert("@example/outside").unwrap();
        let mut provider = MemoryAssetProvider::new(packages);
        let entry = "@example/inside/main.fret";
        for (uri, text) in [
            (
                entry,
                format!("@fret(1)\n{library_visibility} import \"@example/outside/index.fret\""),
            ),
            (
                "@example/outside/index.fret",
                "@fret(1)\nexport import \"skin.fret\"".into(),
            ),
            (
                "@example/outside/skin.fret",
                format!(
                    "@fret(1)\n{style_visibility} style layer overrides (.target) {{ opacity: 0.25 }}"
                ),
            ),
        ] {
            provider
                .insert(uri, AssetBytes::Shared(text.into_bytes().into()))
                .unwrap();
        }
        let result = load_blueprint(&mut provider, &AssetUri::new(entry).unwrap());
        if rejected {
            let error = result.unwrap_err();
            assert!(error.message.contains("`overrides`"), "{error}");
            assert_eq!(
                error.diagnostics[0].uri.as_deref(),
                Some("@example/outside/skin.fret")
            );
        } else {
            assert!(matches!(result.unwrap(), LoadOutcome::Ready(_)));
        }
    }
}

#[test]
fn visible_bindings_preserve_the_local_spelling_and_exact_declaration() {
    use fret_data::SymbolKind;

    let entry =
        "@fret(1)\nimport { Panel as ItemRow } from \"surface.fret\"\ntemplate Main { ItemRow; }";
    let source = load(
        "main.fret",
        &[("main.fret", entry), ("surface.fret", SURFACE)],
    )
    .unwrap();
    let bindings = source.visible_bindings(0);
    let row = bindings
        .iter()
        .find(|binding| binding.spelling == "ItemRow")
        .unwrap();
    assert_eq!(row.kind, SymbolKind::Template);
    assert_eq!(row.declaration_name, "Panel");
    assert_eq!(
        row.declaration,
        source
            .declarations("template")
            .find(|node| node.arg(0).and_then(|arg| arg.as_str()) == Some("Panel"))
            .unwrap()
            .span
    );
    assert!(
        !bindings
            .iter()
            .any(|binding| matches!(binding.spelling, "Panel" | "Spare" | "Internal" | "$glow"))
    );
}

#[test]
fn a_selectively_activated_theme_uses_its_visible_sheets_and_their_private_inputs() {
    let entry = r#"@fret(1)
theme night { import { Panel } from "skin.fret" }
template Main { box @theme(apply: night) { class: "target" } }
"#;
    let skin = r#"@fret(1)
export template Panel { box; }
@tokens { shade: 0.25 }
export style (.target) { opacity: $(shade) }
style (.target) { width: 30px }
"#;
    let source = load("main.fret", &[("main.fret", entry), ("skin.fret", skin)]).unwrap();
    let program = source.compile(&[]).unwrap();
    assert!(!program.is_entry_template("Panel"));
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mount = program
        .mount(&mut tree, &mut store, "Main", Default::default())
        .unwrap();
    let style = tree.style(tree.children(mount.root())[0]).unwrap();
    assert_eq!(style.opacity, 0.25);
    assert_eq!(style.width, Length::Auto);
}

#[test]
fn entry_module_exports_do_not_supply_unbound_tokens_to_sibling_modules() {
    let entry = r#"@fret(1)
import "palette.fret"
import "component.fret"
template Main { Component; }
"#;
    let error = load(
        "@example/inside/main.fret",
        &[
            ("@example/inside/main.fret", entry),
            (
                "@example/inside/palette.fret",
                "@fret(1)\n@tokens { export shade: Number = 0.25 }",
            ),
            (
                "@example/inside/component.fret",
                "@fret(1)\nexport template Component { box { opacity: $(shade) } }",
            ),
        ],
    )
    .and_then(|source| source.compile(&[]))
    .unwrap_err();
    assert!(error.message.contains("`$shade` is outside"), "{error}");
}

#[test]
fn private_palette_layers_supply_their_projected_components() {
    let main = r#"@fret(1)
import "dark-story.fret" as dark
import "light-story.fret" as light
"#;
    let dark_story = r#"@fret(1)
import "panel.fret" as skin
theme palette { import "themes/dark.fret" as skin }
export template Story { box @theme(apply: palette) { skin::Panel; } }
"#;
    let light_story = dark_story.replace("themes/dark.fret", "themes/light.fret");
    let program = load(
        "main.fret",
        &[
            ("main.fret", main),
            ("dark-story.fret", dark_story),
            ("light-story.fret", &light_story),
            (
                "panel.fret",
                "@fret(1)\nexport template Panel { box { key: \"panel\"; opacity: $(shade) } }",
            ),
            (
                "themes/dark.fret",
                "@fret(1)\n@tokens { export shade: Number = 0.25 }",
            ),
            (
                "themes/light.fret",
                "@fret(1)\n@tokens { export shade: Number = 0.75 }",
            ),
        ],
    )
    .unwrap()
    .compile(&[])
    .unwrap();
    for (template, expected) in [("dark::Story", 0.25), ("light::Story", 0.75)] {
        let mut tree = UiTree::new();
        let mut store = DataStore::new();
        let mount = program
            .mount(&mut tree, &mut store, template, Default::default())
            .unwrap();
        let node = tree.find_by_key(mount.root(), "panel").unwrap();
        assert_eq!(tree.style(node).unwrap().opacity, expected, "{template}");
    }
}

#[test]
fn unaliased_theme_palette_supplies_aliased_companion_components() {
    for (import, visible) in [
        (r#"import "studio/themes/dark.fret""#, true),
        (r#"import "studio/themes/dark.fret" as other"#, false),
        (r#"import { Unused } from "studio/themes/dark.fret""#, false),
    ] {
        let main = format!(
            "@fret(1)\nimport \"app/themes/light.fret\"\nimport \"studio/components/panel.fret\" as studio\n\
             theme night {{ {import} }}\n\
             template Main {{ box @theme(apply: night) {{ studio::Panel; }} }}"
        );
        let compiled = load(
            "main.fret",
            &[
                ("main.fret", &main),
                (
                    "app/themes/light.fret",
                    "@fret(1)\n@tokens { export shade: Number = 0.75 }",
                ),
                (
                    "studio/themes/dark.fret",
                    "@fret(1)\n@tokens { export shade: Number = 0.25 }\nexport template Unused { box; }",
                ),
                (
                    "studio/components/panel.fret",
                    "@fret(1)\nexport template Panel { box { key: \"panel\"; opacity: $(shade) } }",
                ),
            ],
        )
        .and_then(|source| source.compile(&[]));
        if !visible {
            let Err(error) = compiled else {
                panic!("{import} should leave the component's token unbound");
            };
            assert!(error.message.contains("`$shade` is outside"), "{error}");
            continue;
        }
        let program = compiled.unwrap();
        let mut tree = UiTree::new();
        let mut store = DataStore::new();
        let mount = program
            .mount(&mut tree, &mut store, "Main", Default::default())
            .unwrap();
        let panel = tree.find_by_key(mount.root(), "panel").unwrap();
        assert_eq!(tree.style(panel).unwrap().opacity, 0.25);
    }
}

#[test]
fn projected_entry_theme_supplies_companion_story_tokens() {
    let program = load(
        "main.fret",
        &[
            (
                "main.fret",
                "@fret(1)\n\
                 import \"@fret-ui/stories/app/page.fret\" as app\n\
                 theme dark { import \"@fret-ui/app/themes/dark.fret\" as app }\n\
                 theme light { import \"@fret-ui/app/themes/light.fret\" as app }\n\
                 template Main { app::Page; }",
            ),
            (
                "@fret-ui/app/themes/dark.fret",
                "@fret(1)\n@tokens { export shade: Number = 0.25 }",
            ),
            (
                "@fret-ui/app/themes/light.fret",
                "@fret(1)\n@tokens { export shade: Number = 0.75 }",
            ),
            (
                "@fret-ui/stories/app/page.fret",
                "@fret(1)\nexport template Page { box { key: \"page\"; opacity: $(shade) } }",
            ),
        ],
    )
    .and_then(|source| source.compile(&[]))
    .unwrap();
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mut mount = program
        .mount(&mut tree, &mut store, "Main", Default::default())
        .unwrap();
    mount
        .set_themes(&mut tree, &mut store, ["dark".into()])
        .unwrap();
    let page = tree.find_by_key(mount.root(), "page").unwrap();
    assert_eq!(tree.style(page).unwrap().opacity, 0.25);
    mount
        .set_themes(&mut tree, &mut store, ["light".into()])
        .unwrap();
    assert_eq!(tree.style(page).unwrap().opacity, 0.75);
}

#[test]
fn copied_local_companion_theme_supplies_aliased_subtree_components() {
    let program = load(
        "ui/stories/index.fret",
        &[
            (
                "ui/stories/index.fret",
                "@fret(1)\nimport \"coexistence.fret\" as coexistence\ntemplate Main { coexistence::Story; }",
            ),
            (
                "ui/stories/coexistence.fret",
                "@fret(1)\n\
                 import \"../app/components/field.fret\" as app\n\
                 export theme dark { import \"../app/themes/dark.fret\" as app }\n\
                 export theme light { import \"../app/themes/light.fret\" as app }\n\
                 export template Story { app::Field; }",
            ),
            (
                "ui/app/themes/dark.fret",
                "@fret(1)\n@tokens { export shade: Number = 0.25 }",
            ),
            (
                "ui/app/themes/light.fret",
                "@fret(1)\n@tokens { export shade: Number = 0.75 }",
            ),
            (
                "ui/app/components/field.fret",
                "@fret(1)\nexport template Field { box { key: \"field\"; opacity: $(shade) } }",
            ),
        ],
    )
    .and_then(|source| source.compile(&[]))
    .unwrap();
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mut mount = program
        .mount(&mut tree, &mut store, "Main", Default::default())
        .unwrap();
    mount
        .set_themes(&mut tree, &mut store, ["coexistence::dark".into()])
        .unwrap();
    let field = tree.find_by_key(mount.root(), "field").unwrap();
    assert_eq!(tree.style(field).unwrap().opacity, 0.25);
}
