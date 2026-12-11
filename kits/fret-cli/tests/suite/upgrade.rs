use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
    process::{Command, Output},
};

use fret_tooling::{registry_lock::FRET_LOCK_FILE as LOCK, sha256};
use serde_json::{Value, json};
use tempfile::TempDir;

const PACKAGE: &str = "@vendor/panel";
const ENTRY: &str = "src/panel.fret";
const SOURCE_FILE: &str = "panel.fret";
const ORIGINAL_DIRECTORY: &str = "vendor/vendor/panel";
const REGISTRY: &str = "registry/fret-registry.json";
const BASE: &str =
    "@fret(1)\n\nexport component Panel() {\n    row &panel(w: 80dp, opacity: 0.5)\n}\n";
const LOCAL: &str = "@fret(1)\n\nexport component Panel() {\n    col &frame {\n        // Keep the local layout note.\n        row &panel(w: 110dp, opacity: 0.5)\n    }\n}\n";

struct Fixture {
    root: TempDir,
}

impl Fixture {
    fn new() -> Self {
        let root = tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).unwrap();
        fs::create_dir(root.path().join("registry")).unwrap();
        let fixture = Self { root };
        fixture.revise("1.0.0", BASE);
        fixture
    }

    fn revise(&self, version: &str, source: &str) {
        fs::write(self.root.path().join("registry").join(SOURCE_FILE), source).unwrap();
        let manifest = json!({"schema_version": 1, "recipes": [{
            "id": PACKAGE, "version": version, "license": "MIT", "entry": ENTRY,
            "files": [{"path": ENTRY, "uri": SOURCE_FILE, "sha256": sha256(source.as_bytes())}]
        }]});
        fs::write(self.root.path().join(REGISTRY), manifest.to_string()).unwrap();
    }

    fn add(&self) -> Value {
        success_json(&self.command(&[
            "add", PACKAGE, "--mode", "import", "--dest", "vendor", "--from", "registry",
        ]))
    }

    fn command(&self, args: &[&str]) -> Output {
        Command::new(env!("CARGO_BIN_EXE_fret"))
            .current_dir(self.root.path().parent().unwrap())
            .args(args)
            .arg("--root")
            .arg(self.root.path())
            .output()
            .unwrap()
    }

    fn lock(&self) -> Vec<u8> {
        fs::read(self.root.path().join(LOCK)).unwrap()
    }

    fn active_directory(&self) -> PathBuf {
        let lock: Value = serde_json::from_slice(&self.lock()).unwrap();
        PathBuf::from(lock["packages"][PACKAGE].as_str().unwrap())
    }

    fn active_file(&self) -> PathBuf {
        self.root.path().join(self.active_directory()).join(ENTRY)
    }

    fn image(&self) -> BTreeMap<PathBuf, Option<Vec<u8>>> {
        fn capture(root: &Path, dir: &Path, paths: &mut BTreeMap<PathBuf, Option<Vec<u8>>>) {
            for entry in fs::read_dir(dir).unwrap() {
                let path = entry.unwrap().path();
                let relative = path.strip_prefix(root).unwrap().to_owned();
                if path.is_dir() {
                    paths.insert(relative, None);
                    capture(root, &path, paths);
                } else {
                    paths.insert(relative, Some(fs::read(path).unwrap()));
                }
            }
        }
        let mut paths = BTreeMap::new();
        capture(self.root.path(), self.root.path(), &mut paths);
        paths
    }
}

fn output_json(output: &Output, success: bool) -> Value {
    assert_eq!(
        output.status.success(),
        success,
        "stdout: {}\nstderr: {}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    serde_json::from_slice(&output.stdout).unwrap()
}

fn success_json(output: &Output) -> Value {
    output_json(output, true)
}

#[test]
fn import_diff_plan_apply_and_rollback_keep_local_cst_changes() {
    let fixture = Fixture::new();
    assert_eq!(fixture.add()["entry"], format!("{PACKAGE}/{ENTRY}"));
    assert_eq!(fixture.active_directory(), Path::new(ORIGINAL_DIRECTORY));
    let original = fixture.active_file();
    let original_lock = fixture.lock();
    let lock: Value = serde_json::from_slice(&original_lock).unwrap();
    let address = lock["install_projections"][PACKAGE].as_str().unwrap();
    let snapshot = fs::read(fixture.root.path().join(".fret-upgrade").join(address)).unwrap();
    assert_eq!(sha256(&snapshot), address);
    let snapshot: Value = serde_json::from_slice(&snapshot).unwrap();
    assert_eq!(
        snapshot["base_files"][ENTRY]["sha256"],
        sha256(BASE.as_bytes())
    );
    assert_eq!(
        snapshot["source"]["revision"],
        sha256(&fs::read(fixture.root.path().join(REGISTRY)).unwrap())
    );

    fs::write(&original, LOCAL).unwrap();
    fixture.revise("2.0.0", &BASE.replace("0.5", "0.8"));
    let before = fixture.image();
    let diff = success_json(&fixture.command(&["diff", "panel", "--format=json"]));
    assert_eq!(diff["status"], "different");
    assert_eq!(diff["package"], PACKAGE);
    assert_eq!(diff["files"][0]["path"], ENTRY);
    assert_eq!(diff["local_drift"][0]["path"], ENTRY);
    assert!(
        diff["files"][0]["local_changes"]
            .as_array()
            .unwrap()
            .iter()
            .any(|change| {
                change["kind"] == "wrap"
                    && change["address"].as_array().unwrap().last().unwrap() == "&panel"
            })
    );
    let human = fixture.command(&["diff", PACKAGE, "--format", "human"]);
    assert!(human.status.success(), "{human:?}");
    assert!(String::from_utf8_lossy(&human.stdout).contains("local Wrap"));

    let plan = success_json(&fixture.command(&["upgrade", "--plan", PACKAGE, "--format=json"]));
    assert_eq!(plan["status"], "planned");
    assert_eq!(plan["before"]["version"], "1.0.0");
    assert_eq!(plan["upstream"]["version"], "2.0.0");
    assert_eq!(plan["conflicts"], json!([]));
    let source = plan["files"]
        .as_array()
        .unwrap()
        .iter()
        .find(|file| file["path"] == ENTRY)
        .unwrap();
    assert_eq!(source["upstream_changes"][0]["kind"], "edit");
    assert_eq!(fixture.image(), before);

    let applied = success_json(&fixture.command(&["upgrade", PACKAGE, "--apply", "--format=json"]));
    assert_eq!(applied["status"], "applied");
    assert_eq!(applied["candidate_directory"], plan["candidate_directory"]);
    assert_eq!(
        fixture.active_directory(),
        Path::new(plan["candidate_directory"].as_str().unwrap()),
    );
    assert_ne!(fixture.active_file(), original);
    assert_eq!(fs::read_to_string(&original).unwrap(), LOCAL);
    assert_eq!(
        fs::read_to_string(fixture.active_file()).unwrap(),
        LOCAL.replace("0.5", "0.8"),
    );
    let checked = fixture.command(&["check", &format!("{PACKAGE}/{ENTRY}")]);
    assert!(checked.status.success(), "{checked:?}");
    let after = fixture.image();
    let noop = success_json(&fixture.command(&["upgrade", PACKAGE, "--apply", "--format=json"]));
    assert_eq!(noop["status"], "no_op");
    assert_eq!(noop["local_drift"], json!([]));
    let rerun_add = fixture.add();
    assert_eq!(rerun_add["lock_changed"], false);
    assert_eq!(rerun_add["written"], json!([]));
    assert_eq!(fixture.image(), after);

    let rolled_back =
        success_json(&fixture.command(&["upgrade", PACKAGE, "--rollback", "--format=json"]));
    assert_eq!(rolled_back["status"], "rolled_back");
    assert_eq!(fixture.lock(), original_lock);
    assert_eq!(fixture.active_file(), original);
    assert_eq!(fs::read_to_string(&original).unwrap(), LOCAL);
    let after_rollback = fixture.image();
    let noop = success_json(&fixture.command(&["upgrade", PACKAGE, "--rollback", "--format=json"]));
    assert_eq!(noop["status"], "no_op");
    assert_eq!(fixture.image(), after_rollback);
    assert_eq!(
        success_json(&fixture.command(&["upgrade", PACKAGE, "--apply", "--format=json"]))["status"],
        "applied",
    );
    assert_eq!(fixture.image(), after);
}

#[test]
fn conflicting_upgrade_reports_both_edits_without_writing() {
    let fixture = Fixture::new();
    fixture.add();
    fs::write(fixture.active_file(), BASE.replace("80dp", "110dp")).unwrap();
    fixture.revise("2.0.0", &BASE.replace("80dp", "120dp"));
    let before = fixture.image();
    for args in [
        &["diff", PACKAGE, "--from", "registry", "--format=json"][..],
        &["upgrade", PACKAGE, "--plan", "--format=json"],
        &["upgrade", PACKAGE, "--apply", "--format=json"],
    ] {
        let report = output_json(&fixture.command(args), false);
        assert_eq!(report["status"], "conflict");
        let conflict = &report["conflicts"][0];
        assert_eq!(conflict["kind"], "edit_edit");
        assert_eq!(conflict["path"], ENTRY);
        assert!(
            conflict["address"]
                .as_array()
                .unwrap()
                .iter()
                .any(|part| part == "&panel")
        );
        for (side, width) in [("base", "80dp"), ("local", "110dp"), ("upstream", "120dp")] {
            assert!(conflict[side].as_str().unwrap().contains(width));
        }
        assert_eq!(fixture.image(), before);
    }
}

#[test]
fn invalid_staged_merge_leaves_the_active_package_and_store_unchanged() {
    let fixture = Fixture::new();
    fixture.add();
    fs::write(fixture.active_file(), BASE.replace("80dp", "true")).unwrap();
    fixture.revise("2.0.0", &BASE.replace("0.5", "0.8"));
    let before = fixture.image();
    let plan = success_json(&fixture.command(&["upgrade", PACKAGE, "--plan", "--format=json"]));
    assert_eq!(plan["status"], "planned");
    let failure = output_json(
        &fixture.command(&["upgrade", PACKAGE, "--apply", "--format=json"]),
        false,
    );
    assert_eq!(failure["status"], "failed");
    assert!(
        failure["error"]
            .as_str()
            .unwrap()
            .contains("candidate validation failed")
    );
    assert_eq!(failure["conflicts"], json!([]));
    assert_eq!(fixture.image(), before);
}

#[test]
fn unrelated_builtin_import_preserves_the_active_projection_and_blocks_stale_rollback() {
    let fixture = Fixture::new();
    fixture.add();
    fixture.revise("2.0.0", &BASE.replace("0.5", "0.8"));
    success_json(&fixture.command(&["upgrade", PACKAGE, "--apply", "--format=json"]));
    let upgraded: Value = serde_json::from_slice(&fixture.lock()).unwrap();
    let icons = "@fret_ui/icons";
    success_json(&fixture.command(&["add", icons, "--mode", "import"]));
    let lock: Value = serde_json::from_slice(&fixture.lock()).unwrap();
    assert_eq!(lock["packages"][PACKAGE], upgraded["packages"][PACKAGE]);
    assert_eq!(
        lock["install_projections"][PACKAGE],
        upgraded["install_projections"][PACKAGE]
    );
    assert!(lock["install_projections"][icons].is_string());

    let before = fixture.image();
    let builtin = success_json(&fixture.command(&["upgrade", icons, "--apply", "--format=json"]));
    assert_eq!(builtin["status"], "no_op");
    assert_eq!(builtin["before"], builtin["upstream"]);
    let stale = output_json(
        &fixture.command(&["upgrade", PACKAGE, "--rollback", "--format=json"]),
        false,
    );
    assert!(stale["error"].as_str().unwrap().contains("lock changed"));
    assert_eq!(fixture.image(), before);
}

#[test]
fn legacy_import_reseeds_from_verified_registry_bytes_and_keeps_its_edits() {
    let fixture = Fixture::new();
    fixture.add();
    let mut lock: Value = serde_json::from_slice(&fixture.lock()).unwrap();
    lock.as_object_mut().unwrap().remove("install_projections");
    fs::remove_dir_all(fixture.root.path().join(".fret-upgrade")).unwrap();
    fs::write(fixture.root.path().join(LOCK), lock.to_string()).unwrap();
    fs::write(fixture.active_file(), LOCAL).unwrap();

    let before = fixture.image();
    let unpinned = output_json(&fixture.command(&["diff", PACKAGE, "--format=json"]), false);
    assert!(
        unpinned["error"]
            .as_str()
            .unwrap()
            .contains("no recorded projection")
    );
    assert_eq!(fixture.image(), before);
    assert_eq!(fixture.add()["lock_changed"], true);
    assert_eq!(fs::read_to_string(fixture.active_file()).unwrap(), LOCAL);
    let diff = success_json(&fixture.command(&["diff", PACKAGE, "--format=json"]));
    assert_eq!(diff["local_drift"], json!([]));
    assert_eq!(diff["files"][0]["base_sha256"], sha256(BASE.as_bytes()));
}

#[test]
fn registry_outputs_cannot_take_over_the_upgrade_store() {
    let fixture = Fixture::new();
    let before = fixture.image();
    let output = fixture.command(&[
        "add",
        PACKAGE,
        "--from",
        "registry",
        "--dest",
        ".fret-upgrade",
    ]);
    assert!(!output.status.success(), "{output:?}");
    assert!(String::from_utf8_lossy(&output.stderr).contains("output paths collide"));
    assert_eq!(fixture.image(), before);
}

#[test]
fn external_registry_revisions_require_explicit_verified_sources() {
    let fixture = Fixture::new();
    let sibling = tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).unwrap();
    let registry = sibling.path().join("catalog");
    fs::rename(fixture.root.path().join("registry"), &registry).unwrap();
    let from = registry.to_str().unwrap();
    success_json(&fixture.command(&["add", PACKAGE, "--mode", "import", "--from", from]));
    let before = fixture.image();
    let local = success_json(&fixture.command(&["diff", PACKAGE, "--format=json"]));
    assert_eq!(local["status"], "no_op");
    let missing = output_json(
        &fixture.command(&["upgrade", PACKAGE, "--plan", "--format=json"]),
        false,
    );
    assert!(missing["error"].as_str().unwrap().contains("pass --from"));
    fs::write(registry.join(SOURCE_FILE), BASE.replace("0.5", "0.8")).unwrap();
    let corrupt = output_json(
        &fixture.command(&[
            "upgrade",
            PACKAGE,
            "--apply",
            "--from",
            from,
            "--format=json",
        ]),
        false,
    );
    assert!(corrupt["error"].as_str().unwrap().contains("checksum"));
    assert_eq!(fixture.image(), before);
}

#[test]
fn upgrade_compiles_against_the_locked_generation_of_each_dependency() {
    let fixture = Fixture::new();
    let dependency = "@vendor/detail";
    let revise = |version: &str, width: &str| {
        let panel = format!(
            "@fret(1)\nimport \"{dependency}/detail.fret\" as detail\n\
             export component Panel() {{ detail::Detail() }}\n"
        );
        let detail = format!("@fret(1)\nexport component Detail() {{ row(w: {width}) }}\n");
        let registry = fixture.root.path().join("registry");
        fs::write(registry.join(SOURCE_FILE), &panel).unwrap();
        fs::write(registry.join("detail.fret"), &detail).unwrap();
        let manifest = json!({"schema_version": 1, "recipes": [
            {
                "id": PACKAGE, "version": version, "license": "MIT", "entry": ENTRY,
                "dependencies": [{"recipe": dependency, "version": version}],
                "files": [{"path": ENTRY, "uri": SOURCE_FILE, "sha256": sha256(panel.as_bytes())}]
            },
            {
                "id": dependency, "version": version, "license": "MIT", "entry": "src/detail.fret",
                "files": [{"path": "src/detail.fret", "uri": "detail.fret", "sha256": sha256(detail.as_bytes())}]
            }
        ]});
        fs::write(fixture.root.path().join(REGISTRY), manifest.to_string()).unwrap();
    };
    revise("1.0.0", "80dp");
    fixture.add();
    revise("2.0.0", "120dp");
    let before = fixture.image();
    let mismatch = output_json(
        &fixture.command(&["upgrade", PACKAGE, "--apply", "--format=json"]),
        false,
    );
    assert!(
        mismatch["error"]
            .as_str()
            .unwrap()
            .contains("upgrade the dependency first")
    );
    assert_eq!(fixture.image(), before);
    let applied =
        success_json(&fixture.command(&["upgrade", dependency, "--apply", "--format=json"]));
    assert_eq!(applied["status"], "applied");
    let applied = success_json(&fixture.command(&["upgrade", PACKAGE, "--apply", "--format=json"]));
    assert_eq!(applied["status"], "applied");
    let checked = fixture.command(&["check", &format!("{PACKAGE}/{ENTRY}")]);
    assert!(checked.status.success(), "{checked:?}");
}
