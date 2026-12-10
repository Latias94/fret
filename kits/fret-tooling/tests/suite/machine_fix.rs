use std::collections::BTreeMap;

use fret_core::{PseudoState, UiTree};
use fret_data::{
    DataStore,
    asset::{AssetBytes, AssetUri, LoadOutcome, MemoryAssetProvider, load_blueprint},
    parse_blueprint,
    patch::MountOptions,
};
use fret_tooling::{
    Applicability, DocumentIndex, EditError, Severity, Source, SourceOverlay, apply_fixes,
    catalog::TagScope,
    check_blueprint, check_error,
    machine_fix::{
        FixConfidence, MACHINE_FIX_SCHEMA_VERSION, MachineFixDiagnostic, machine_fix_diagnostics,
    },
    semantic::Projection,
    standard_descriptor_catalog, standard_tags,
};

const URI: &str = "project/main.fret";
const CSS: &str = "machine.css-property";
const SELECTOR: &str = "machine.css-selector";
const HTML: &str = "machine.html-tag";
const INOUT: &str = "machine.read-only-inout";
const VISUAL: &str = "machine.datastore-visual-noise";

#[test]
fn spec_lint_fixes_round_trip_through_the_shared_check() {
    use fret_tooling::source_diagnostics;

    let inspect = |source: &Source| {
        let uri = AssetUri::new(source.uri()).unwrap();
        let mut provider = MemoryAssetProvider::default();
        provider
            .insert(
                uri.as_str(),
                AssetBytes::Shared(source.text().as_bytes().into()),
            )
            .unwrap();
        let LoadOutcome::Ready(blueprint) = load_blueprint(&mut provider, &uri).unwrap() else {
            panic!("source did not load");
        };
        let mut diagnostics = check_blueprint(&blueprint, &mut provider, &standard_tags()).1;
        let index = DocumentIndex::new(uri.as_str(), source.text());
        diagnostics.extend(
            source_diagnostics(&index, &standard_descriptor_catalog(), &TagScope::default())
                .into_iter()
                .map(|item| item.into_diagnostic()),
        );
        diagnostics
    };
    for (code, body, before, after) in [
        (
            "unused_binding",
            "template Main { let value /* keep */ = 2; box }",
            "value /* keep */",
            "_value /* keep */",
        ),
        (
            "W105_FIXED_POPUP_SCROLL_HEIGHT",
            r#"template Main { select { button @part(trigger) { label: "Choose" }; scroll_view @part(content) { height /* keep */: 120px } } }"#,
            "height /* keep */",
            "max-height /* keep */",
        ),
        (
            "W114_SPLITTER_MISSING_RESIZE_CURSOR",
            "template Main {\n    split_pane {\n        orientation: \"vertical\"\n        box @part(first); box @part(second)\n        box @part(handle) {\n            // keep\n        }\n    }\n}",
            "            // keep\n        }",
            "            // keep\n            cursor: \"ns-resize\"\n        }",
        ),
        (
            "W120_DUPLICATE_RTL_ICON_FLIP",
            r#"template Main { icon { path: "M0 0 H10"; mirror-rtl: true; rotation: $(locale.dir) == "rtl" ? 180deg : 0deg; /* keep */ } }"#,
            r#"rotation: $(locale.dir) == "rtl" ? 180deg : 0deg;"#,
            "",
        ),
        (
            "W116_KEYED_PART_VALUE_TYPE_MISMATCH",
            r#"template Main { state selected: List<String> = []; checkbox_group { value <=> selected; text("One") @part(item) { item-key: /* keep */ 1 } } }"#,
            "/* keep */ 1",
            "/* keep */ \"1\"",
        ),
    ] {
        let source = Source::new(URI, format!("@fret(1)\n{body}\n"));
        let diagnostics = inspect(&source);
        let [issue] = diagnostics
            .iter()
            .filter(|issue| issue.code == code)
            .collect::<Vec<_>>()
            .try_into()
            .unwrap_or_else(|items: Vec<_>| panic!("{code}: {items:?}"));
        assert_eq!(
            issue.applicability,
            Some(Applicability::MachineApplicable),
            "{issue:?}"
        );
        let fixed = apply_fixes(&source, std::slice::from_ref(issue)).unwrap();
        assert_eq!(
            fixed.text(),
            source.text().replacen(before, after, 1),
            "{code}"
        );
        assert!(fret_syntax::parse(fixed.text()).is_ok(), "{code}");
        let remaining = inspect(&fixed);
        assert!(
            remaining
                .iter()
                .all(|item| item.code != code && item.severity != Severity::Error),
            "{code}: {remaining:?}"
        );
    }
}

fn compiler_errors(source: &str) -> Vec<String> {
    let tags = standard_tags();
    let diagnostics = match parse_blueprint(source) {
        Ok(blueprint) => {
            check_blueprint(
                &blueprint,
                &mut MemoryAssetProvider::new(Default::default()),
                &tags,
            )
            .1
        }
        Err(error) => check_error(&error, URI, &tags),
    };
    diagnostics
        .into_iter()
        .filter(|item| item.severity == Severity::Error)
        .map(|item| item.to_string())
        .collect()
}

fn proposals(source: &str) -> Vec<MachineFixDiagnostic> {
    let index = DocumentIndex::new(URI, source);
    machine_fix_diagnostics(
        &Projection {
            index: &index,
            imports: Default::default(),
        },
        &[],
        &standard_descriptor_catalog(),
        &TagScope::default(),
        |candidate| compiler_errors(candidate.text()).is_empty(),
    )
}

fn find(source: &str, code: &str) -> MachineFixDiagnostic {
    proposals(source)
        .into_iter()
        .find(|issue| issue.code == code)
        .unwrap_or_else(|| panic!("missing {code} in {source}"))
}

fn checked(source: &str, issue: &MachineFixDiagnostic) -> Source {
    let source = Source::new(URI, source);
    assert_eq!(issue.uri, source.uri());
    assert_eq!(issue.version, source.version());
    assert!(!issue.edits.is_empty(), "{issue:?}");
    let candidate = source.apply(&issue.version, &issue.edits).unwrap();
    let errors = compiler_errors(candidate.text());
    assert!(errors.is_empty(), "{errors:?}\n{}", candidate.text());
    assert!(
        proposals(candidate.text())
            .iter()
            .all(|remaining| remaining.code != issue.code)
    );
    candidate
}

#[test]
fn css_migrations_change_only_the_affected_key_or_literal() {
    for (original, span, replacement, confidence) in [
        (
            "background-color: /* preserve trivia */ #123",
            "background-color",
            "bg",
            FixConfidence::High,
        ),
        (
            "border-radius: 8px",
            "border-radius",
            "radius",
            FixConfidence::High,
        ),
        (
            "className: \"panel\"",
            "className",
            "class",
            FixConfidence::High,
        ),
        (
            "align-items: \"flex-start\"",
            "\"flex-start\"",
            "\"start\"",
            FixConfidence::NeedsReview,
        ),
        (
            "justify-content: \"flex-end\"",
            "\"flex-end\"",
            "\"end\"",
            FixConfidence::NeedsReview,
        ),
        (
            "flex-wrap: \"no-wrap\"",
            "\"no-wrap\"",
            "\"nowrap\"",
            FixConfidence::High,
        ),
        (
            "overflow: hidden",
            "overflow",
            "clip-children",
            FixConfidence::NeedsReview,
        ),
        (
            "pointer-events: \"none\"",
            "pointer-events",
            "pointer-filter",
            FixConfidence::NeedsReview,
        ),
    ] {
        let source =
            format!("@fret(1)\r\n// résumé 🦊\r\ntemplate Main {{ box {{ {original} }} }}\r\n");
        assert!(!compiler_errors(&source).is_empty(), "{source}");
        let issue = find(&source, CSS);
        assert_eq!(issue.confidence, confidence, "{original}");
        assert_eq!(&source[issue.span.start..issue.span.end], span);
        assert_eq!(&source[issue.edits[0].start..issue.edits[0].end], span);
        assert_eq!(issue.edits[0].replacement, replacement);
        let fixed = checked(&source, &issue);
        assert!(fixed.text().starts_with("@fret(1)\r\n// résumé 🦊\r\n"));
        if original.contains("trivia") {
            assert!(fixed.text().contains("bg: /* preserve trivia */ #123"));
        }
    }
}

#[test]
fn an_unquoted_css_keyword_is_not_confused_with_a_lexical_read() {
    let source = "@fret(1)\ntemplate Main { box { align-items: flex-start } }";
    let issue = find(source, CSS);
    assert_eq!(&source[issue.span.start..issue.span.end], "flex-start");
    assert!(
        checked(source, &issue)
            .text()
            .contains("align-items: \"start\"")
    );

    let source = "@fret(1)\nstate flex: Int = 2\nstate start: Int = 1\ntemplate Main { box { align-items: flex-start } }";
    assert!(proposals(source).is_empty());
}

#[test]
fn object_fit_migrates_only_on_a_node_with_the_native_property() {
    let source = "@fret(1)\ntemplate Main { sprite { object-fit: cover } }";
    let issue = find(source, CSS);
    assert_eq!(issue.confidence, FixConfidence::High);
    assert_eq!(issue.edits.len(), 2);
    assert!(checked(source, &issue).text().contains("fit: \"cover\""));

    let source = "@fret(1)\ntemplate Main { box { object-fit: cover } }";
    assert!(find(source, CSS).edits.is_empty());
}

#[test]
fn a_canonical_collision_or_intent_ambiguity_does_not_get_a_guessed_edit() {
    for property in [
        "bg: #123; background-color: #321",
        "overflow-x: hidden",
        "overflow: auto",
        "display: \"block\"",
        "align-items: \"bottom-left\"",
        "on-click: \"do.it\"",
    ] {
        let source = format!("@fret(1)\ntemplate Main {{ box {{ {property} }} }}");
        let issue = find(&source, CSS);
        assert_eq!(issue.confidence, FixConfidence::NeedsReview);
        assert!(issue.edits.is_empty(), "{issue:?}");
    }
}

#[test]
fn selector_advice_does_not_flatten_ancestry_or_match_strings() {
    for (selector, subject) in [
        (".parent > .item", ">"),
        (".parent .item", " ."),
        (".item::before", "::before"),
        (".item:has(.child)", ":has"),
    ] {
        let source =
            format!("@fret(1)\nstyle ({selector}) {{ bg: #fff }}\ntemplate Main {{ box }}\n");
        let issue = find(&source, SELECTOR);
        assert_eq!(&source[issue.span.start..issue.span.end], subject);
        assert!(issue.edits.is_empty());
    }
    let clean = r#"@fret(1)
// style (.hint > .body) { background-color: red }
style (.panel[data-state="ready > fast"]:hover) { bg: #fff }
template Main { text("<div>not markup</div>") }
"#;
    assert!(proposals(clean).is_empty());
}

#[test]
fn html_edits_preserve_static_text_and_children_but_do_not_guess_interactions() {
    for (body, expected) in [
        ("div { text(\"Keep me\") }", "col { text(\"Keep me\") }"),
        (
            "<span class=\"caption\">Keep me é</span>",
            "text(\"Keep me é\") { class: \"caption\"; }",
        ),
        (
            "<div>\n   text(\"Keep me\")\n</div>",
            "col { \n   text(\"Keep me\")\n}",
        ),
    ] {
        let source = format!("@fret(1)\ntemplate Main {{\n{body}\n}}\n");
        assert!(!compiler_errors(&source).is_empty());
        let issue = find(&source, HTML);
        assert_eq!(issue.confidence, FixConfidence::NeedsReview);
        assert!(checked(&source, &issue).text().contains(expected), "{body}");
    }
    let source = "@fret(1)\ntemplate Main {\n<button onclick=\"save()\">Save</button>\n}\n";
    assert!(find(source, HTML).edits.is_empty());
}

#[test]
fn machine_wire_and_check_adapter_pin_exact_versions_and_distinguish_review() {
    let source = "@fret(1)\ntemplate Main { box { background-color: #fff } }";
    let issue = find(source, CSS);
    let wire = serde_json::to_value(&issue).unwrap();
    assert_eq!(MACHINE_FIX_SCHEMA_VERSION, 1);
    assert_eq!(wire["uri"], URI);
    assert_eq!(wire["confidence"], "high");
    assert_eq!(wire["version"], Source::new(URI, source).version());
    assert_eq!(wire["edits"][0]["replacement"], "bg");
    assert!(wire["span"]["start"].as_u64().unwrap() < wire["span"]["end"].as_u64().unwrap());
    let diagnostic = issue.into_diagnostic();
    assert_eq!(
        diagnostic.applicability,
        Some(Applicability::MachineApplicable)
    );
    assert_eq!(diagnostic.line, 2);
    let stale = Source::new(URI, format!("{source}\n"));
    assert_eq!(apply_fixes(&stale, &[diagnostic]), Err(EditError::Stale));
    let review = "@fret(1)\ntemplate Main { box { overflow: hidden } }";
    let issue = find(review, CSS).into_diagnostic();
    assert_eq!(issue.applicability, Some(Applicability::MaybeIncorrect));
    let review = Source::new(URI, review);
    assert_eq!(apply_fixes(&review, &[issue]).unwrap(), review);
}

#[test]
fn validation_rejection_returns_an_advisory_without_edits() {
    let index = DocumentIndex::new(
        URI,
        "@fret(1)\ntemplate Main { box { background-color: #fff } }",
    );
    let issues = machine_fix_diagnostics(
        &Projection {
            index: &index,
            imports: Default::default(),
        },
        &[],
        &standard_descriptor_catalog(),
        &TagScope::default(),
        |candidate| {
            assert!(candidate.text().contains("bg: #fff"));
            false
        },
    );
    assert_eq!(issues.len(), 1);
    assert!(issues[0].edits.is_empty());
    assert_eq!(issues[0].confidence, FixConfidence::NeedsReview);
    assert_eq!(issues[0].clone().into_diagnostic().applicability, None);
}

#[test]
fn native_control_edit_adds_only_the_local_writer() {
    let source = r#"@fret(1)
template Main {
    state enabled: Bool = false
    toggle {
        value: enabled
        box @part(trigger)
    }
}
"#;
    assert!(compiler_errors(source).is_empty());
    let issue = find(source, INOUT);
    assert_eq!(issue.severity, Severity::Warning);
    assert_eq!(issue.confidence, FixConfidence::NeedsReview);
    assert_eq!(issue.edits.len(), 1);
    assert_eq!(&source[issue.span.start..issue.span.end], ":");
    let fixed = checked(source, &issue);
    assert!(fixed.text().contains("value <=> enabled"));
    let manifest = |text| {
        parse_blueprint(text)
            .unwrap()
            .compile(&standard_tags())
            .unwrap()
            .manifest("Main")
            .unwrap()
    };
    let before = manifest(source);
    let after = manifest(fixed.text());
    assert!(before.write_paths.is_empty());
    assert!(
        after
            .write_paths
            .iter()
            .any(|entry| entry.instance_local && entry.name.ends_with("enabled"))
    );
    assert_eq!(before.actions, after.actions);

    let controlled = source.replace(
        "value: enabled",
        "value: enabled; on change(next) => set enabled = next",
    );
    let explicit = source.replace("value: enabled", "value: enabled; disabled: true");
    for clean in [controlled, explicit] {
        assert!(
            compiler_errors(&clean).is_empty(),
            "{}",
            compiler_errors(&clean).join("\n")
        );
        assert!(proposals(&clean).is_empty());
    }
}

const COMPONENT: &str = r#"@fret(1)
export template Widget {
    param inout active: Bool
    event change(Bool)
    event activate()
    toggle {
        value <=>? active
        on change(next) => emit self::change(next)
        box @part(trigger)
    }
}
"#;

#[test]
fn resolved_template_request_is_not_confused_with_an_unrelated_handler() {
    const BARREL: &str = "@fret(1)\nexport import \"widget.fret\"\n";
    const ALIASED_BARREL: &str = "@fret(1)\nexport import \"index.fret\" as inner\n";
    const ENTRY: &str = r#"@fret(1)
import "FILE.fret" as ui
action beep() = "app.beep"
template Main {
    state enabled: Bool = false
    ui::CALL(active: enabled) { on activate => emit beep() }
}
"#;
    let catalog = standard_descriptor_catalog();
    let widget = DocumentIndex::new("project/widget.fret", COMPONENT);
    let barrel = DocumentIndex::new("project/index.fret", BARREL);
    let aliased = DocumentIndex::new("project/aliases.fret", ALIASED_BARREL);
    let documents = [
        Projection {
            index: &widget,
            imports: Default::default(),
        },
        Projection {
            index: &barrel,
            imports: [("widget.fret".into(), widget.uri().into())].into(),
        },
        Projection {
            index: &aliased,
            imports: [("index.fret".into(), barrel.uri().into())].into(),
        },
    ];
    let tags = standard_tags();
    let check = |source: &Source| {
        let mut provider = MemoryAssetProvider::new(Default::default());
        for (uri, text) in [
            (widget.uri(), COMPONENT),
            (barrel.uri(), BARREL),
            (aliased.uri(), ALIASED_BARREL),
        ] {
            provider
                .insert(uri, AssetBytes::Static(text.as_bytes()))
                .unwrap();
        }
        let drafts = BTreeMap::from([(source.uri().to_owned(), source.clone())]);
        let mut overlay = SourceOverlay {
            provider: &mut provider,
            sources: &drafts,
        };
        match load_blueprint(&mut overlay, &AssetUri::new(URI).unwrap()) {
            Ok(LoadOutcome::Ready(blueprint)) => check_blueprint(&blueprint, &mut overlay, &tags)
                .1
                .iter()
                .all(|issue| issue.severity != Severity::Error),
            _ => false,
        }
    };
    for (import, call) in [
        ("widget.fret", "Widget"),
        ("index.fret", "Widget"),
        ("aliases.fret", "inner::Widget"),
    ] {
        let entry = ENTRY.replace("FILE.fret", import).replace("CALL", call);
        let collect = |source: &str| {
            let index = DocumentIndex::new(URI, source);
            let projection = Projection {
                index: &index,
                imports: [(import.to_owned(), format!("project/{import}"))].into(),
            };
            machine_fix_diagnostics(
                &projection,
                &documents,
                &catalog,
                &TagScope::default(),
                check,
            )
        };
        let original = Source::new(URI, entry.as_str());
        assert!(check(&original));
        let diagnostics = collect(&entry);
        assert_eq!(diagnostics.len(), 1, "{entry}\n{diagnostics:?}");
        let issue = &diagnostics[0];
        assert_eq!(issue.code, INOUT);
        assert!(!issue.edits.is_empty(), "{issue:?}");
        let fixed = original.apply(&issue.version, &issue.edits).unwrap();
        assert!(fixed.text().contains("active <=> enabled"));
        assert!(check(&fixed));
        assert!(collect(fixed.text()).is_empty());
        let controlled = Source::new(
            URI,
            entry.replace(
                "on activate => emit beep()",
                "on change(next) => set enabled = next",
            ),
        );
        assert!(check(&controlled));
        assert!(collect(controlled.text()).is_empty());
    }
}

#[test]
fn required_inout_repairs_a_missing_writer_before_mount() {
    let source = format!(
        "{}\ntemplate Main {{ state enabled: Bool = false; Widget(active:enabled) }}\n",
        COMPONENT.replace("inout active", "inout! active"),
    );
    let mount = |source: &str| {
        let mut tree = UiTree::new();
        let mut store = DataStore::new();
        parse_blueprint(source)
            .unwrap()
            .compile(&standard_tags())
            .unwrap()
            .mount(&mut tree, &mut store, "Main", MountOptions::default())
    };
    let error = mount(&source).unwrap_err();
    assert!(error.message.contains("writable route"), "{error}");
    let issue = find(&source, INOUT);
    assert_eq!(issue.severity, Severity::Error);
    let fixed = checked(&source, &issue);
    assert!(fixed.text().contains("active <=> enabled"));
    assert!(mount(fixed.text()).is_ok());
}

#[test]
fn writing_is_not_inferred_for_a_shadow_or_an_incompatible_type() {
    let source = format!(
        "{COMPONENT}\ntemplate Main {{\n state enabled: Bool = false\n for enabled in ([false]) key (enabled) {{ Widget(active: enabled) }}\n}}\n",
    );
    assert!(proposals(&source).is_empty());
    let source = format!(
        "{COMPONENT}\ntemplate Main {{\n state enabled: Int = 1\n Widget(active: enabled)\n}}\n",
    );
    assert!(find(&source, INOUT).edits.is_empty());
}

#[test]
fn visual_noise_edit_removes_the_host_read_and_preserves_both_paint_values() {
    let source = r#"@fret(1)
extern readonly hovered: Bool = "panel.hovered"
template Main {
    box {
        style { opacity: hovered ? 0.8 : 0.4 }
    }
}
"#;
    assert!(compiler_errors(source).is_empty());
    let issue = find(source, VISUAL);
    assert_eq!(issue.confidence, FixConfidence::NeedsReview);
    assert_eq!(issue.edits.len(), 2, "{issue:?}");
    let fixed = checked(source, &issue);
    assert!(!fixed.text().contains("extern"));
    assert!(
        fixed
            .text()
            .contains("opacity: 0.4; :hover { opacity: 0.8 }")
    );
    let compiled = parse_blueprint(fixed.text())
        .unwrap()
        .compile(&standard_tags())
        .unwrap();
    assert!(compiled.manifest("Main").unwrap().read_paths.is_empty());
    let original = parse_blueprint(source)
        .unwrap()
        .compile(&standard_tags())
        .unwrap();
    let mut original_tree = UiTree::new();
    let mut original_store = DataStore::new();
    let host_path = original_store.path("panel.hovered");
    assert!(original_store.set(host_path, false.into()));
    let mut original = original
        .mount(
            &mut original_tree,
            &mut original_store,
            "Main",
            MountOptions::default(),
        )
        .unwrap();
    let original_node = original_tree.children(original.root())[0];
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mut mounted = compiled
        .mount(&mut tree, &mut store, "Main", MountOptions::default())
        .unwrap();
    let node = tree.children(mounted.root())[0];
    let opacity = |mounted: &fret_data::patch::MountedBlueprint, store: &DataStore, node| {
        mounted
            .active_prop(store, node, "opacity")
            .unwrap()
            .as_f64()
    };
    for (hovered, expected) in [(false, 0.4), (true, 0.8), (false, 0.4)] {
        let _ = original_store.set(host_path, hovered.into());
        original
            .flush(&mut original_tree, &mut original_store)
            .unwrap();
        tree.set_pseudo_state(node, PseudoState::HOVERED, hovered);
        mounted.flush(&mut tree, &mut store).unwrap();
        assert_eq!(opacity(&mounted, &store, node), Some(expected));
        assert_eq!(
            opacity(&original, &original_store, original_node),
            Some(expected)
        );
    }
}

#[test]
fn shared_visual_state_or_motion_keeps_the_domain_contract_intact() {
    let source = r#"@fret(1)
extern readonly hovered: Bool = "panel.hovered"
extern readonly animation_progress: Number = "panel.animation_progress"
extern readonly upload_progress: Number = "upload.progress"
template Main {
    box {
        opacity: hovered ? 0.8 : 0.4
        translate-x: animation_progress * 10
        text(hovered ? "Hover" : "Idle")
        text(f"{upload_progress}")
    }
}
"#;
    let diagnostics = proposals(source);
    assert_eq!(diagnostics.len(), 2, "{diagnostics:?}");
    assert!(
        diagnostics
            .iter()
            .all(|issue| issue.code == VISUAL && issue.edits.is_empty())
    );
    assert!(diagnostics[1].fix.contains("paint-only motion"));
    assert!(proposals("@fret(9)\ntemplate Main { div }").is_empty());
}
