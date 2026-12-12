use std::{fs, path::Path};

use fret_core::{
    ChangeSource, EventKind, UiAction, UiTree,
    layout::{LayoutPass, ViewportMetrics},
    text::TextLayoutCache,
};
use fret_data::{DataStore, UiBlueprint, patch::MountOptions};
use fret_devtools::actions;

const APP: &str = r#"@fret(1)
import { DevTools } from "@fret_ui/studio/components/devtools.fret"
import { studio_dark } from "@fret_ui/studio/themes/dark.fret"

action pick() = "fret.devtools.pick"

export component Panel() {
    state open_details: Bool = true
    state view: RowKey? = 1u64

    col(w: 520dp, h: 360dp) @theme(apply: studio_dark) {
        DevTools(
            view <=> view,
            accessibility: open_details ? [{ id: 1u64, cells: [{ id: 1u64, label: "Role" }, { id: 2u64, label: "Box" }] }] : [],
        ) {
            on pick => {
                set open_details = !open_details
                emit pick()
            }
        }
    }
}
"#;

fn package_files(workspace: &Path, directory: &Path, files: &mut Vec<(String, Vec<u8>)>) {
    for entry in fs::read_dir(directory).unwrap() {
        let entry = entry.unwrap();
        let path = entry.path();
        if entry.file_type().unwrap().is_dir() {
            package_files(workspace, &path, files);
        } else if path.file_name().is_some_and(|name| name == "fret.toml")
            || path
                .extension()
                .is_some_and(|ext| matches!(ext.to_str(), Some("fret" | "svg" | "ftl" | "wav")))
        {
            let relative = path.strip_prefix(workspace).unwrap().to_str().unwrap();
            files.push((relative.replace('\\', "/"), fs::read(path).unwrap()));
        }
    }
}

#[test]
fn linked_studio_skin_routes_pick_and_projects_accessibility_and_view_ports() {
    let workspace = Path::new(concat!(env!("CARGO_MANIFEST_DIR"), "/../.."));
    let mut files = vec![
        ("panel/src/main.fret".into(), APP.as_bytes().to_vec()),
        (
            "panel/fret.toml".into(),
            br#"
[package]
name = "devtools_studio_test"
version = "1.0.0"
role = "app"
entry = "src/main.fret"

[dependencies]
"@fret_ui/studio" = { path = "../registries/fret-ui-studio" }
"#
            .to_vec(),
        ),
    ];
    for package in ["registries/fret-ui-studio", "registries/fret-ui-icons"] {
        package_files(workspace, &workspace.join(package), &mut files);
    }
    files.sort_unstable_by(|left, right| left.0.cmp(&right.0));

    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mut mount = UiBlueprint::from_package_files("panel", files)
        .unwrap()
        .compile(&[])
        .unwrap()
        .mount(
            &mut tree,
            &mut store,
            "Panel",
            MountOptions {
                track_changes: true,
                ..Default::default()
            },
        )
        .unwrap();
    let mut text = TextLayoutCache::default();
    let font = fs::read(workspace.join("registries/fret-ui-app/fonts/InterVariable.ttf")).unwrap();
    text.register_font_bytes(&font);
    let mut layout = |tree: &mut UiTree| {
        tree.layout(
            LayoutPass::new(ViewportMetrics::new([520.0, 360.0])).with_text(&mut text, 1.0),
        );
    };
    let semantic_node = |mount: &fret_data::patch::MountedBlueprint, tree: &UiTree, label: &str| {
        mount.live_nodes().find(|&node| {
            tree.eligibility(node).is_painted()
                && tree
                    .semantic_node(node)
                    .is_some_and(|semantic| semantic.label.as_deref() == Some(label))
        })
    };
    layout(&mut tree);
    let pick = semantic_node(&mount, &tree, "Pick an element").unwrap();
    let details = mount
        .live_nodes()
        .find(|&node| {
            mount.part(node) == Some("accessibility_details")
                && tree
                    .semantic_node(node)
                    .is_some_and(|semantic| semantic.label.as_deref() == Some("Accessibility"))
        })
        .unwrap();
    assert!(
        tree.bounds(details)
            .is_some_and(|bounds| bounds.height > 0.0)
    );
    assert!(mount.live_nodes().any(|node| {
        tree.text_content(node)
            .is_some_and(|content| content.as_str() == "Box")
            && tree.eligibility(node).is_painted()
    }));

    assert!(tree.trigger(pick, &EventKind::named("press"), ChangeSource::Mouse));
    let emitted: Vec<_> = store
        .publish_frame(&mut tree, [&mut mount])
        .unwrap()
        .into_actions()
        .collect();
    let [UiAction::Trigger { action, .. }] = emitted.as_slice() else {
        panic!("expected Studio's pick action, got {emitted:?}");
    };
    assert_eq!(Some(*action), mount.host_action(actions::PICK));
    assert!(!tree.eligibility(details).is_painted());

    let view = mount.state_path(None, "view").unwrap();
    assert!(store.set(view, 5u64.into()));
    mount.flush(&mut tree, &mut store).unwrap();
    layout(&mut tree);
    assert!(semantic_node(&mount, &tree, "Performance metrics").is_some());
    assert!(semantic_node(&mount, &tree, "Performance history").is_some());
}
