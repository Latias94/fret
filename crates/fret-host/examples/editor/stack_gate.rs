use super::*;
use fret_data::parse_blueprint;

const STACK_BYTES: usize = 2 * 1024 * 1024;
const CHILD: &str = "FRET_WORKBENCH_STACK_CHILD";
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
    let workspace = ui.tree.children(ui.tree.children(ui.root)[0])[0];
    let original = ui.tree.style(workspace).unwrap().background;

    let source = SOURCE.replace("bg: $Studio.surface.frame", "bg: #102030");
    eprintln!("2 MiB stack: reloading editor workbench");
    ui.controls.reload(
        &mut ui.tree,
        &mut ui.store,
        &mut editor.workspace.mount,
        compile_editor(&source)?,
    )?;
    ui.flush_with_mount_deltas(&mut text, [&mut editor.workspace.mount], |_, _, _, _| {})?;
    ui.layout(screen(SIZE), &mut text);
    let reloaded = ui.tree.style(workspace).unwrap().background;
    assert_ne!(reloaded, original);
    assert_eq!(find(&ui, "viewport")?, viewport);
    let bounds = ui.tree.bounds(viewport).unwrap();

    let rejected = source
        .replace("#102030", "#304050")
        .replace("component EditorWorkspace(", "component OtherWorkspace(");
    eprintln!("2 MiB stack: rolling back editor workbench");
    let error = ui
        .controls
        .reload(
            &mut ui.tree,
            &mut ui.store,
            &mut editor.workspace.mount,
            compile_editor(&rejected)?,
        )
        .unwrap_err();
    assert!(error.to_string().contains("EditorWorkspace"), "{error}");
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
            "@fret(1)\nexport component Main() {{ {} text &deep(\"old\", key: \"deep\")\n{} }}",
            "col {\n".repeat(depth),
            "}\n".repeat(depth),
        )
    };
    let admitted = |depth| {
        let blueprint = parse_blueprint(&source(depth))?;
        blueprint.compile(CONTROL_TAGS)?;
        Ok::<_, BlueprintError>(blueprint)
    };
    let (mut low, mut high) = (1, 128);
    while high - low > 1 {
        let depth = low + (high - low) / 2;
        if admitted(depth).is_ok() {
            low = depth;
        } else {
            high = depth;
        }
    }
    let depth = low;
    let blueprint = admitted(depth)?;
    let error = admitted(high).unwrap_err().to_string();
    assert!(error.contains("depth") || error.contains("W603"), "{error}");
    let mut text = editor_fonts(false);
    eprintln!("2 MiB stack: mounting {depth} nested boxes");
    let (mut ui, mut mount) = mount_surface(blueprint, "Main", DataStore::new(), &mut text)?;
    let leaf = find(&ui, "deep")?;
    let reloaded = source(depth).replace("\"old\"", "\"new\"");
    eprintln!("2 MiB stack: reloading max-depth blueprint");
    ui.controls.reload(
        &mut ui.tree,
        &mut ui.store,
        &mut mount,
        parse_blueprint(&reloaded)?,
    )?;
    assert_eq!(ui.tree.text_content(leaf).unwrap().as_str(), "new");

    let rejected = reloaded
        .replace("\"new\"", "\"rejected\"")
        .replace("component Main(", "component Other(");
    eprintln!("2 MiB stack: rolling back max-depth blueprint");
    let error = ui.controls.reload(
        &mut ui.tree,
        &mut ui.store,
        &mut mount,
        parse_blueprint(&rejected)?,
    )
    .unwrap_err();
    assert!(error.to_string().contains("Main"), "{error}");
    assert_eq!(find(&ui, "deep")?, leaf);
    assert_eq!(ui.tree.text_content(leaf).unwrap().as_str(), "new");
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

