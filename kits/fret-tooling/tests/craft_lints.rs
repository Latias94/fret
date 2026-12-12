use fret_data::{
    DataStore,
    patch::CustomTagSpec,
    runtime::{BundleMountOptions, FretBundle},
    schema::PartSpec,
};
use fret_tooling::{
    DocumentIndex, Severity,
    catalog::{ProjectCatalog, TagScope},
    source_diagnostics,
};

#[test]
fn wrapped_controls_resolve_against_the_project_catalog() {
    let source = "@fret(1)\nexport component Face() wraps headless::StudioKnob { row }\n";
    let index = DocumentIndex::new("face.fret", source);
    let standard = ProjectCatalog::default();
    let issues = source_diagnostics(&index, standard.descriptors(), &TagScope::default());
    let error = issues
        .into_iter()
        .find(|item| item.severity == Severity::Error)
        .unwrap()
        .into_diagnostic();
    assert_eq!(error.code, "descriptor.unknown-controller");
    assert_eq!(
        &source[error.span.start..error.span.end],
        "headless::StudioKnob"
    );

    let custom = fret_data::patch::CustomTagSpec::new("studio_knob", &[])
        .descriptor("studio", 1, "studio.knob")
        .canonical_json();
    let catalog =
        ProjectCatalog::load(None, Some("controls.json".as_ref()), |_| Ok(custom.clone())).unwrap();
    assert!(source_diagnostics(&index, catalog.descriptors(), &TagScope::default()).is_empty());
}

#[test]
fn collection_part_key_diagnostic_defers_projected_result_rows() {
    let catalog = ProjectCatalog::default();
    for (content, expects_error) in [
        (r#"text("Authored") as part option"#, true),
        (r#"slot results { text("") as part option }"#, false),
        (
            r#"text("Authored", item_key: "first") as part option"#,
            false,
        ),
    ] {
        let source = format!(
            "@fret(1)\nexport component Palette() wraps headless::CommandPalette {{\n    col {{\n        text_input as part input\n        col as part content {{ {content} }}\n    }}\n}}\n"
        );
        let index = DocumentIndex::new("palette.fret", &source);
        let diagnostics = source_diagnostics(&index, catalog.descriptors(), &TagScope::default());
        assert_eq!(
            diagnostics
                .iter()
                .any(|item| item.code.as_str() == "descriptor.missing-part-key"),
            expects_error,
            "{source}\n{diagnostics:?}"
        );
    }
}

#[test]
fn catalog_part_contract_matches_admission_with_the_hosts_tag() {
    use std::path::Path;

    const TAG: CustomTagSpec =
        CustomTagSpec::new("studio_knob", &[]).with_parts(&[PartSpec::required("dial")]);
    let descriptor = TAG.descriptor("studio", 1, "studio.knob").canonical_json();
    let catalog = ProjectCatalog::load(None, Some("controls.json".as_ref()), |_| {
        Ok(descriptor.clone())
    })
    .unwrap();

    for (part, valid) in [
        (
            "box &dial(w: 12dp, h: 12dp) as export part dial: Skin<Paint>",
            true,
        ),
        ("box &dial", false),
    ] {
        let source = format!(
            "@fret(1)\nexport component Main() wraps headless::StudioKnob {{ row &knob {{ {part} }} }}\n"
        );
        let bundle = FretBundle::compile_single_module(&source).unwrap();
        let mut tree = fret_core::UiTree::default();
        let mut store = DataStore::default();
        let result = bundle.mount(
            "Main",
            &mut tree,
            &mut store,
            BundleMountOptions {
                tags: &[TAG],
                ..BundleMountOptions::default()
            },
        );
        let mut fs = fret_compiler::MemoryPackageFs::new();
        fs.insert_text(
            "app/fret.toml",
            "[package]\nname='app'\nversion='1.0.0'\nrole='app'\nentry='src/main.fret'\n",
        );
        fs.insert_text("app/src/main.fret", &source);
        let root = Path::new("app");
        let project = fret_tooling::project::compile_project(
            &catalog.package_files(&fs, root),
            root,
            |path| path.display().to_string(),
        )
        .unwrap();
        if valid {
            let mounted = result.unwrap();
            assert_eq!(
                mounted.tag(mounted.named_node("knob").unwrap()),
                Some("studio_knob")
            );
            assert!(project.diagnostics.is_empty(), "{:?}", project.diagnostics);
            let mut tree = fret_core::UiTree::default();
            let mut store = DataStore::default();
            let mounted = project
                .bundle
                .unwrap()
                .mount(
                    "Main",
                    &mut tree,
                    &mut store,
                    BundleMountOptions {
                        tags: &[TAG],
                        ..BundleMountOptions::default()
                    },
                )
                .unwrap();
            assert_eq!(
                mounted.tag(mounted.named_node("knob").unwrap()),
                Some("studio_knob")
            );
        } else {
            assert!(result.is_err(), "missing dial must reject the mount");
            assert!(project.bundle.is_none());
            assert!(
                project.diagnostics.iter().any(|item| {
                    item.severity == Severity::Error
                        && item.message == "`studio_knob` requires part `dial`"
                }),
                "{:?}",
                project.diagnostics
            );
        }
    }

    // Even when an unrelated `if` branch defers static catalog part checking,
    // instantiated descriptor anatomy validation must still catch missing required parts
    // using the borrowed `ProjectCatalog::descriptors()` without leaking runtime tags.
    let deferred_missing = "@fret(1)\nextern show_note: Bool = \"note\"\nexport component Main() wraps headless::StudioKnob { row &knob { if show_note { box &note } } }\n";
    let mut fs = fret_compiler::MemoryPackageFs::new();
    fs.insert_text(
        "app/fret.toml",
        "[package]\nname='app'\nversion='1.0.0'\nrole='app'\nentry='src/main.fret'\n",
    );
    fs.insert_text("app/src/main.fret", deferred_missing);
    let root = Path::new("app");
    let project =
        fret_tooling::project::compile_project(&catalog.package_files(&fs, root), root, |path| {
            path.display().to_string()
        })
        .unwrap();
    let bundle = project.bundle.expect("deferred component compiles");
    let mut tree = fret_core::UiTree::default();
    let mut store = DataStore::default();
    let mounted = bundle
        .mount(
            "Main",
            &mut tree,
            &mut store,
            BundleMountOptions {
                tags: catalog.tags(),
                ..BundleMountOptions::default()
            },
        )
        .unwrap();
    let err = mounted
        .validate_descriptor_parts(catalog.descriptors())
        .unwrap_err();
    assert_eq!(err, "`studio_knob` requires part `dial`");
}
