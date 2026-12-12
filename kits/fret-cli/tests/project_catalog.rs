use std::{
    fs,
    io::Write,
    path::Path,
    process::{Command, Stdio},
};

use fret_core::UiTree;
use fret_data::{
    DataStore,
    patch::CustomTagSpec,
    runtime::{BundleMountOptions, FretBundle},
    schema::PartSpec,
};
use serde_json::{Value, json};

const ENTRY: &str = include_str!("fixtures/custom_control/main.fret");
const MANIFEST: &str = include_str!("fixtures/custom_control/fret.toml");
const TAG: CustomTagSpec =
    CustomTagSpec::new("knob", &[]).with_parts(&[PartSpec::required("dial")]);

fn run(root: &Path, args: &[&str], stdin: Option<&Value>) -> (bool, Value) {
    let mut child = Command::new(env!("CARGO_BIN_EXE_fret"))
        .args(args)
        .current_dir(root)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    if let Some(value) = stdin {
        writeln!(child.stdin.take().unwrap(), "{value}").unwrap();
    }
    let output = child.wait_with_output().unwrap();
    let json = serde_json::from_slice(&output.stdout).unwrap_or_else(|error| {
        panic!(
            "{args:?}: {error}\n{}\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        )
    });
    (output.status.success(), json)
}

#[test]
fn check_preview_and_mcp_share_the_runtime_control_catalog() {
    let bundle = FretBundle::compile_single_module(ENTRY).unwrap();
    let mut tree = UiTree::default();
    let mut store = DataStore::default();
    let mount = bundle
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
    assert_eq!(mount.tag(mount.named_node("knob").unwrap()), Some("knob"));
    assert_eq!(mount.part(mount.named_node("dial").unwrap()), Some("dial"));

    let workspace = tempfile::tempdir().unwrap();
    let root = workspace.path();
    fs::create_dir(root.join("src")).unwrap();
    fs::write(root.join("src/main.fret"), ENTRY).unwrap();
    fs::write(root.join("fret.toml"), MANIFEST).unwrap();
    let descriptor = TAG.descriptor("studio-host", 1, "studio-host.knob");
    let catalog = root.join("controls.fret-controls.json");
    fs::write(&catalog, descriptor.canonical_json()).unwrap();

    for explicit in [false, true] {
        let extra = if explicit {
            &["--catalog", "override.json"][..]
        } else {
            &[][..]
        };
        if explicit {
            fs::rename(&catalog, root.join("override.json")).unwrap();
        }
        let mut check = vec![
            "check",
            "src/main.fret",
            "--format",
            "json",
            "--deny-warnings",
        ];
        check.extend(extra);
        assert_eq!(run(root, &check, None), (true, json!([])));

        let mut preview = vec!["preview", "src/main.fret", "--entry", "Main", "--json"];
        preview.extend(extra);
        let (success, report) = run(root, &preview, None);
        assert!(success, "{report}");
        assert_eq!(report["phases"]["mount"], "passed", "{report}");

        let mut mcp = vec!["mcp", "--workspace", "."];
        mcp.extend(extra);
        for (name, arguments) in [
            ("check", json!({"path":"src/main.fret"})),
            ("preview_check", json!({"entry":"src/main.fret"})),
        ] {
            let request = json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":name,"arguments":arguments}});
            let (success, report) = run(root, &mcp, Some(&request));
            assert!(success, "{report}");
            assert_eq!(report["result"]["isError"], false, "{report}");
        }
    }
}

#[test]
fn check_and_preview_reject_a_missing_required_catalog_part() {
    let workspace = tempfile::tempdir().unwrap();
    let root = workspace.path();
    fs::create_dir(root.join("src")).unwrap();
    fs::write(root.join("fret.toml"), MANIFEST).unwrap();
    fs::write(
        root.join("controls.fret-controls.json"),
        TAG.descriptor("studio-host", 1, "studio-host.knob")
            .canonical_json(),
    )
    .unwrap();
    fs::write(
        root.join("src/main.fret"),
        ENTRY.replace(" as export part dial: Skin<Paint>", ""),
    )
    .unwrap();

    let (checked, diagnostics) = run(root, &["check", "src/main.fret", "--format=json"], None);
    let (rendered, preview) = run(root, &["preview", "src/main.fret", "--format=json"], None);
    assert!(!checked, "{diagnostics}");
    assert!(!rendered, "{preview}");
    assert_eq!(diagnostics, preview["diagnostics"]);
    assert_eq!(diagnostics[0]["message"], "`knob` requires part `dial`");
}

#[test]
fn build_checks_manifest_and_explicit_catalogs_before_writing() {
    let workspace = tempfile::tempdir().unwrap();
    let root = workspace.path();
    fs::create_dir(root.join("src")).unwrap();
    fs::write(root.join("fret.toml"), MANIFEST).unwrap();
    let descriptor = TAG.descriptor("studio-host", 1, "studio-host.knob");
    for catalog in ["controls.fret-controls.json", "override.json"] {
        fs::write(root.join(catalog), descriptor.canonical_json()).unwrap();
        let build = || {
            let mut command = Command::new(env!("CARGO_BIN_EXE_fret"));
            command
                .current_dir(root)
                .args(["build", "src/main.fret", "-o", "ui.fretb"]);
            if catalog == "override.json" {
                command.args(["--catalog", catalog]);
            }
            command.output().unwrap()
        };
        let entry = root.join("src/main.fret");
        let bundle = root.join("ui.fretb");
        fs::write(&entry, ENTRY).unwrap();
        let result = build();
        assert!(
            result.status.success(),
            "{}",
            String::from_utf8_lossy(&result.stderr)
        );
        let bytes = fs::read(&bundle).unwrap();
        FretBundle::from_fretb(&bytes, &Default::default()).unwrap();

        fs::write(
            &entry,
            ENTRY.replace(" as export part dial: Skin<Paint>", ""),
        )
        .unwrap();
        let result = build();
        assert!(!result.status.success());
        assert!(String::from_utf8_lossy(&result.stderr).contains("`knob` requires part `dial`"));
        assert_eq!(fs::read(&bundle).unwrap(), bytes);
        fs::remove_file(&bundle).unwrap();
        assert!(!build().status.success());
        assert!(!bundle.exists());
        fs::remove_file(root.join(catalog)).unwrap();
    }
}
