use super::*;
use fret_data::{
    hot_reload::{LiveBlueprint, ReloadOutcome},
    parse_blueprint,
};

const STACK_BYTES: usize = 2 * 1024 * 1024;
const CHILD: &str = "FRET_WORKBENCH_STACK_CHILD";
const DUPLICATE_KEYS: &str = "\nfor row in (stack_rows) key (row.self) { text { value: row; } }\n";

#[test]
fn workbench_and_deep_blueprint_fit_a_two_mib_stack() -> Result<()> {
    if std::env::var_os(CHILD).is_some() {
        std::thread::Builder::new()
            .stack_size(STACK_BYTES)
            .spawn(|| -> std::result::Result<(), String> {
                check_max_depth().map_err(|error| error.to_string())?;
                check_workbench().map_err(|error| error.to_string())
            })?
            .join()
            .unwrap()?;
        return Ok(());
    }

    let result = std::process::Command::new(std::env::current_exe()?)
        .args([
            "--exact",
            "native::stack_gate::workbench_and_deep_blueprint_fit_a_two_mib_stack",
            "--nocapture",
        ])
        .env(CHILD, "1")
        .output()?;
    let stdout = String::from_utf8_lossy(&result.stdout);
    assert!(
        result.status.success()
            && stdout.contains("2 MiB stack: max-depth teardown complete")
            && stdout.contains("2 MiB stack: workbench mount/reload/rollback/drop complete"),
        "child exited with {}\n{stdout}\n{}",
        result.status,
        String::from_utf8_lossy(&result.stderr)
    );
    print!("{stdout}");
    Ok(())
}

fn check_workbench() -> Result<()> {
    const SOURCE: &str = include_str!("../../../../examples/editor.fret");
    let mut text = editor_fonts(false);
    let (mut editor, mut ui, console, preview) = Editor::new(&mut text)?;
    let viewport = editor.workspace.viewport;
    let workspace = ui.tree.children(ui.root)[0];
    let original = ui.tree.style(workspace).unwrap().background;

    let source = SOURCE.replace("bg: $(surface.frame)", "bg: #102030");
    let uri = AssetUri::new("editor.fret")?;
    let mut assets =
        CompositeAssetProvider::new(MemoryAssetProvider::default(), BuiltinAssetProvider::new())?;
    assets
        .primary_mut()
        .insert(uri.as_str(), AssetBytes::Shared(source.as_bytes().into()))?;
    let mut live = LiveBlueprint::new(uri.clone(), &load_editor_sources()?.0);
    eprintln!("2 MiB stack: reloading editor workbench");
    assert_eq!(
        live.reload(
            &mut assets,
            &mut ui.tree,
            ui.root,
            &mut ui.store,
            &mut editor.workspace.mount
        )?,
        ReloadOutcome::Applied
    );
    ui.flush_with_mount_deltas(&mut text, [&mut editor.workspace.mount], |_, _, _, _| {})?;
    ui.layout(screen(SIZE), &mut text);
    let reloaded = ui.tree.style(workspace).unwrap().background;
    assert_ne!(reloaded, original);
    assert_eq!(find(&ui, "viewport")?, viewport);
    let bounds = ui.tree.bounds(viewport).unwrap();

    let mut rejected = source.replace("#102030", "#304050");
    let console_start = rejected.find("template EditorConsole {").unwrap();
    let workspace_end = rejected[..console_start].rfind('}').unwrap();
    rejected.insert_str(workspace_end, DUPLICATE_KEYS);
    install_duplicate_keys(&mut ui.store);
    assets.primary_mut().insert(
        uri.as_str(),
        AssetBytes::Shared(rejected.into_bytes().into()),
    )?;
    eprintln!("2 MiB stack: rolling back editor workbench");
    let error = live
        .reload(
            &mut assets,
            &mut ui.tree,
            ui.root,
            &mut ui.store,
            &mut editor.workspace.mount,
        )
        .unwrap_err();
    assert!(error.to_string().contains("duplicate"), "{error}");
    live.clear_banner(&mut ui.tree);
    ui.layout(screen(SIZE), &mut text);
    assert_eq!(find(&ui, "viewport")?, viewport);
    assert_eq!(ui.tree.bounds(viewport), Some(bounds));
    assert_eq!(ui.tree.style(workspace).unwrap().background, reloaded);
    let nodes = ui.tree.len() + console.tree.len() + preview.tree.len();
    drop((editor, ui, console, preview));
    println!("2 MiB stack: workbench mount/reload/rollback/drop complete ({nodes} nodes)");
    Ok(())
}

fn check_max_depth() -> Result<()> {
    let source = |depth: usize| {
        format!(
            "@fret(1)\ntemplate Main {{ {} text {{ key: \"deep\"; value: \"old\"; }} {} }}",
            "box {\n".repeat(depth),
            "}\n".repeat(depth),
        )
    };
    let (depth, blueprint) = (60..=128)
        .rev()
        .find_map(|depth| {
            parse_blueprint(&source(depth))
                .ok()
                .map(|blueprint| (depth, blueprint))
        })
        .expect("max-depth blueprint");
    let error = parse_blueprint(&source(depth + 1)).unwrap_err();
    assert!(error.to_string().contains("depth"), "{error}");
    let mut text = editor_fonts(false);
    eprintln!("2 MiB stack: mounting {depth} nested boxes");
    let (mut ui, mut mount) = mount_surface(blueprint, "Main", DataStore::new(), &mut text)?;
    let leaf = find(&ui, "deep")?;
    let reloaded = source(depth).replace("\"old\"", "\"new\"");
    eprintln!("2 MiB stack: reloading max-depth blueprint");
    fret_data::patch::patch_blueprint(
        &mut ui.tree,
        &mut ui.store,
        &mut mount,
        parse_blueprint(&reloaded)?,
    )?;
    assert_eq!(ui.tree.kind(leaf), Some(&NodeKind::Text("new".into())));

    install_duplicate_keys(&mut ui.store);
    let mut rejected = reloaded.replace("\"new\"", "\"rejected\"");
    rejected.insert_str(rejected.rfind('}').unwrap(), DUPLICATE_KEYS);
    eprintln!("2 MiB stack: rolling back max-depth blueprint");
    let error = fret_data::patch::patch_blueprint(
        &mut ui.tree,
        &mut ui.store,
        &mut mount,
        parse_blueprint(&rejected)?,
    )
    .unwrap_err();
    assert!(error.to_string().contains("duplicate"), "{error}");
    assert_eq!(find(&ui, "deep")?, leaf);
    assert_eq!(ui.tree.kind(leaf), Some(&NodeKind::Text("new".into())));
    assert!(
        mount
            .unmount(&mut ui.tree, &mut ui.store)
            .removed
            .contains(&leaf)
    );
    drop((mount, ui));
    println!("2 MiB stack: max-depth teardown complete ({depth} nested boxes)");
    Ok(())
}

fn install_duplicate_keys(store: &mut DataStore) {
    let path = store.path("stack_rows");
    assert!(store.set(path, vec![1_i64.into(), 1_i64.into()].into()));
}
