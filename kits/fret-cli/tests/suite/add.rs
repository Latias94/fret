use std::{
    fs,
    path::{Path, PathBuf},
    process::{Command, Output},
};

use fret_core::{
    UiTree,
    layout::{LayoutPass, ViewportMetrics},
};
use fret_data::{DataStore, UiBlueprint, patch::mount_blueprint};
use fret_tooling::registry_lock::FRET_LOCK_FILE as LOCK;
use serde_json::{Value, json};
use tempfile::TempDir;

const PANEL: &str = "// Recipe comment\n@fret(1)\n\nimport \"../local.fret\" as local\nimport \"@test/widgets/widget.fret\" as widgets\nexport component Panel() {\n    col {\n        local::Title()\n        widgets::Widget()\n    }\n}\n";
const TITLE: &str = "@fret(1)\n\nexport component Title() {\n    row(w: 12dp)\n}\n";
const WIDGET: &str = "@fret(1)\n\nimport \"@test/base/base.fret\" as base\nexport component Widget() {\n    base::Leaf()\n}\n";
const LEAF: &str = "@fret(1)\n\nexport component Leaf() {\n    row(w: 42dp)\n}\n";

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
                "entry": "src/nested/panel.fret",
                "dependencies": [{"recipe": "@test/widgets", "version": "2.0.0"}],
                "files": [asset(&registry, "src/nested/panel.fret", "panel.fret", PANEL),
                          asset(&registry, "src/local.fret", "title.fret", TITLE)]
            },
            {
                "id": "@test/widgets", "version": "2.0.0", "license": "Apache-2.0",
                "entry": "src/widget.fret",
                "dependencies": [{"recipe": "@test/base", "version": "3.0.0"}],
                "files": [asset(&registry, "src/widget.fret", "widget.fret", WIDGET)]
            },
            {
                "id": "@test/base", "version": "3.0.0", "license": "MIT",
                "entry": "src/base.fret", "files": [asset(&registry, "src/base.fret", "base.fret", LEAF)]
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

fn asset(directory: &Path, path: &str, uri: &str, bytes: impl AsRef<[u8]>) -> Value {
    let bytes = bytes.as_ref();
    fs::write(directory.join(uri), bytes).unwrap();
    json!({"path": path, "uri": uri, "sha256": fret_tooling::sha256(bytes)})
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
fn recipe_manifest_relocation_preserves_semver_and_rejects_a_private_entry() {
    let mut fixture = Fixture::new();
    let manifest = r#"[package]
name = "@test/panel"
version = "1.0.0"
role = "library"
[exports]
"." = "src/nested/panel.fret"
[dependencies]
"@test/widgets" = { version = "^2.0", path = "../elsewhere" }
"#;
    let recipe = &mut fixture.manifest["recipes"][0];
    recipe["files"].as_array_mut().unwrap().push(asset(
        &fixture.registry,
        "fret.toml",
        "panel.toml",
        manifest,
    ));
    recipe["entry"] = json!("src/local.fret");
    fixture.write_manifest();
    failure(
        &fixture.install(&["--mode", "import"]),
        "registry entry differs",
    );
    fixture.assert_clean();
    fixture.manifest["recipes"][0]["entry"] = json!("src/nested/panel.fret");
    fixture.write_manifest();
    let installed = report(&fixture.install(&["--mode", "import"]));
    let directory = installed["packages"]["@test/panel"].as_str().unwrap();
    let projected: toml::Table = toml::from_str(
        &fs::read_to_string(fixture.workspace.join(directory).join("fret.toml")).unwrap(),
    )
    .unwrap();
    let dependency = &projected["dependencies"]["@test/widgets"];
    assert_eq!(dependency["version"].as_str(), Some("^2.0"));
    assert_eq!(dependency["path"].as_str(), Some("../widgets"));
}

#[test]
fn third_party_consumer_mounts_in_copy_and_import_modes() {
    let fixture = Fixture::new();
    let copied_install = report(&fixture.install(&["--mode", "copy", "--dest", "editable/ui"]));
    let imported = report(&fixture.install(&["--mode", "import", "--dest", "vendor/ui"]));
    assert_eq!(
        copied_install["entry"],
        "editable/ui/test/panel/src/nested/panel.fret"
    );
    assert_eq!(imported["entry"], "@test/panel/src/nested/panel.fret");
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
    assert_eq!(copied, PANEL);
    assert_eq!(
        fs::read_to_string(
            fixture
                .workspace
                .join("vendor/ui/test/panel/src/nested/panel.fret")
        )
        .unwrap(),
        PANEL
    );

    for (added, dependency) in [
        (&copied_install, "editable/ui/test/panel"),
        (&imported, "vendor/ui/test/panel"),
    ] {
        let manifest = format!(
            r#"[package]
name = "consumer"
version = "1.0.0"
role = "app"
entry = "src/consumer.fret"
[dependencies]
"@test/panel" = {{ path = "../{dependency}" }}
"#
        );
        let consumer = "@fret(1)\nimport { Panel } from \"@test/panel\"\nexport component Main() { Panel() }\n";
        let project = fixture.workspace.join("consumer");
        fs::create_dir_all(project.join("src")).unwrap();
        fs::write(project.join("fret.toml"), &manifest).unwrap();
        fs::write(project.join("src/consumer.fret"), consumer).unwrap();
        success(&command(
            &project,
            &["check", "src/consumer.fret", "--entry", "Main"],
            &[],
        ));
        mount_consumer(&fixture.workspace, consumer, &manifest, added);
    }
}

fn mount_consumer(root: &Path, consumer: &str, manifest: &str, added: &Value) {
    let installed = added["written"].as_array().unwrap().iter().map(|path| {
        let path = path.as_str().unwrap();
        (path.to_owned(), fs::read(root.join(path)).unwrap())
    });
    let files = [
        ("consumer/fret.toml".into(), manifest.as_bytes().to_vec()),
        (
            "consumer/src/consumer.fret".into(),
            consumer.as_bytes().to_vec(),
        ),
    ]
    .into_iter()
    .chain(installed);
    let blueprint = UiBlueprint::from_package_files("consumer", files).unwrap();
    let mut tree = UiTree::new();
    let mount = mount_blueprint(&mut tree, &mut DataStore::new(), blueprint, "Main", None).unwrap();
    tree.layout(LayoutPass::new(ViewportMetrics::new([320.0, 200.0])));
    let mut widths = Vec::new();
    let mut nodes = vec![mount.root()];
    while let Some(node) = nodes.pop() {
        if mount.tag(node) == Some("row") {
            widths.push(tree.layout_box_model(node).unwrap().border.width);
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
    assert_eq!(app["entry"], "ui/fret_ui/app/src/index.fret");
    let badge = fs::read_to_string(root.join("ui/fret_ui/app/src/components/badge.fret")).unwrap();
    assert!(badge.contains("@fret_ui/icons"));
    let studio = report(&command(
        root,
        &["add", "@fret_ui/studio", "--mode", "import"],
        &[],
    ));
    assert_eq!(studio["entry"], "@fret_ui/studio/src/index.fret");
    assert_eq!(
        studio["packages"]["@fret_ui/icons"],
        ".fret/packages/fret_ui/icons"
    );
    assert!(
        root.join(".fret/packages/fret_ui/studio/src/index.fret")
            .is_file()
    );
}

#[test]
fn stories_recipe_installs_with_its_component_dependencies() {
    for mode in ["copy", "import"] {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        let added = report(&command(
            root,
            &["add", "@fret_ui/stories", "--mode", mode],
            &[],
        ));
        let dependency = if mode == "copy" {
            "ui"
        } else {
            ".fret/packages"
        };
        assert!(
            added["entry"]
                .as_str()
                .unwrap()
                .ends_with("stories/src/index.fret")
        );
        fs::create_dir_all(root.join("src")).unwrap();
        fs::write(
            root.join("fret.toml"),
            format!(
                r#"[package]
name = "consumer"
version = "1.0.0"
role = "app"
entry = "src/preview.fret"
[dependencies]
"@fret_ui/stories" = {{ path = "{dependency}/fret_ui/stories" }}
"#
            ),
        )
        .unwrap();
        fs::write(root.join("src/preview.fret"), "@fret(1)\nimport { Story } from \"@fret_ui/stories/app/workspace.fret\"\nexport component Preview() { Story() }\n").unwrap();
        success(&command(
            root,
            &["check", "src/preview.fret", "--entry", "Preview"],
            &[],
        ));
    }
}

#[test]
fn rerun_is_content_gated_and_force_restores_a_local_edit() {
    let fixture = Fixture::new();
    let initial = report(&fixture.install(&[]));
    assert_eq!(initial["lock"], LOCK);
    let file = fixture.workspace.join(initial["entry"].as_str().unwrap());
    let lock = fixture.workspace.join(LOCK);
    let original = fs::read(&file).unwrap();
    let initial_lock = fs::read(&lock).unwrap();
    let file_time = fs::metadata(&file).unwrap().modified().unwrap();
    let lock_time = fs::metadata(&lock).unwrap().modified().unwrap();
    let rerun = report(&fixture.install(&[]));
    assert_eq!(rerun["written"], json!([]));
    assert_eq!(rerun["lock_changed"], false);
    assert_eq!(rerun["preserved"], json!([]));
    assert_eq!(fs::metadata(&file).unwrap().modified().unwrap(), file_time);
    assert_eq!(fs::metadata(&lock).unwrap().modified().unwrap(), lock_time);
    let user_version = b"// locally edited\n@fret(1)\nexport component Panel() { row() }\n";
    fs::write(&file, user_version).unwrap();
    let preserved = report(&fixture.install(&[]));
    assert_eq!(preserved["preserved"], json!([initial["entry"]]));
    assert_eq!(fs::read(&file).unwrap(), user_version);
    assert_eq!(fs::read(&lock).unwrap(), initial_lock);

    let restored = report(&fixture.install(&["--force"]));
    assert_eq!(restored["written"], json!([initial["entry"]]));
    assert_eq!(fs::read(&file).unwrap(), original);
    assert_eq!(fs::read(&lock).unwrap(), initial_lock);
}

#[test]
fn failed_update_preserves_every_previous_output() {
    let mut fixture = Fixture::new();
    report(&fixture.install(&[]));
    let untouched = fixture.workspace.join("ui/test/base/src/base.fret");
    let edited = fixture
        .workspace
        .join("ui/test/panel/src/nested/panel.fret");
    fs::write(&edited, "// Local work\n").unwrap();
    let before = fs::read(fixture.workspace.join(LOCK)).unwrap();
    fixture.manifest["recipes"][2]["files"][0] = asset(
        &fixture.registry,
        "src/base.fret",
        "base.fret",
        "@fret(1)\n\nexport component Leaf() {\n    row(w: 84dp)\n}\n",
    );
    fixture.manifest["recipes"][0]["files"][0] = asset(
        &fixture.registry,
        "src/nested/panel.fret",
        "panel.fret",
        format!("{PANEL}// Registry update\n"),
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
    let old_widget = format!("{WIDGET}export component Extra() {{ row(w: 17dp) }}\n");
    fixture.manifest["recipes"][1]["files"][0] = asset(
        &fixture.registry,
        "src/widget.fret",
        "widget.fret",
        &old_widget,
    );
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
    let installed = fixture.workspace.join("ui/test/widgets/src/widget.fret");
    let widget_before = fs::read(&installed).unwrap();

    fixture.manifest["recipes"][1]["files"][0] =
        asset(&fixture.registry, "src/widget.fret", "widget.fret", WIDGET);
    fixture.write_manifest();
    failure(&fixture.install(&[]), "unknown component `widgets::Extra`");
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
        (
            "@fret(1)\n\nimport \"@test/base/base.fret\"\n",
            "neither a declared dependency",
        ),
        (
            "@fret(1)\n\nimport \"../../unlisted.fret\"\n",
            "escapes the package `src`",
        ),
        (
            "@fret(1)\n\nimport \"../unlisted.fret\"\n",
            "cannot load relative import",
        ),
        (
            "@fret(1)\n\nexport component Main() {\n    image(src: \"https://example.org/tracker.png\")\n}\n",
            "[E606] missing asset",
        ),
    ] {
        fixture.manifest["recipes"][0]["files"][0] = asset(
            &fixture.registry,
            "src/nested/panel.fret",
            "panel.fret",
            blueprint,
        );
        fixture.write_manifest();
        failure(&fixture.install(&[]), error);
        fixture.assert_clean();
    }
}

#[test]
fn native_cues_use_the_verified_package_assets_in_both_modes() {
    let mut fixture = Fixture::new();
    let recipe = "@fret(1)\nconst chime: AssetRef<Cue> = \"sounds/chime.wav\"\nexport component Panel() wraps headless::Button {\n    row(cue_asset: chime, a11y_label: \"Chime\")\n}\n";
    fixture.manifest["recipes"][0]["files"][0] = asset(
        &fixture.registry,
        "src/nested/panel.fret",
        "panel.fret",
        recipe,
    );
    fixture.write_manifest();
    failure(&fixture.install(&[]), "sounds/chime.wav");
    fixture.assert_clean();
    fixture.manifest["recipes"][0]["files"]
        .as_array_mut()
        .unwrap()
        .push(asset(
            &fixture.registry,
            "sounds/chime.wav",
            "chime.wav",
            b"RIFF\x26\0\0\0WAVEfmt \x10\0\0\0\x01\0\x01\0\x40\x1f\0\0\x80\x3e\0\0\x02\0\x10\0data\x02\0\0\0\0\0",
        ));
    fixture.write_manifest();
    let copied = report(&fixture.install(&[]));
    assert_eq!(
        fs::read_to_string(fixture.workspace.join(copied["entry"].as_str().unwrap())).unwrap(),
        recipe
    );
    report(&fixture.install(&["--mode", "import"]));
    assert_eq!(
        fs::read_to_string(
            fixture
                .workspace
                .join(".fret/packages/test/panel/src/nested/panel.fret")
        )
        .unwrap(),
        recipe
    );
}

#[test]
fn output_paths_cannot_escape_or_collide_with_the_lock() {
    let fixture = Fixture::new();
    failure(
        &fixture.install(&["--dest", "../elsewhere"]),
        "outside the workspace",
    );
    fixture.assert_clean();
    failure(&fixture.install(&["--dest", LOCK]), "output paths collide");
    fixture.assert_clean();
}

#[test]
fn custom_lock_flags_are_rejected() {
    let fixture = Fixture::new();
    for flag in ["--lock", "-o", "--output", "--out"] {
        let output = fixture.install(&[flag, "custom.json"]);
        failure(&output, flag);
        failure(&output, LOCK);
        fixture.assert_clean();
    }
}

#[test]
fn mapping_only_lock_survives_an_import_install() {
    let fixture = Fixture::new();
    let root = &fixture.workspace;
    fs::create_dir_all(root.join("vendor/manual/src")).unwrap();
    fs::create_dir(root.join("src")).unwrap();
    fs::write(root.join("vendor/manual/fret.toml"), "[package]\nname = \"@manual/ui\"\nversion = \"1.0.0\"\nrole = \"library\"\n[exports]\n\"./card.fret\" = \"src/card.fret\"\n").unwrap();
    fs::write(root.join("fret.toml"), "[package]\nname = \"consumer\"\nversion = \"1.0.0\"\nrole = \"app\"\nentry = \"src/entry.fret\"\n[dependencies]\n\"@manual/ui\" = { path = \"vendor/manual\" }\n").unwrap();
    fs::write(
        root.join("vendor/manual/src/card.fret"),
        "@fret(1)\n\nexport component Card() {\n    row()\n}\n",
    )
    .unwrap();
    fs::write(
        root.join("src/entry.fret"),
        "@fret(1)\n\nimport { Card } from \"@manual/ui/card.fret\"\nexport component Main() {\n    Card()\n}\n",
    )
    .unwrap();
    fs::write(
        root.join(LOCK),
        r#"{"schema_version":1,"packages":{"@manual/ui":"./vendor/manual/"}}"#,
    )
    .unwrap();
    let check = || {
        success(&command(
            root,
            &["check", "src/entry.fret", "--entry", "Main"],
            &[],
        ))
    };
    check();
    success(&command(
        root,
        &["bindgen", "src/entry.fret", "--entry", "Main"],
        &[],
    ));
    let installed = report(&fixture.install(&["--mode", "import"]));
    assert_eq!(installed["packages"]["@manual/ui"], "vendor/manual");
    assert_eq!(
        installed["packages"]["@test/panel"],
        ".fret/packages/test/panel"
    );
    assert_eq!(fixture.lock()["packages"], installed["packages"]);
    assert_eq!(
        report(&fixture.install(&["--mode", "import"]))["lock_changed"],
        false
    );
    check();
}

#[test]
fn legacy_lock_name_can_be_an_install_directory() {
    let fixture = Fixture::new();
    let dest = ["--dest", "fret-registry.lock.json"];
    report(&fixture.install(&dest));
    assert!(fixture.workspace.join(dest[1]).is_dir());
    assert_eq!(report(&fixture.install(&dest))["lock_changed"], false);
}

#[test]
fn stories_install_rejects_incompatible_gallery_ownership() {
    for (package, mode, dest) in [
        ("app", "import", ".fret/packages"),
        ("studio", "copy", "ui"),
    ] {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        let id = format!("@fret_ui/{package}");
        report(&command(root, &["add", &id, "--mode", mode], &[]));
        let lock_path = root.join(LOCK);
        let mut lock: Value = serde_json::from_slice(&fs::read(&lock_path).unwrap()).unwrap();
        let legacy = &mut lock["installs"][0];
        let recipe = legacy["recipes"]
            .as_array_mut()
            .unwrap()
            .iter_mut()
            .find(|recipe| recipe["id"] == id)
            .unwrap();
        let gallery = format!("{dest}/fret_ui/{package}/src/gallery.fret");
        let original = "@fret(1)\n\nexport component Gallery() {\n    row()\n}\n";
        let sha256 = fret_tooling::sha256(original.as_bytes());
        let files = recipe["files"].as_array_mut().unwrap();
        files
            .iter_mut()
            .find(|file| file["path"] == "src/gallery.fret")
            .unwrap()["sha256"] = json!(sha256);
        legacy["files"][&gallery] = json!(sha256);
        let expected_record = legacy.clone();
        fs::write(&lock_path, lock.to_string()).unwrap();
        let edited_gallery = format!("// local edit\n{original}");
        fs::write(root.join(&gallery), &edited_gallery).unwrap();
        let index = root.join(format!("{dest}/fret_ui/{package}/src/index.fret"));
        let edited_index = format!("// local edit\n{}", fs::read_to_string(&index).unwrap());
        fs::write(&index, &edited_index).unwrap();

        let added = command(root, &["add", "@fret_ui/stories", "--mode", mode], &[]);
        failure(&added, "incompatible registry recipes");
        assert_eq!(fs::read_to_string(&index).unwrap(), edited_index);
        assert_eq!(
            fs::read_to_string(root.join(gallery)).unwrap(),
            edited_gallery
        );
        let updated: Value = serde_json::from_slice(&fs::read(&lock_path).unwrap()).unwrap();
        assert!(
            updated["installs"]
                .as_array()
                .unwrap()
                .contains(&expected_record)
        );
    }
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
    assert!(
        destination
            .join("test/panel/src/nested/panel.fret")
            .is_file()
    );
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
