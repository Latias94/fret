#[allow(dead_code)]
mod support;

use std::{fs, path::Path};

use fret_data::{patch::CustomTagSpec, schema::PartSpec};
use serde_json::json;
use support::{Session, at, uri};

const ENTRY: &str = include_str!("../../fret-cli/tests/fixtures/custom_control/main.fret");
const MANIFEST: &str = include_str!("../../fret-cli/tests/fixtures/custom_control/fret.toml");

fn prepare(root: &Path) -> String {
    fs::create_dir(root.join("src")).unwrap();
    fs::write(root.join("src/main.fret"), ENTRY).unwrap();
    fs::write(root.join("fret.toml"), MANIFEST).unwrap();
    const TAG: CustomTagSpec =
        CustomTagSpec::new("knob", &[]).with_parts(&[PartSpec::required("dial")]);
    let descriptor = TAG.descriptor("studio-host", 1, "studio-host.knob");
    serde_json::to_string(&descriptor).unwrap()
}

#[tokio::test]
async fn manifest_catalog_refreshes_diagnostics_and_hover() {
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path();
    let descriptor = prepare(root);
    let path = root.join("controls.fret-controls.json");
    fs::write(&path, &descriptor).unwrap();
    let file = uri(&root.join("src/main.fret"));
    let mut session = Session::new(root).await;
    session.open(&file, 1, ENTRY).await;
    let diagnostics = session.diagnostics(&file, Some(1)).await;
    assert!(diagnostics.is_empty(), "{diagnostics:?}");
    let hover = session
        .request(
            "textDocument/hover",
            at(&file, ENTRY, ENTRY.find("Knob").unwrap()),
        )
        .await;
    assert!(
        hover["contents"]["value"]
            .as_str()
            .is_some_and(|detail| detail.to_lowercase().contains("knob")),
        "{hover}"
    );

    fs::write(&path, "{").unwrap();
    session
        .notify(
            "workspace/didChangeWatchedFiles",
            json!({"changes":[{"uri":uri(&path),"type":2}]}),
        )
        .await;
    let diagnostics = session.diagnostics(&file, Some(1)).await;
    assert_eq!(diagnostics[0]["code"], "E608");
    fs::write(&path, &descriptor).unwrap();
    session
        .notify(
            "workspace/didChangeWatchedFiles",
            json!({"changes":[{"uri":uri(&path),"type":2}]}),
        )
        .await;
    assert!(session.diagnostics(&file, Some(1)).await.is_empty());
}

#[tokio::test]
async fn explicit_catalog_replaces_manifest_references_without_losing_builtins() {
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path();
    let descriptor = prepare(root);
    let override_path = root.join("override.json");
    fs::write(&override_path, descriptor).unwrap();
    let file = uri(&root.join("src/main.fret"));
    let mut session =
        Session::with_catalog(root, json!({}), json!(null), Some(override_path)).await;
    session.open(&file, 1, ENTRY).await;
    let diagnostics = session.diagnostics(&file, Some(1)).await;
    assert!(diagnostics.is_empty(), "{diagnostics:?}");
}
