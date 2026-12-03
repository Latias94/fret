use std::{
    fs,
    path::{Path, PathBuf},
    process::{Command, Output},
};

use fret_core::{UiTree, layout::Length};
use fret_data::{
    DataStore,
    asset::{
        AssetBytes, AssetProvider, LoadOutcome, MemoryAssetProvider, PackageRoots, load_blueprint,
    },
    patch::mount_blueprint,
};
use serde_json::{Value, json};
use tempfile::TempDir;

const LOCK: &str = "fret-lock.json";
const PANEL: &str = "// Recipe comment\n\
import \"../local.fret\" as=local\n\
import \"@test/widgets/widget.fret\" as=widgets\n\
export template Panel {\n\
    box {\n\
        use \"local::Title\"\n\
        use \"widgets::Widget\"\n\
    }\n\
}\n";
const TITLE: &str = "export template Title { box width=12; }\n";
const WIDGET: &str = "import \"@test/base/base.fret\" as=base\n\
export template Widget { use \"base::Leaf\"; }\n";
const LEAF: &str = "export template Leaf { box width=42; }\n";

struct Fixture {
    _directory: TempDir,
    workspace: PathBuf,
    registry: PathBuf,
    manifest: Value,
}

impl Fixture {
    fn new() -> Self {
        let directory = tempfile::tempdir().unwrap();
        let workspace = directory.path().join("project");
        let registry = directory.path().join("registry");
        fs::create_dir(&workspace).unwrap();
        fs::create_dir(&registry).unwrap();
        let manifest = json!({"schema_version": 1, "recipes": [
            {
                "id": "@test/panel", "version": "1.0.0", "license": "MIT",
                "entry": "nested/panel.fret",
                "dependencies": [{"recipe": "@test/widgets", "version": "2.0.0"}],
                "files": [asset(&registry, "nested/panel.fret", "panel.fret", PANEL),
                          asset(&registry, "local.fret", "title.fret", TITLE)]
            },
            {
                "id": "@test/widgets", "version": "2.0.0", "license": "Apache-2.0",
                "entry": "widget.fret",
                "dependencies": [{"recipe": "@test/base", "version": "3.0.0"}],
                "files": [asset(&registry, "widget.fret", "widget.fret", WIDGET)]
            },
            {
                "id": "@test/base", "version": "3.0.0", "license": "MIT",
                "entry": "base.fret", "files": [asset(&registry, "base.fret", "base.fret", LEAF)]
            }
        ]});
        let fixture = Self {
            _directory: directory,
            workspace,
            registry,
            manifest,
        };
        fixture.write_manifest();
        fixture
    }

    fn write_manifest(&self) {
        fs::write(
            self.registry.join("fret-registry.json"),
            self.manifest.to_string(),
        )
        .unwrap();
    }

    fn install(&self, extra: &[&str]) -> Output {
        command(
            &self.workspace,
            &[
                "add",
                "@test/panel",
                "--from",
                self.registry.to_str().unwrap(),
            ],
            extra,
        )
    }

    fn lock(&self) -> Value {
        serde_json::from_slice(&fs::read(self.workspace.join(LOCK)).unwrap()).unwrap()
    }

    fn assert_clean(&self) {
        assert!(fs::read_dir(&self.workspace).unwrap().next().is_none());
    }
}

fn asset(directory: &Path, path: &str, uri: &str, text: &str) -> Value {
    fs::write(directory.join(uri), text).unwrap();
    json!({"path": path, "uri": uri, "sha256": fret_tooling::sha256(text.as_bytes())})
}

fn command(root: &Path, args: &[&str], extra: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_fret"))
        .current_dir(root)
        .args(args)
        .args(extra)
        .output()
        .unwrap()
}

fn success(output: &Output) {
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
}

fn report(output: &Output) -> Value {
    success(output);
    serde_json::from_slice(&output.stdout).unwrap()
}

fn failure(output: &Output, detail: &str) {
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(!output.status.success(), "unexpected success: {output:?}");
    assert!(stderr.contains(detail), "expected {detail:?} in {stderr:?}");
}

#[test]
fn third_party_consumer_mounts_in_copy_and_import_modes() {
    let fixture = Fixture::new();
    let copied_install = report(&fixture.install(&["--mode", "copy", "--dest", "editable/ui"]));
    let imported = report(&fixture.install(&["--mode", "import", "--dest", "vendor/ui"]));
    assert_eq!(
        copied_install["entry"],
        "editable/ui/test/panel/nested/panel.fret"
    );
    assert_eq!(imported["entry"], "@test/panel/nested/panel.fret");
    let lock = fixture.lock();
    assert_eq!(lock["schema_version"], 1);
    assert_eq!(
        lock["packages"],
        json!({
            "@test/base": "vendor/ui/test/base",
            "@test/panel": "vendor/ui/test/panel",
            "@test/widgets": "vendor/ui/test/widgets",
        })
    );
    assert_eq!(lock["installs"].as_array().unwrap().len(), 2);
    let copied = fs::read_to_string(
        fixture
            .workspace
            .join(copied_install["entry"].as_str().unwrap()),
    )
    .unwrap();
    assert!(copied.starts_with("// Recipe comment\n"));
    assert!(copied.contains("import \"../local.fret\" as=local"));
    assert!(copied.contains("import \"../../widgets/widget.fret\" as=widgets"));
    assert_eq!(
        fs::read_to_string(
            fixture
                .workspace
                .join("vendor/ui/test/panel/nested/panel.fret")
        )
        .unwrap(),
        PANEL
    );

    for (added, packages) in [
        (&copied_install, json!({})),
        (&imported, lock["packages"].clone()),
    ] {
        let consumer = format!(
            "import \"{}\" as=recipe\ntemplate Main {{ use \"recipe::Panel\"; }}\n",
            added["entry"].as_str().unwrap(),
        );
        fs::write(fixture.workspace.join("consumer.fret"), &consumer).unwrap();
        success(&command(
            &fixture.workspace,
            &["check", "consumer.fret", "--entry", "Main"],
            &[],
        ));
        mount_consumer(&fixture.workspace, &consumer, added, &packages);
    }
}

fn mount_consumer(root: &Path, consumer: &str, added: &Value, packages: &Value) {
    let packages = packages.as_object().unwrap();
    let mut roots = PackageRoots::new();
    for package in packages.keys() {
        roots.insert(package).unwrap();
    }
    let mut provider = MemoryAssetProvider::new(roots);
    for value in added["written"].as_array().unwrap() {
        let path = value.as_str().unwrap();
        let name = packages
            .iter()
            .find_map(|(id, directory)| {
                path.strip_prefix(directory.as_str().unwrap())
                    .and_then(|suffix| suffix.strip_prefix('/'))
                    .map(|relative| format!("{id}/{relative}"))
            })
            .unwrap_or_else(|| path.into());
        provider
            .insert(
                &name,
                AssetBytes::Shared(fs::read(root.join(path)).unwrap().into()),
            )
            .unwrap();
    }
    provider
        .insert(
            "consumer.fret",
            AssetBytes::Shared(consumer.as_bytes().into()),
        )
        .unwrap();
    let uri = provider.package_roots().resolve("consumer.fret").unwrap();
    let LoadOutcome::Ready(blueprint) = load_blueprint(&mut provider, &uri).unwrap() else {
        panic!("installed package is pending");
    };
    let mut tree = UiTree::new();
    let mount = mount_blueprint(&mut tree, &mut DataStore::new(), blueprint, "Main", None).unwrap();
    let mut widths = Vec::new();
    let mut nodes = vec![mount.root()];
    while let Some(node) = nodes.pop() {
        if let Length::Px(width) = tree.style(node).unwrap().width {
            widths.push(width);
        }
        nodes.extend_from_slice(tree.children(node));
    }
    widths.sort_by(f32::total_cmp);
    assert_eq!(widths, [12.0, 42.0]);
}

#[test]
fn official_recipes_resolve_embedded_assets_in_both_modes() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let app = report(&command(root, &["add", "app"], &[]));
    assert_eq!(app["entry"], "ui/fret-ui/app/index.fret");
    let badge = fs::read_to_string(root.join("ui/fret-ui/app/components/badge.fret")).unwrap();
    assert!(badge.contains("import \"../../icons/index.fret\" as=icons"));
    let studio = report(&command(
        root,
        &["add", "@fret-ui/studio", "--mode", "import"],
        &[],
    ));
    assert_eq!(studio["entry"], "@fret-ui/studio/index.fret");
    assert_eq!(
        studio["packages"]["@fret-ui/icons"],
        ".fret/packages/fret-ui/icons"
    );
    assert!(
        root.join(".fret/packages/fret-ui/studio/index.fret")
            .is_file()
    );
}

#[test]
fn rerun_is_content_gated_and_force_restores_a_local_edit() {
    let fixture = Fixture::new();
    let arguments = ["--lock", "receipts/custom.json"];
    let initial = report(&fixture.install(&arguments));
    let file = fixture.workspace.join(initial["entry"].as_str().unwrap());
    let lock = fixture.workspace.join("receipts/custom.json");
    let original = fs::read(&file).unwrap();
    let initial_lock = fs::read(&lock).unwrap();
    let file_time = fs::metadata(&file).unwrap().modified().unwrap();
    let lock_time = fs::metadata(&lock).unwrap().modified().unwrap();
    for flag in ["-o", "--output", "--out"] {
        let rerun = report(&fixture.install(&[flag, "receipts/custom.json"]));
        assert_eq!(rerun["written"], json!([]));
        assert_eq!(rerun["lock_changed"], false);
        assert_eq!(rerun["preserved"], json!([]));
        assert_eq!(fs::metadata(&file).unwrap().modified().unwrap(), file_time);
        assert_eq!(fs::metadata(&lock).unwrap().modified().unwrap(), lock_time);
    }
    let user_version = b"// locally edited\n";
    fs::write(&file, user_version).unwrap();
    let preserved = report(&fixture.install(&arguments));
    assert_eq!(preserved["preserved"], json!([initial["entry"]]));
    assert_eq!(fs::read(&file).unwrap(), user_version);
    assert_eq!(fs::read(&lock).unwrap(), initial_lock);

    let restored = report(&fixture.install(&["--lock", "receipts/custom.json", "--force"]));
    assert_eq!(restored["written"], json!([initial["entry"]]));
    assert_eq!(fs::read(&file).unwrap(), original);
    assert_eq!(fs::read(&lock).unwrap(), initial_lock);
}

#[test]
fn failed_update_preserves_every_previous_output() {
    let mut fixture = Fixture::new();
    report(&fixture.install(&[]));
    let untouched = fixture.workspace.join("ui/test/base/base.fret");
    let edited = fixture.workspace.join("ui/test/panel/nested/panel.fret");
    fs::write(&edited, "// Local work\n").unwrap();
    let before = fs::read(fixture.workspace.join(LOCK)).unwrap();
    fixture.manifest["recipes"][2]["files"][0] = asset(
        &fixture.registry,
        "base.fret",
        "base.fret",
        "export template Leaf { box width=84; }\n",
    );
    fixture.manifest["recipes"][0]["files"][0] = asset(
        &fixture.registry,
        "nested/panel.fret",
        "panel.fret",
        &format!("{PANEL}// Registry update\n"),
    );
    fixture.write_manifest();
    failure(&fixture.install(&[]), "has local changes");
    assert_eq!(fs::read_to_string(untouched).unwrap(), LEAF);
    assert_eq!(fs::read_to_string(edited).unwrap(), "// Local work\n");
    assert_eq!(fs::read(fixture.workspace.join(LOCK)).unwrap(), before);
}

#[test]
fn mixed_install_must_compile_before_replacing_any_files() {
    let mut fixture = Fixture::new();
    let old_widget = format!("{WIDGET}export template Extra {{ box width=17; }}\n");
    fixture.manifest["recipes"][1]["files"][0] =
        asset(&fixture.registry, "widget.fret", "widget.fret", &old_widget);
    fixture.write_manifest();
    let initial = report(&fixture.install(&[]));
    let entry = fixture.workspace.join(initial["entry"].as_str().unwrap());
    let local = fs::read_to_string(&entry)
        .unwrap()
        .replace("widgets::Widget", "widgets::Extra");
    fs::write(&entry, &local).unwrap();
    let preserved = report(&fixture.install(&[]));
    assert_eq!(preserved["preserved"], json!([initial["entry"]]));
    let lock = fs::read(fixture.workspace.join(LOCK)).unwrap();
    let installed = fixture.workspace.join("ui/test/widgets/widget.fret");
    let widget_before = fs::read(&installed).unwrap();

    fixture.manifest["recipes"][1]["files"][0] =
        asset(&fixture.registry, "widget.fret", "widget.fret", WIDGET);
    fixture.write_manifest();
    failure(&fixture.install(&[]), "widgets::Extra");
    assert_eq!(fs::read_to_string(entry).unwrap(), local);
    assert_eq!(fs::read(installed).unwrap(), widget_before);
    assert_eq!(fs::read(fixture.workspace.join(LOCK)).unwrap(), lock);
}

#[test]
fn transitive_recipe_versions_cycles_and_checksums_fail_before_writes() {
    let mut fixture = Fixture::new();
    fixture.manifest["recipes"][1]["dependencies"][0]["version"] = json!("2.0.0");
    fixture.write_manifest();
    failure(&fixture.install(&[]), "requires @test/base version");
    fixture.assert_clean();

    fixture.manifest["recipes"][1]["dependencies"][0]["version"] = json!("3.0.0");
    fixture.manifest["recipes"][2]["dependencies"] =
        json!([{"recipe": "@test/panel", "version": "1.0.0"}]);
    fixture.write_manifest();
    failure(&fixture.install(&[]), "registry dependency cycle");
    fixture.assert_clean();

    fixture.manifest["recipes"][2]["dependencies"] = json!([]);
    fixture.write_manifest();
    fs::write(
        fixture.registry.join("base.fret"),
        "// Tampered transitive source\n",
    )
    .unwrap();
    failure(&fixture.install(&["--force"]), "checksum or size mismatch");
    fixture.assert_clean();
}

#[test]
fn imports_and_literal_resources_are_confined_to_declared_verified_packages() {
    let mut fixture = Fixture::new();
    for (blueprint, error) in [
        ("import \"@test/base/base.fret\"\n", "undeclared dependency"),
        ("import \"../../unlisted.fret\"\n", "stays within its root"),
        (
            "import \"../unlisted.fret\"\n",
            "missing from the verified registry files",
        ),
        (
            "template Main { sprite src=\"https://example.org/tracker.png\"; }\n",
            "outside the registry package sandbox",
        ),
    ] {
        fixture.manifest["recipes"][0]["files"][0] = asset(
            &fixture.registry,
            "nested/panel.fret",
            "panel.fret",
            blueprint,
        );
        fixture.write_manifest();
        failure(&fixture.install(&[]), error);
        fixture.assert_clean();
    }
}

#[test]
fn keyframe_cues_use_the_registry_asset_allowlist_and_copy_rewrite() {
    let mut fixture = Fixture::new();
    let recipe = |cue: &str| {
        format!(
            "keyframes chime {{ at 0.5 {{ cue \"{cue}\" haptic=light; }}; }}\n\
             export template Panel {{ box {{ animation chime \"1s\"; }}; }}\n"
        )
    };
    fixture.manifest["recipes"][0]["files"][0] = asset(
        &fixture.registry,
        "nested/panel.fret",
        "panel.fret",
        &recipe("https://example.org/unlisted.ogg"),
    );
    fixture.write_manifest();
    failure(
        &fixture.install(&[]),
        "outside the registry package sandbox",
    );
    fixture.assert_clean();

    let cue = "@test/panel/sounds/chime.ogg";
    fixture.manifest["recipes"][0]["files"][0] = asset(
        &fixture.registry,
        "nested/panel.fret",
        "panel.fret",
        &recipe(cue),
    );
    fixture.write_manifest();
    failure(
        &fixture.install(&[]),
        "missing from the verified registry files",
    );
    fixture.assert_clean();

    fixture.manifest["recipes"][0]["files"]
        .as_array_mut()
        .unwrap()
        .push(asset(
            &fixture.registry,
            "sounds/chime.ogg",
            "chime.ogg",
            "fixture cue bytes",
        ));
    fixture.write_manifest();
    let copied = report(&fixture.install(&[]));
    let copy =
        fs::read_to_string(fixture.workspace.join(copied["entry"].as_str().unwrap())).unwrap();
    assert_eq!(copy, recipe("../sounds/chime.ogg"));
    report(&fixture.install(&["--mode", "import"]));
    let imported = fixture
        .workspace
        .join(".fret/packages/test/panel/nested/panel.fret");
    assert_eq!(fs::read_to_string(imported).unwrap(), recipe(cue));
}

#[test]
fn output_paths_cannot_escape_or_collide_with_the_lock() {
    let fixture = Fixture::new();
    for args in [["--dest", "../elsewhere"], ["--lock", "../lock.json"]] {
        failure(&fixture.install(&args), "outside the workspace");
        fixture.assert_clean();
    }
    failure(
        &fixture.install(&["--lock", "ui/test/panel/nested/panel.fret"]),
        "output paths collide",
    );
    fixture.assert_clean();
}

#[test]
fn an_explicit_manifest_filename_and_absolute_destination_are_supported() {
    let fixture = Fixture::new();
    let manifest = fixture.registry.join("custom.json");
    fs::rename(fixture.registry.join("fret-registry.json"), &manifest).unwrap();
    let destination = fixture.workspace.join("nested/packages");
    let output = command(
        &fixture.workspace,
        &[
            "add",
            "panel",
            "--from",
            manifest.to_str().unwrap(),
            "--dest",
            destination.to_str().unwrap(),
            "--mode",
            "import",
        ],
        &[],
    );
    assert_eq!(
        report(&output)["packages"]["@test/panel"],
        "nested/packages/test/panel"
    );
    assert!(destination.join("test/panel/nested/panel.fret").is_file());
}

#[cfg(unix)]
#[test]
fn source_and_destination_symlinks_are_rejected() {
    use std::os::unix::fs::symlink;

    let fixture = Fixture::new();
    let destination = fixture.workspace.join("ui");
    symlink(&fixture.registry, &destination).unwrap();
    failure(&fixture.install(&[]), "not a regular, in-scope path");
    fs::remove_file(destination).unwrap();
    let panel = fixture.registry.join("panel.fret");
    let outside = fixture.workspace.join("unlisted.fret");
    fs::rename(&panel, &outside).unwrap();
    symlink(&outside, &panel).unwrap();
    failure(&fixture.install(&[]), "not a regular, in-scope path");
    assert_eq!(fs::read_to_string(outside).unwrap(), PANEL);
    assert!(!fixture.workspace.join(LOCK).exists());
}
