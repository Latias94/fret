use fret_data::asset::{AssetBytes, AssetUri, LoadOutcome, MemoryAssetProvider, load_blueprint};
use fret_tooling::patch::{
    PatchBatch, PatchError, PatchExpect, PatchOp, PatchPresence, PatchRole, PatchSnapshot,
    PatchTarget,
};
use fret_tooling::{
    Source, catalog::TagScope, plan_patch, plan_patch_checked, sha256, standard_descriptor_catalog,
};

const ENTRY: &str = "@fret(1)\nimport \"panel.fret\" as ui\ntemplate Main { ui::Panel }\n";
const PANEL: &str =
    "@fret(1)\r\nimport \"model.fret\"\r\nexport template Panel { text(f\"Total: {total}\") }\r\n";
const MODEL: &str =
    "@fret(1)\r\n// 状态\r\nstate count: Int = 1 // keep\r\ncomputed total: Int = count\r\n";

fn snapshot(sources: [(&str, &str); 3]) -> PatchSnapshot {
    let mut snapshot = PatchSnapshot {
        entry: "main.fret".into(),
        sources: sources
            .into_iter()
            .map(|(uri, text)| (uri.to_owned(), Source::new(uri, text)))
            .collect(),
        catalog: standard_descriptor_catalog(),
        ..Default::default()
    };
    snapshot.context.package_uris = snapshot
        .sources
        .keys()
        .map(|uri| (uri.clone(), sha256(uri.as_bytes())))
        .collect();
    snapshot
}

fn local_snapshot() -> PatchSnapshot {
    let mut snapshot = snapshot([
        ("main.fret", ENTRY),
        ("panel.fret", PANEL),
        ("model.fret", MODEL),
    ]);
    snapshot.tag_scopes.insert(
        "main.fret".into(),
        TagScope {
            package: "project".into(),
            ..Default::default()
        },
    );
    snapshot
}

fn change_count(snapshot: &PatchSnapshot, document: &str) -> PatchBatch {
    PatchBatch {
        protocol: 2,
        baseline: snapshot.baseline(),
        ops: vec![PatchOp::UpdateState {
            target: PatchTarget {
                document: document.into(),
                owner: "$module".into(),
                kind: PatchRole::Module,
                site: Vec::new(),
                path: None,
                style: None,
                projection: None,
                edit_scope: None,
                batch_handle: None,
            },
            name: "count".into(),
            expect: PatchExpect {
                presence: PatchPresence::Present,
                declaration: Some("state count: Int = 1".into()),
                binding: None,
            },
            replacement: "state count: Int = 7".into(),
        }],
    }
}

#[test]
fn checked_patch_changes_only_the_transitive_source_and_preserves_trivia() {
    let snapshot = local_snapshot();
    let batch = change_count(&snapshot, "model.fret");
    let plan = plan_patch_checked(&snapshot, &batch, &[]).unwrap();
    assert!(plan.approval.is_some());
    assert!(plan.edits.keys().map(String::as_str).eq(["model.fret"]));
    assert_eq!(
        plan.drafts["model.fret"].text(),
        MODEL.replace("= 1", "= 7")
    );
    assert_eq!(snapshot.sources["model.fret"].text(), MODEL);

    let mut provider = MemoryAssetProvider::default();
    for (uri, source) in &snapshot.sources {
        let source = plan.drafts.get(uri).unwrap_or(source);
        provider
            .insert(uri, AssetBytes::Shared(source.text().as_bytes().into()))
            .unwrap();
    }
    let uri = AssetUri::new(&snapshot.entry).unwrap();
    let LoadOutcome::Ready(blueprint) = load_blueprint(&mut provider, &uri).unwrap() else {
        panic!("patched source must load");
    };
    blueprint.compile(&[]).unwrap();
}

#[test]
fn a_transitive_trivia_edit_invalidates_the_patch_baseline() {
    let mut snapshot = local_snapshot();
    let batch = change_count(&snapshot, "model.fret");
    let uri = "model.fret";
    snapshot.sources.insert(
        uri.into(),
        Source::new(uri, format!("{MODEL}// changed\r\n")),
    );
    assert!(matches!(
        plan_patch(&snapshot, &batch, None),
        Err(PatchError::Stale)
    ));
}

#[test]
fn checked_patches_resolve_package_imports_using_the_declared_boundary() {
    let entry = "@fret(1)\nimport \"@demo/skin/panel.fret\" as ui\ntemplate Main { ui::Panel }\n";
    for (package, import, model) in [
        ("@demo/skin", "model.fret", "@demo/skin/model.fret"),
        (
            "@demo/skin",
            "nested/../model.fret",
            "@demo/skin/model.fret",
        ),
    ] {
        let panel = PANEL.replace("model.fret", import);
        let mut snapshot = snapshot([
            ("main.fret", entry),
            ("@demo/skin/panel.fret", &panel),
            (model, MODEL),
        ]);
        snapshot.tag_scopes = ["@demo/skin/panel.fret", model]
            .into_iter()
            .map(|uri| {
                (
                    uri.into(),
                    TagScope {
                        package: package.into(),
                        ..Default::default()
                    },
                )
            })
            .collect();
        let batch = change_count(&snapshot, model);

        let plan = plan_patch_checked(&snapshot, &batch, &[]).unwrap();
        assert_eq!(plan.drafts[model].text(), MODEL.replace("= 1", "= 7"));

        snapshot
            .context
            .package_uris
            .insert(model.into(), sha256(b"remapped"));
        assert!(matches!(
            plan_patch_checked(&snapshot, &batch, &[]),
            Err(PatchError::Stale)
        ));
    }
}
