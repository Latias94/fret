use std::sync::Arc;

use fret_core::{NodeKind, UiTree, layout::Length};
use fret_data::{
    BlueprintNode, DataStore, NodeAddress, PatchOp, SandboxPolicy, UiBlueprint, UiValue,
    asset::{AssetBytes, AssetUri, LoadOutcome, MemoryAssetProvider, load_blueprint},
    blueprint::parse_blueprint_with_file_id,
};
use fret_tooling::patch::{PatchError, baseline_version, plan_patch, plan_patch_at_version};

fn catalog<const COUNT: usize>(sources: [(&str, &str); COUNT]) -> MemoryAssetProvider {
    let mut provider = MemoryAssetProvider::default();
    for (uri, text) in sources {
        provider
            .insert(uri, AssetBytes::Shared(Arc::from(text.as_bytes())))
            .unwrap();
    }
    provider
}

fn load(provider: &mut MemoryAssetProvider, uri: &str) -> UiBlueprint {
    match load_blueprint(provider, &AssetUri::new(uri).unwrap()).unwrap() {
        LoadOutcome::Ready(blueprint) => blueprint,
        other => panic!("expected a ready blueprint, got {other:?}"),
    }
}

fn declaration(source: &str, file_id: u32) -> BlueprintNode {
    parse_blueprint_with_file_id(source, file_id)
        .unwrap()
        .declarations
        .remove(0)
}

fn element(source: &str) -> BlueprintNode {
    declaration(&format!("template Main {{ {source}; }}"), 0)
        .children
        .remove(0)
}

fn key(name: &str) -> NodeAddress {
    NodeAddress::Key(name.into())
}

fn state(path: &str, value: i64) -> PatchOp {
    PatchOp::SetLocalState {
        path: path.into(),
        value: UiValue::I64(value),
    }
}

#[test]
fn reparses_localized_edits_to_an_import_and_its_authored_model() {
    let entry = "// entry 🧪\r\nimport \"ui/panel.fret\" as=menu // keep\r\n\r\ntemplate Main { use \"menu::Panel\"; }\r\n";
    let panel = "import \"model.fret\"\nstyle text { width /* authored */ 10; }\nexport template Panel {\n    box id=panel {\n        /- text id=discarded;\n        text id=metric value=\"{total}\";\n        text id=obsolete; // keep after removal\n    }\n}\n";
    let model = "// numbers\nstate count: int = 1 // keep\ncomputed total \"count\"\n";
    let mut provider = catalog([
        ("main.fret", entry),
        ("ui/panel.fret", panel),
        ("ui/model.fret", model),
    ]);
    let blueprint = load(&mut provider, "main.fret");
    let template = blueprint
        .declarations("template")
        .find(|node| node.exported)
        .unwrap();
    let ops = [
        PatchOp::UpdateProps {
            target: NodeAddress::SourceSpan(template.children[0].children[0].span),
            props: element("text aria-label=\"Total 名\"").entries.to_vec(),
        },
        PatchOp::UpsertNode {
            parent: key("panel"),
            node: element("text id=fresh value=\"新增\""),
        },
        PatchOp::RemoveNode {
            target: key("obsolete"),
        },
        PatchOp::UpsertStyle {
            style: declaration("style text { width 22; }", template.span.file_id),
        },
        state("menu::count", 7),
        PatchOp::SetComputed {
            path: "menu::total".into(),
            expression: "count * 2".into(),
        },
    ];

    let baseline = baseline_version(&blueprint);
    let plan = plan_patch_at_version(&blueprint, &baseline, &ops, |uri| {
        matches!(uri, "ui/panel.fret" | "ui/model.fret")
    })
    .unwrap();
    assert_eq!(plan.baseline, baseline);
    assert_eq!(
        plan.sources.keys().map(String::as_str).collect::<Vec<_>>(),
        ["ui/model.fret", "ui/panel.fret"]
    );
    assert_eq!(
        plan.sources["ui/model.fret"].text(),
        model
            .replace("= 1", "= 7")
            .replace("\"count\"", "\"count * 2\"")
    );
    assert_eq!(
        plan.sources["ui/panel.fret"].text(),
        panel
            .replace("*/ 10", "*/ 22")
            .replace(
                "value=\"{total}\";",
                "value=\"{total}\" aria-label=\"Total 名\";"
            )
            .replace(
                "        text id=obsolete; // keep after removal\n",
                "         // keep after removal\n        text id=\"fresh\" value=\"新增\"\n",
            ),
    );
    assert_eq!(
        plan.draft().source().source_snapshot(0).unwrap().bytes(),
        entry.as_bytes()
    );
    assert_eq!(load(&mut provider, "main.fret"), blueprint);

    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mounted = plan
        .draft()
        .mount(
            &mut tree,
            &mut store,
            "Main",
            None,
            &SandboxPolicy::trusted(),
        )
        .unwrap();
    let panel = tree.children(mounted.root())[0];
    let [metric, fresh] = tree.children(panel).try_into().unwrap();
    assert_eq!(tree.kind(metric), Some(&NodeKind::Text("14".into())));
    assert_eq!(tree.style(metric).unwrap().width, Length::Px(22.0));
    assert_eq!(tree.kind(fresh), Some(&NodeKind::Text("新增".into())));
}

#[test]
fn edits_a_property_alias_without_normalizing_crlf_or_slashdash() {
    let entry = concat!(
        "// 状态\r\n",
        "template  Main {\r\n",
        "\tbox  id=card  /- width=99  bg /* keep */ = \"#000000\"; // tail\r\n",
        "}\r\n",
    );
    let blueprint = load(&mut catalog([("main.fret", entry)]), "main.fret");
    let ops = [PatchOp::UpdateProps {
        target: key("card"),
        props: element("box background=(color)\"#ffffff\"")
            .entries
            .to_vec(),
    }];
    let plan = plan_patch(&blueprint, &ops, |uri| uri == "main.fret").unwrap();
    assert_eq!(
        plan.sources["main.fret"].text(),
        entry.replace(
            "bg /* keep */ = \"#000000\"",
            "background /* keep */ = (color)\"#ffffff\""
        )
    );
}

#[test]
fn converts_a_typed_state_to_computed_and_appends_a_new_definition() {
    let entry = "state count: /* type */ int /* separator */ = 1 // keep\ntemplate Main { text \"{doubled}\"; }\n";
    let blueprint = load(&mut catalog([("main.fret", entry)]), "main.fret");
    let ops = [
        PatchOp::SetComputed {
            path: "count".into(),
            expression: "2 + 3".into(),
        },
        PatchOp::SetComputed {
            path: "doubled".into(),
            expression: "count * 2".into(),
        },
    ];
    let plan = plan_patch(&blueprint, &ops, |_| true).unwrap();
    assert_eq!(
        plan.sources["main.fret"].text(),
        "computed count /* type */ type=int /* separator */  \"2 + 3\" // keep\ntemplate Main { text \"{doubled}\"; }\ncomputed \"doubled\" \"count * 2\"\n"
    );
}

#[test]
fn changing_only_a_transitive_import_invalidates_the_baseline() {
    let entry = "import \"panel.fret\"\ntemplate Main { use Panel; }\n";
    let panel = "import \"model.fret\"\nexport template Panel { text \"{count}\"; }\n";
    let mut provider = catalog([
        ("main.fret", entry),
        ("panel.fret", panel),
        ("model.fret", "state count 1\n"),
    ]);
    let baseline = baseline_version(&load(&mut provider, "main.fret"));
    provider
        .insert(
            "model.fret",
            AssetBytes::Static(b"state count 1\n// local edit\n"),
        )
        .unwrap();
    let latest = load(&mut provider, "main.fret");
    let result = plan_patch_at_version(&latest, &baseline, &[state("count", 2)], |_| {
        panic!("stale patches must not resolve writable targets")
    });
    assert!(
        matches!(result, Err(PatchError::Stale { expected, actual }) if expected == baseline && actual != baseline)
    );
    assert_eq!(load(&mut provider, "main.fret"), latest);
}

#[test]
fn rejects_read_only_targets_and_non_authored_state() {
    let entry = "import \"model.fret\"\nextern host.score i32\ntemplate Main {}\n";
    let mut provider = catalog([
        ("main.fret", entry),
        ("model.fret", "state count 1\ncomputed total \"count\"\n"),
    ]);
    let blueprint = load(&mut provider, "main.fret");
    assert!(matches!(
        plan_patch(&blueprint, &[state("count", 2)], |uri| uri == "main.fret"),
        Err(PatchError::ReadOnly(uri)) if uri == "model.fret"
    ));
    assert!(matches!(
        plan_patch(&blueprint, &[state("mock.score", 2)], |_| true),
        Err(PatchError::UnknownTarget(_))
    ));
    for path in ["host.score", "total"] {
        assert!(matches!(
            plan_patch(&blueprint, &[state(path, 2)], |_| true),
            Err(PatchError::Unsupported(_))
        ));
    }
    assert_eq!(load(&mut provider, "main.fret"), blueprint);
    assert!(
        plan_patch(&blueprint, &[state("count", 1)], |_| true)
            .unwrap()
            .sources
            .is_empty()
    );
}

#[test]
fn rejects_ambiguous_keys_canonical_properties_and_selectors() {
    let entry = concat!(
        "style text { width 10; }\nstyle text { height 10; }\n",
        "template Main { text id=shared; box id=card bg=\"#000000\" background=\"#ffffff\"; }\n",
        "template Peer { text id=shared; }\n",
    );
    let blueprint = load(&mut catalog([("main.fret", entry)]), "main.fret");
    for op in [
        PatchOp::RemoveNode {
            target: key("shared"),
        },
        PatchOp::UpdateProps {
            target: key("card"),
            props: element("box bg=\"#ff0000\"").entries.to_vec(),
        },
        PatchOp::UpsertStyle {
            style: declaration("style text { width 22; }", 0),
        },
    ] {
        assert!(matches!(
            plan_patch(&blueprint, &[op], |_| true),
            Err(PatchError::AmbiguousTarget(_))
        ));
    }
}

#[test]
fn rejects_changes_to_an_unaddressed_projection_of_the_same_source() {
    let entry = "import \"model.fret\" as=one\nimport \"model.fret\" as=two\ntemplate Main {}\n";
    let mut provider = catalog([("main.fret", entry), ("model.fret", "state count 1\n")]);
    let blueprint = load(&mut provider, "main.fret");
    assert!(
        matches!(plan_patch(&blueprint, &[state("one::count", 2)], |_| true), Err(PatchError::MeaningChanged(projection)) if projection.contains("two"))
    );
    assert_eq!(load(&mut provider, "main.fret"), blueprint);

    let plan = plan_patch(
        &blueprint,
        &[state("one::count", 2), state("two::count", 2)],
        |uri| uri == "model.fret",
    )
    .unwrap();
    assert_eq!(plan.sources.len(), 1);
    assert_eq!(plan.sources["model.fret"].text(), "state count 2\n");
}

#[test]
fn replaces_a_keyed_node_without_rewriting_its_block_trivia() {
    let entry = concat!(
        "template Main {\n",
        "    box id=section {\n",
        "        text id=swap /* header */ {\n",
        "            /- text id=hidden; // keep inactive\n",
        "            text id=inner value=\"old\"; // keep active\n",
        "        }\n",
        "    }\n",
        "}\n",
    );
    let blueprint = load(&mut catalog([("main.fret", entry)]), "main.fret");
    let ops = [PatchOp::UpsertNode {
        parent: key("section"),
        node: element("box id=swap width=42 { text id=inner value=\"new\"; }"),
    }];
    let plan = plan_patch(&blueprint, &ops, |_| true).unwrap();
    assert_eq!(
        plan.sources["main.fret"].text(),
        entry
            .replace("text id=swap", "box id=swap width=42")
            .replace("\"old\"", "\"new\"")
    );
}

#[test]
fn rejects_overlapping_operations_and_invalid_computed_expressions() {
    let entry = "template Main { box id=parent { text id=child; } }\n";
    let mut provider = catalog([("main.fret", entry)]);
    let blueprint = load(&mut provider, "main.fret");
    let conflicting = [
        PatchOp::RemoveNode {
            target: key("parent"),
        },
        PatchOp::UpdateProps {
            target: key("child"),
            props: element("text value=updated").entries.to_vec(),
        },
    ];
    assert!(matches!(
        plan_patch(&blueprint, &conflicting, |_| true),
        Err(PatchError::Conflict(_))
    ));
    let invalid = [PatchOp::SetComputed {
        path: "total".into(),
        expression: "1 +".into(),
    }];
    assert!(matches!(
        plan_patch(&blueprint, &invalid, |_| true),
        Err(PatchError::Blueprint(_))
    ));
    assert_eq!(load(&mut provider, "main.fret"), blueprint);
}
