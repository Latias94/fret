use fret_data::asset::{AssetBytes, AssetUri, LoadOutcome, MemoryAssetProvider, load_blueprint};
use fret_tooling::native::patch::{
    NativePatchBatch, NativePatchError, NativePatchOp, NativePatchSnapshot, PatchExpect,
    PatchPresence, PatchRole, PatchTarget,
};
use fret_tooling::{
    Source,
    native::{plan_native_patch, plan_native_patch_checked, standard_descriptor_catalog},
};

const ENTRY: &str = "@fret(1)\nimport \"panel.fret\" as ui\ntemplate Main { ui::Panel }\n";
const PANEL: &str =
    "@fret(1)\r\nimport \"model.fret\"\r\nexport template Panel { text(f\"Total: {total}\") }\r\n";
const MODEL: &str =
    "@fret(1)\r\n// 状态\r\nstate count: Int = 1 // keep\r\ncomputed total: Int = count\r\n";

fn snapshot() -> NativePatchSnapshot {
    NativePatchSnapshot {
        entry: "main.fret".into(),
        sources: [
            ("main.fret", ENTRY),
            ("panel.fret", PANEL),
            ("model.fret", MODEL),
        ]
        .into_iter()
        .map(|(uri, text)| (uri.to_owned(), Source::new(uri, text)))
        .collect(),
        catalog: standard_descriptor_catalog(),
        ..Default::default()
    }
}

fn change_count(snapshot: &NativePatchSnapshot) -> NativePatchBatch {
    NativePatchBatch {
        protocol: 2,
        baseline: snapshot.baseline(),
        ops: vec![NativePatchOp::UpdateState {
            target: PatchTarget {
                document: "model.fret".into(),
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
    let snapshot = snapshot();
    let batch = change_count(&snapshot);
    let plan = plan_native_patch_checked(&snapshot, &batch, &[]).unwrap();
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
    assert!(blueprint.native);
    blueprint.compile(&[]).unwrap();
}

#[test]
fn a_transitive_trivia_edit_invalidates_the_native_patch_baseline() {
    let mut snapshot = snapshot();
    let batch = change_count(&snapshot);
    let uri = "model.fret";
    snapshot.sources.insert(
        uri.into(),
        Source::new(uri, format!("{MODEL}// changed\r\n")),
    );
    assert!(matches!(
        plan_native_patch(&snapshot, &batch, None),
        Err(NativePatchError::Stale)
    ));
}
