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
use fret_tooling::registry_lock::FRET_LOCK_FILE as LOCK;
use serde_json::{Value, json};
use tempfile::TempDir;

const PANEL: &str = "// Recipe comment\n@fret(1)\n\nimport \"../local.fret\" as local\nimport \"@test/widgets/widget.fret\" as widgets\nexport template Panel {\n    box {\n        local::Title()\n        widgets::Widget()\n    }\n}\n";
const TITLE: &str =
    "@fret(1)\n\nexport template Title {\n    box {\n        width: 12px\n    }\n}\n";
const WIDGET: &str = "@fret(1)\n\nimport \"@test/base/base.fret\" as base\nexport template Widget {\n    base::Leaf()\n}\n";
const LEAF: &str = "@fret(1)\n\nexport template Leaf {\n    box {\n        width: 42px\n    }\n}\n";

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
    assert!(copied.contains("import \"../local.fret\" as local"));
    assert!(copied.contains("import \"../../widgets/widget.fret\" as widgets"));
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
            "@fret(1)\nimport \"{}\" as recipe\ntemplate Main {{ recipe::Panel(); }}\n",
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
    assert!(badge.contains("import \"../../icons/index.fret\" as icons"));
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
fn stories_recipe_installs_with_its_component_dependencies() {
    for mode in ["copy", "import"] {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        let added = report(&command(
            root,
            &["add", "@fret-ui/stories", "--mode", mode],
            &[],
        ));
        let index = added["entry"].as_str().unwrap();
        let story = index.strip_suffix("index.fret").unwrap().to_owned() + "app/workspace.fret";
        let palette = if mode == "copy" {
            "ui/fret-ui/app/themes/light.fret"
        } else {
            "@fret-ui/app/themes/light.fret"
        };
        fs::write(
            root.join("preview.fret"),
            format!(
                "@fret(1)\nimport {palette:?}\nimport {story:?}\ntemplate Preview {{ Story(); }}\n"
            ),
        )
        .unwrap();
        success(&command(
            root,
            &["check", "preview.fret", "--entry", "Preview"],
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
    let user_version = b"// locally edited\n@fret(1)\nexport template Panel { box; }\n";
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
    let untouched = fixture.workspace.join("ui/test/base/base.fret");
    let edited = fixture.workspace.join("ui/test/panel/nested/panel.fret");
    fs::write(&edited, "// Local work\n").unwrap();
    let before = fs::read(fixture.workspace.join(LOCK)).unwrap();
    fixture.manifest["recipes"][2]["files"][0] = asset(
        &fixture.registry,
        "base.fret",
        "base.fret",
        "@fret(1)\n\nexport template Leaf {\n    box {\n        width: 84px\n    }\n}\n",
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
    let old_widget = format!("{WIDGET}export template Extra {{ box {{ width: 17px; }} }}\n");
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
    failure(&fixture.install(&[]), "unknown element `widgets::Extra`");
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
            "undeclared dependency",
        ),
        (
            "@fret(1)\n\nimport \"../../unlisted.fret\"\n",
            "stays within its root",
        ),
        (
            "@fret(1)\n\nimport \"../unlisted.fret\"\n",
            "missing from the verified registry files",
        ),
        (
            "@fret(1)\n\ntemplate Main {\n    sprite {\n        src: \"https://example.org/tracker.png\"\n    }\n}\n",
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
fn native_cues_use_the_registry_asset_allowlist_and_copy_rewrite() {
    let mut fixture = Fixture::new();
    let recipe = |cue: &str| {
        format!(
            "@fret(1)\nexport template Panel {{ box {{ @cue(click, /* authored */ \"{cue}\", haptic: \"light\"); }} }}\n"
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
fn legacy_lock_prompts_for_rename_before_installing() {
    let fixture = Fixture::new();
    report(&fixture.install(&["--mode", "import"]));
    let lock = fixture.workspace.join(LOCK);
    let legacy = fixture.workspace.join("fret-registry.lock.json");
    let bytes = fs::read(&lock).unwrap();
    fs::rename(&lock, &legacy).unwrap();

    let output = fixture.install(&["--mode", "import"]);
    failure(&output, "rename fret-registry.lock.json to fret-lock.json");
    assert!(!lock.exists());
    assert_eq!(fs::read(&legacy).unwrap(), bytes);

    fs::rename(&legacy, &lock).unwrap();
    assert_eq!(
        report(&fixture.install(&["--mode", "import"]))["lock_changed"],
        false
    );
}

#[test]
fn legacy_mapping_only_lock_survives_rename_and_an_import_install() {
    let fixture = Fixture::new();
    let root = &fixture.workspace;
    fs::create_dir_all(root.join("vendor/manual")).unwrap();
    fs::write(
        root.join("vendor/manual/card.fret"),
        "@fret(1)\n\nexport template Card {\n    box\n}\n",
    )
    .unwrap();
    fs::write(
        root.join("entry.fret"),
        "@fret(1)\n\nimport \"@manual/ui/card.fret\"\ntemplate Main {\n    Card()\n}\n",
    )
    .unwrap();
    let legacy = root.join("fret-registry.lock.json");
    fs::write(
        &legacy,
        r#"{"schema_version":1,"packages":{"@manual/ui":"./vendor/manual/"}}"#,
    )
    .unwrap();
    failure(
        &fixture.install(&["--mode", "import"]),
        "rename fret-registry.lock.json to fret-lock.json",
    );
    fs::rename(legacy, root.join(LOCK)).unwrap();
    let check = || {
        success(&command(
            root,
            &["check", "entry.fret", "--entry", "Main"],
            &[],
        ))
    };
    check();
    success(&command(
        root,
        &["bindgen", "entry.fret", "--entry", "Main"],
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
fn stories_install_preserves_legacy_gallery_ownership_and_local_edits() {
    for (package, mode, dest) in [
        ("app", "import", ".fret/packages"),
        ("studio", "copy", "ui"),
    ] {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        let id = format!("@fret-ui/{package}");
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
        let gallery = format!("{dest}/fret-ui/{package}/gallery.fret");
        let original = "@fret(1)\n\nexport template Gallery {\n    box\n}\n";
        let sha256 = fret_tooling::sha256(original.as_bytes());
        let files = recipe["files"].as_array_mut().unwrap();
        files.push(
            json!({"path":"gallery.fret", "uri":format!("{id}/gallery.fret"), "sha256":sha256}),
        );
        files.sort_by(|a, b| a["path"].as_str().cmp(&b["path"].as_str()));
        legacy["files"][&gallery] = json!(sha256);
        let expected_record = legacy.clone();
        fs::write(&lock_path, lock.to_string()).unwrap();
        let edited_gallery = format!("// local edit\n{original}");
        fs::write(root.join(&gallery), &edited_gallery).unwrap();
        let index = root.join(format!("{dest}/fret-ui/{package}/index.fret"));
        let edited_index = format!("// local edit\n{}", fs::read_to_string(&index).unwrap());
        fs::write(&index, &edited_index).unwrap();

        let added = report(&command(
            root,
            &["add", "@fret-ui/stories", "--mode", mode],
            &[],
        ));
        assert!(
            added["preserved"]
                .as_array()
                .unwrap()
                .contains(&json!(format!("{dest}/fret-ui/{package}/index.fret")))
        );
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
        assert_eq!(
            report(&command(
                root,
                &["add", "@fret-ui/stories", "--mode", mode],
                &[]
            ))["lock_changed"],
            false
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
