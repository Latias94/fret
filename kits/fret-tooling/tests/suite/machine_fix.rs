use std::collections::BTreeMap;

use fret_core::{PseudoState, UiTree};
use fret_data::{
    DataStore, PathOrigin,
    asset::{AssetBytes, AssetUri, LoadOutcome, MemoryAssetProvider, load_blueprint},
    parse_blueprint,
    patch::MountOptions,
};
use fret_tooling::{
    Applicability, DocumentIndex, Severity, Source, SourceOverlay, apply_fixes,
    catalog::{ProjectCatalog, TagScope},
    check_blueprint, check_error,
    machine_fix::{
        FixConfidence, MACHINE_FIX_SCHEMA_VERSION, MachineFixDiagnostic, machine_fix_diagnostics,
    },
    semantic::Projection,
    standard_descriptor_catalog,
};

const URI: &str = "project/main.fret";
const LOCAL_WRITER: &str = "@fret(1)\r\n// résumé 🦊\r\nexport component Main() {\r\n    state enabled: Bool = false\r\n    toggle &control(value: enabled) { frame as export part trigger }\r\n}\r\n";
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
        let mut diagnostics =
            check_blueprint(&blueprint, &mut provider, ProjectCatalog::default().tags()).1;
        let index = DocumentIndex::new(uri.as_str(), source.text());
        diagnostics.extend(
            source_diagnostics(&index, &standard_descriptor_catalog(), &TagScope::default())
                .into_iter()
                .map(|item| item.into_diagnostic()),
        );
        diagnostics
    };
    let source = Source::new(
        URI,
        "@fret(1)\nexport component Main() { let value /* keep */ = 2; row }\n",
    );
    let diagnostics = inspect(&source);
    let issue = diagnostics
        .iter()
        .find(|issue| issue.code == "unused_binding")
        .unwrap_or_else(|| panic!("missing unused binding diagnostic: {diagnostics:?}"));
    assert_eq!(issue.applicability, Some(Applicability::MachineApplicable));
    let fixed = apply_fixes(&source, std::slice::from_ref(issue)).unwrap();
    assert_eq!(
        fixed.text(),
        source
            .text()
            .replace("value /* keep */", "_value /* keep */")
    );
    assert!(
        inspect(&fixed)
            .iter()
            .all(|issue| issue.code != "unused_binding" && issue.severity != Severity::Error)
    );
}

fn compiler_errors(source: &str) -> Vec<String> {
    let catalog = ProjectCatalog::default();
    let tags = catalog.tags();
    let diagnostics = match parse_blueprint(source) {
        Ok(blueprint) => {
            check_blueprint(
                &blueprint,
                &mut MemoryAssetProvider::new(Default::default()),
                tags,
            )
            .1
        }
        Err(error) => check_error(&error, URI, tags),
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
fn machine_wire_pins_exact_versions_and_marks_review_edits() {
    let source = LOCAL_WRITER;
    let issue = find(source, INOUT);
    let wire = serde_json::to_value(&issue).unwrap();
    assert_eq!(MACHINE_FIX_SCHEMA_VERSION, 1);
    assert_eq!(wire["uri"], URI);
    assert_eq!(wire["confidence"], "needs_review");
    assert_eq!(wire["version"], Source::new(URI, source).version());
    assert_eq!(wire["edits"][0]["replacement"], " <=>");
    assert!(wire["span"]["start"].as_u64().unwrap() < wire["span"]["end"].as_u64().unwrap());
    let diagnostic = issue.into_diagnostic();
    assert_eq!(
        diagnostic.applicability,
        Some(Applicability::MaybeIncorrect)
    );
    assert_eq!(diagnostic.line, 5);
    let source = Source::new(URI, source);
    assert_eq!(apply_fixes(&source, &[diagnostic]).unwrap(), source);
}

#[test]
fn validation_rejection_returns_an_advisory_without_edits() {
    let index = DocumentIndex::new(URI, LOCAL_WRITER);
    let issues = machine_fix_diagnostics(
        &Projection {
            index: &index,
            imports: Default::default(),
        },
        &[],
        &standard_descriptor_catalog(),
        &TagScope::default(),
        |candidate| {
            assert!(candidate.text().contains("value <=> enabled"));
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
    let source = LOCAL_WRITER;
    assert!(compiler_errors(source).is_empty());
    let issue = find(source, INOUT);
    assert_eq!(issue.severity, Severity::Warning);
    assert_eq!(issue.confidence, FixConfidence::NeedsReview);
    assert_eq!(issue.edits.len(), 1);
    assert_eq!(&source[issue.span.start..issue.span.end], ":");
    let fixed = checked(source, &issue);
    assert!(fixed.text().contains("value <=> enabled"));
    let inspect = |text| {
        let compiled = parse_blueprint(text)
            .unwrap()
            .compile(ProjectCatalog::default().tags())
            .unwrap();
        let mut tree = UiTree::new();
        let mut store = DataStore::new();
        let mount = compiled
            .mount(&mut tree, &mut store, "Main", MountOptions::default())
            .unwrap();
        let control = mount.named_node("control").unwrap();
        let writer_origin = mount.write_binding(control, "value").and_then(|binding| {
            assert_eq!(
                store
                    .get(binding.path)
                    .and_then(fret_core::UiValue::as_bool),
                Some(false)
            );
            store.origin(binding.path)
        });
        (compiled.manifest("Main").unwrap().actions, writer_origin)
    };
    let (before_actions, before_writer) = inspect(source);
    let (after_actions, after_writer) = inspect(fixed.text());
    assert_eq!(before_writer, None);
    assert_eq!(after_writer, Some(PathOrigin::Local));
    assert_eq!(before_actions, after_actions);

    let controlled = source.replace(
        "frame as export part trigger",
        "on change(next) => set enabled = next; frame as export part trigger",
    );
    let explicit = source.replace("value: enabled", "value: enabled, disabled: true");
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
export component Widget(inout active: Bool = false) {
    event change(Bool)
    event activate()
    toggle(value <=>? active) {
        on change(next) => emit self::change(next)
        frame as part trigger
    }
}
"#;

#[test]
fn wrapper_change_handler_suppresses_automatic_forwarding() {
    let source = r#"@fret(1)
export component Wrapper(inout active: Bool = false) {
    toggle(value: active) {
        on change(next) => set active = next
        frame as part trigger
    }
}
"#;
    let diagnostics = |text| {
        fret_tooling::source_diagnostics(
            &DocumentIndex::new(URI, text),
            &standard_descriptor_catalog(),
            &TagScope::default(),
        )
    };
    let without_handler = source.replace("        on change(next) => set active = next\n", "");
    let forwarding = |issue: &fret_tooling::diagnostics::SourceDiagnostic| {
        issue.code.as_str() == "authoring.missing-inout-forwarding"
    };
    assert!(diagnostics(&without_handler).iter().any(forwarding));
    assert!(!diagnostics(source).iter().any(forwarding));
    assert!(!proposals(source).iter().any(|issue| issue.code == INOUT));
}

#[test]
fn resolved_component_request_is_not_confused_with_an_unrelated_handler() {
    const BARREL: &str = "@fret(1)\nexport import \"./widget.fret\"\n";
    const ALIASED_BARREL: &str = "@fret(1)\nexport import \"./index.fret\" as inner\n";
    const ENTRY: &str = r#"@fret(1)
import "FILE.fret" as ui
action beep() = "app.beep"
export component Main() {
    state enabled: Bool = false
    ui::CALL(active: enabled) { on activate => emit beep() }
}
"#;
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
            imports: [("./widget.fret".into(), widget.uri().into())].into(),
        },
        Projection {
            index: &aliased,
            imports: [("./index.fret".into(), barrel.uri().into())].into(),
        },
    ];
    let catalog = ProjectCatalog::default();
    let tags = catalog.tags();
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
            Ok(LoadOutcome::Ready(blueprint)) => check_blueprint(&blueprint, &mut overlay, tags)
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
        let entry = ENTRY
            .replace("FILE.fret", &format!("./{import}"))
            .replace("CALL", call);
        let collect = |source: &str| {
            let index = DocumentIndex::new(URI, source);
            let projection = Projection {
                index: &index,
                imports: [(format!("./{import}"), format!("project/{import}"))].into(),
            };
            machine_fix_diagnostics(
                &projection,
                &documents,
                catalog.descriptors(),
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
fn required_inout_repairs_a_missing_writer_before_compilation() {
    let source = format!(
        "{}\nexport component Main() {{ state enabled: Bool = false; Widget(active:enabled) }}\n",
        COMPONENT
            .replace("inout active: Bool = false", "inout! active: Bool")
            .replace("<=>? active", "<=> active"),
    );
    assert!(
        compiler_errors(&source)
            .iter()
            .any(|error| error.contains("E407"))
    );
    let issue = find(&source, INOUT);
    assert_eq!(issue.severity, Severity::Error);
    let fixed = checked(&source, &issue);
    assert!(fixed.text().contains("active <=> enabled"));
}

#[test]
fn writing_is_not_inferred_for_a_shadow_or_an_incompatible_type() {
    let source = format!(
        "{COMPONENT}\nexport component Main() {{\n state enabled: Bool = false\n for enabled in [false] key enabled {{ Widget(active: enabled) }}\n}}\n",
    );
    assert!(proposals(&source).is_empty());
    let source = format!(
        "{COMPONENT}\nexport component Main() {{\n state enabled: Int = 1\n Widget(active: enabled)\n}}\n",
    );
    assert!(find(&source, INOUT).edits.is_empty());
}

#[test]
fn visual_noise_edit_removes_the_host_read_and_preserves_both_paint_values() {
    let source = r#"@fret(1)
extern readonly hovered: Bool = "panel.hovered"
export component Main() {
    row &panel(opacity: hovered ? 0.8 : 0.4)
}
"#;
    assert!(compiler_errors(source).is_empty());
    let issue = find(source, VISUAL);
    assert_eq!(issue.confidence, FixConfidence::NeedsReview);
    assert_eq!(issue.edits.len(), 3, "{issue:?}");
    let fixed = checked(source, &issue);
    assert!(!fixed.text().contains("extern"));
    assert!(
        fixed
            .text()
            .contains("opacity: 0.4) { when .hover { opacity: 0.8 } }")
    );
    let compiled = parse_blueprint(fixed.text())
        .unwrap()
        .compile(ProjectCatalog::default().tags())
        .unwrap();
    assert!(compiled.manifest("Main").unwrap().read_paths.is_empty());
    let original = parse_blueprint(source)
        .unwrap()
        .compile(ProjectCatalog::default().tags())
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
    let original_node = original.named_node("panel").unwrap();
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mut mounted = compiled
        .mount(&mut tree, &mut store, "Main", MountOptions::default())
        .unwrap();
    let node = mounted.named_node("panel").unwrap();
    for (hovered, expected) in [(false, 0.4), (true, 0.8), (false, 0.4)] {
        let _ = original_store.set(host_path, hovered.into());
        original
            .flush(&mut original_tree, &mut original_store)
            .unwrap();
        tree.set_pseudo_state(node, PseudoState::HOVERED, hovered);
        mounted.flush(&mut tree, &mut store).unwrap();
        assert!((tree.style(node).unwrap().opacity - expected).abs() < 1e-6);
        assert!((original_tree.style(original_node).unwrap().opacity - expected).abs() < 1e-6);
    }
}

#[test]
fn shared_visual_state_or_motion_keeps_the_domain_contract_intact() {
    let source = r#"@fret(1)
extern readonly hovered: Bool = "panel.hovered"
extern readonly animation_progress: Number = "panel.animation_progress"
extern readonly upload_progress: Number = "upload.progress"
export component Main() {
    row(opacity: hovered ? 0.8 : 0.4) {
        row(opacity: ratio(animation_progress))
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
    assert!(proposals("@fret(9)\nexport component Main() { row }").is_empty());
}
