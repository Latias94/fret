use std::{collections::BTreeMap, io};

use fret_tooling::{
    registry_lock::read_package_mappings,
    sha256,
    upgrade::{
        ChangeKind, ConflictKind, FileTree, ProjectionSource, UpgradeError, UpgradeFs,
        UpgradeState, apply, diff, merge, plan, rollback,
    },
};

const PACKAGE: &str = "@vendor/ui";
const LOCK: &[u8] = br#"{
  "schema_version": 1,
  "packages": { "@vendor/ui": "imports/vendor/ui" },
  "installs": [],
  "host_metadata": { "keep": true }
}"#;
const BASE: &str = concat!(
    "@fret(1)\r\n",
    "skin PanelSkin {\r\n",
    "    when .hover {\r\n",
    "        color: #fff\r\n",
    "        opacity: 0.5\r\n",
    "    }\r\n",
    "}\r\n",
    "\r\n",
    "export component Panel() {\r\n",
    "    /// The public panel.\r\n",
    "    row &panel(skin: PanelSkin, w: 80px) {\r\n",
    "        text(\"base\") as export part caption: Skin<Typography>\r\n",
    "    }\r\n",
    "}\r\n",
);

fn source(version: &str) -> ProjectionSource {
    ProjectionSource {
        package: PACKAGE.into(),
        version: version.into(),
        revision: format!("registry-{version}"),
        entry: "src/panel.fret".into(),
    }
}

const MANIFEST: &str = r#"[package]
name = "@vendor/ui"
version = "1.0.0"
role = "library"
[exports]
"." = "src/panel.fret"
"#;

fn tree(text: &str) -> FileTree {
    BTreeMap::from([
        ("fret.toml".into(), MANIFEST.as_bytes().to_vec()),
        ("src/panel.fret".into(), text.as_bytes().to_vec()),
        ("icons/mark.bin".into(), vec![0xff, 0, 0xfe]),
    ])
}

fn state(text: &str) -> UpgradeState {
    let mut installed = UpgradeState::capture(LOCK, source("1"), &tree(BASE), &tree(BASE)).unwrap();
    installed.files = tree(text);
    installed
}

#[test]
fn snapshot_pins_installed_and_pristine_bytes_independently_and_reads_schema_one() {
    let local = BASE.replace("80px", "110px");
    let installed = UpgradeState::capture(LOCK, source("1"), &tree(BASE), &tree(&local)).unwrap();
    let snapshot = installed.projection().unwrap();
    assert_eq!(snapshot.source, source("1"));
    assert_eq!(
        snapshot.installed_files["src/panel.fret"],
        sha256(local.as_bytes())
    );
    assert_eq!(
        snapshot.base_files["src/panel.fret"].sha256,
        sha256(BASE.as_bytes())
    );
    assert_eq!(
        snapshot.base_files["src/panel.fret"]
            .cst
            .as_ref()
            .unwrap()
            .grammar_revision,
        1
    );
    assert!(snapshot.base_files["icons/mark.bin"].cst.is_none());
    assert_eq!(
        read_package_mappings(&installed.lock).unwrap(),
        read_package_mappings(LOCK).unwrap()
    );
    assert_eq!(
        UpgradeState::capture(LOCK, source("1"), &tree(BASE), &tree(&local)).unwrap(),
        installed
    );
    let mut forged = installed.clone();
    forged.base.get_mut("src/panel.fret").unwrap().push(b' ');
    assert!(matches!(
        plan(&forged, &source("2"), &tree(BASE)),
        Err(UpgradeError::Integrity(_))
    ));
    forged = installed;
    forged.snapshot.push(b'\n');
    assert!(matches!(
        plan(&forged, &source("2"), &tree(BASE)),
        Err(UpgradeError::Integrity(_))
    ));
}

#[test]
fn independent_properties_merge_losslessly_in_both_directions() {
    let local = BASE
        .replace("color: #fff", "color: #acf // local tint")
        .replace("w: 80px", "w: 110px, h: 44px");
    let upstream = BASE
        .replace("opacity: 0.5", "opacity: 0.8")
        .replace("skin: PanelSkin", "skin: PanelSkin, pad: 4px");
    let result = merge(BASE, &local, &upstream).unwrap();
    assert_eq!(result.conflicts, vec![]);
    assert_eq!(
        result.output,
        local
            .replace("opacity: 0.5", "opacity: 0.8")
            .replace("skin: PanelSkin", "skin: PanelSkin, pad: 4px")
    );
    let reverse = merge(BASE, &upstream, &local).unwrap();
    assert!(reverse.conflicts.is_empty());
    assert!(diff(&result.output, &reverse.output).unwrap().is_empty());
}

#[test]
fn inserted_items_keep_unattached_comments_and_inline_list_boundaries() {
    let base = concat!(
        "\u{feff}@fret(1)\r\n",
        "skin PanelSkin {\r\n",
        "    opacity: 0.8\r\n",
        "    // This comment belongs to the containing skin.\r\n\r\n",
        "    bg: #fff\r\n",
        "}\r\n",
        "component Panel() {\r\n",
        "    row &empty {} row &sibling(opacity: 1.0)\r\n",
        "}\r\n",
    );
    let local = base
        .replace("opacity: 0.8", "opacity /* local note */ : 0.4")
        .replace("opacity: 1.0", "opacity: 0.5");
    let upstream = base
        .replace("    bg: #fff", "    color: #abc\r\n    bg: #fff")
        .replace(
            "row &empty {} row &sibling",
            "row &empty\r\n    row &sibling",
        );
    let result = merge(base, &local, &upstream).unwrap();
    assert!(result.conflicts.is_empty(), "{:?}", result.conflicts);
    assert_eq!(
        result.output,
        upstream
            .replace("opacity: 0.8", "opacity /* local note */ : 0.4")
            .replace("opacity: 1.0", "opacity: 0.5")
    );
}

#[test]
fn moving_a_node_does_not_reindent_multiline_literal_bytes() {
    let base = "@fret(1)\ncomponent Panel() {\n    text &caption(r#\"first\n    second\"#)\n}\n";
    let local = base.replace("first", "custom");
    let upstream = "@fret(1)\ncomponent Panel() {\n    col {\n        text &caption(r#\"first\n    second\"#)\n    }\n}\n";
    let result = merge(base, &local, upstream).unwrap();
    assert!(result.conflicts.is_empty(), "{:?}", result.conflicts);
    assert_eq!(result.output, upstream.replace("first", "custom"));
}

#[test]
fn named_actuals_attachments_and_local_when_merge() {
    let base = "@fret(1)\ncomponent Panel() { row &panel(w: 80px, h: 20px) }\n";
    let local = base.replace("w: 80px", "w: 110px, opacity: 0.5");
    let upstream = base.replace(
        "h: 20px)",
        "h: 30px, pad: 4px) as export part panel: Skin<Paint> { when .hover { opacity: 0.9 } }",
    );
    let result = merge(base, &local, &upstream).unwrap();
    assert!(result.conflicts.is_empty(), "{:?}", result.conflicts);
    assert_eq!(
        result.output,
        upstream.replace("w: 80px", "w: 110px, opacity: 0.5")
    );
    assert!(fret_syntax::parse(&result.output).is_ok());

    let base = "@fret(1)\ncomponent Panel() { row &panel }\n";
    let local = base.replace("&panel", "&panel @focus(scope: .trap)");
    let upstream = base.replace("&panel", "&panel as export part panel: Skin<Paint>");
    let result = merge(base, &local, &upstream).unwrap();
    assert!(result.conflicts.is_empty(), "{:?}", result.conflicts);
    assert!(result.output.contains("@focus(scope: .trap)"));
    assert!(result.output.contains("as export part panel: Skin<Paint>"));
    assert!(fret_syntax::parse(&result.output).is_ok());
}

#[test]
fn appended_actual_preserves_a_local_trailing_comment() {
    let base = "@fret(1)\ncomponent Panel() {\n    row &panel(\n        w: 80px\n    )\n}\n";
    let local = base.replace("w: 80px", "w: 110px // keep this note");
    let upstream = base.replace("w: 80px", "w: 80px,\n        h: 20px");
    let result = merge(base, &local, &upstream).unwrap();
    assert!(result.conflicts.is_empty(), "{:?}", result.conflicts);
    assert_eq!(
        result.output,
        upstream.replace("w: 80px,", "w: 110px, // keep this note")
    );
}

#[test]
fn handle_wrap_and_part_unwrap_keep_customizations() {
    let wrapped = BASE
        .replace(
            "    /// The public panel.\r\n",
            "    col &frame {\r\n        /// The public panel.\r\n",
        )
        .replace("    row &panel", "        row &panel")
        .replace(
            "Typography>\r\n    }\r\n",
            "Typography>\r\n        }\r\n    }\r\n",
        );
    let local = BASE.replace("80px", "110px");
    let result = merge(BASE, &local, &wrapped).unwrap();
    assert!(result.conflicts.is_empty(), "{:?}", result.conflicts);
    assert!(result.output.contains("col &frame"));
    assert!(result.output.contains("w: 110px"));
    assert_eq!(result.output.matches("/// The public panel.").count(), 1);
    assert!(diff(BASE, &wrapped).unwrap().iter().any(|change| {
        change.kind == ChangeKind::Wrap && change.address.last().unwrap() == "&panel"
    }));
    let wrapped_part = BASE.replace(
        "        text(\"base\") as export part caption: Skin<Typography>",
        "        row {\r\n            text(\"base\") as export part caption: Skin<Typography>\r\n        }",
    );
    let local = wrapped_part.replace("\"base\"", "\"custom\"");
    let result = merge(&wrapped_part, &local, BASE).unwrap();
    assert!(result.conflicts.is_empty(), "{:?}", result.conflicts);
    assert_eq!(result.output, BASE.replace("\"base\"", "\"custom\""));
    assert!(diff(&wrapped_part, BASE).unwrap().iter().any(|change| {
        change.kind == ChangeKind::Unwrap && change.address.last().unwrap() == "export part caption"
    }));
    let result = merge(&wrapped_part, BASE, &local).unwrap();
    assert_eq!(result.output, BASE.replace("\"base\"", "\"custom\""));
}

#[test]
fn declaration_and_slot_keys_are_not_source_positions() {
    let base = r#"@fret(1)
struct Dimensions { width: Int = 1, height: Int = 2 }
enum Tone { Light, Dark }
tokens PanelTokens { space { small: Length = 2px; large: Length = 4px } }
theme dim for PanelTokens { space { small = 4px; large = 8px } }
skin PanelSkin { when .hover { w: 20px; h: 30px } }
keyframes pulse { from { opacity: 0 }; to { opacity: 1.0 } }
component Panel() { row { slot content { text("base") } } }
"#;
    let local = base
        .replace("width: Int = 1", "width: Int = 10")
        .replace("w: 20px", "w: 42px")
        .replace("small: Length = 2px", "small: Length = 3px")
        .replace("small = 4px", "small = 5px")
        .replace("opacity: 0", "opacity: 0.5")
        .replace("\"base\"", "\"custom\"");
    let upstream = base
        .replace("height: Int = 2", "height: Int = 23")
        .replace("Light, Dark", "Light, Dark, HighContrast")
        .replace("h: 30px", "h: 60px")
        .replace("large: Length = 4px", "large: Length = 6px")
        .replace("large = 8px", "large = 9px")
        .replace("opacity: 1.0", "opacity: 0.9")
        .replace("row { slot content", "row { col { slot content")
        .replace("text(\"base\") } } }", "text(\"base\") } } } }");
    let result = merge(base, &local, &upstream).unwrap();
    assert!(result.conflicts.is_empty(), "{:?}", result.conflicts);
    for expected in [
        "width: Int = 10",
        "height: Int = 23",
        "HighContrast",
        "w: 42px",
        "h: 60px",
        "small: Length = 3px; large: Length = 6px",
        "small = 5px; large = 9px",
        "opacity: 0.5",
        "opacity: 0.9",
        "col { slot content { text(\"custom\") } }",
    ] {
        assert!(
            result.output.contains(expected),
            "{expected:?} in {}",
            result.output
        );
    }
    assert!(diff(base, &upstream).unwrap().iter().any(|change| {
        change.kind == ChangeKind::Wrap && change.address.last().unwrap() == "slot content"
    }));
}

#[test]
fn actual_and_when_edits_report_conflicts_at_their_exact_slots() {
    let base = "@fret(1)\ncomponent Panel() { row &panel(w: 80px) { when .hover { bg: #fff } } }\n";
    let local = base.replace("80px", "110px").replace("#fff", "#abc");
    let upstream = base.replace("80px", "90px").replace("#fff", "#123");
    let conflict = merge(base, &local, &upstream).unwrap();
    assert_eq!(conflict.output, local);
    assert_eq!(conflict.conflicts.len(), 2);
    assert!(
        conflict
            .conflicts
            .iter()
            .all(|conflict| conflict.kind == ConflictKind::EditEdit)
    );
    for address in [
        &["component Panel", "&panel", "when .hover", "bg"][..],
        &["component Panel", "&panel", "w"],
    ] {
        assert!(
            conflict
                .conflicts
                .iter()
                .any(|conflict| conflict.address == address)
        );
    }

    let base = "@fret(1)\ncomponent Panel() { row &panel }\n";
    let local = base.replace("&panel", "&panel(w: 80px)");
    let upstream = base.replace("&panel", "&panel(w: 90px)");
    let result = merge(base, &local, &upstream).unwrap();
    assert_eq!(result.output, local);
    assert_eq!(result.conflicts.len(), 1);
    assert_eq!(result.conflicts[0].kind, ConflictKind::AddAdd);
    assert_eq!(
        result.conflicts[0].address,
        ["component Panel", "&panel", "w"]
    );
}

#[test]
fn deletion_against_edit_and_divergent_wrap_preserve_local() {
    let local = BASE.replace("80px", "110px");
    let (prefix, _) = BASE.split_once("    /// The public panel.").unwrap();
    let removed = format!("{prefix}    row {{}}\r\n}}\r\n");
    let result = merge(BASE, &local, &removed).unwrap();
    assert_eq!(result.output, local);
    assert!(
        result
            .conflicts
            .iter()
            .any(|conflict| conflict.kind == ConflictKind::DeleteEdit)
    );

    let left = BASE
        .replace(
            "    row &panel(skin: PanelSkin, w: 80px) {",
            "    col &left { row &panel(skin: PanelSkin, w: 80px) {",
        )
        .replace("Typography>\r\n    }\r\n", "Typography>\r\n    } }\r\n");
    let right = left.replace("&left", "&right");
    let result = merge(BASE, &left, &right).unwrap();
    assert_eq!(result.output, left);
    assert!(result.conflicts.iter().any(|conflict| {
        conflict.kind == ConflictKind::MoveMove
            && conflict
                .address
                .last()
                .is_some_and(|address| address == "&panel")
    }));
}

#[test]
fn conflicting_value_is_structured_and_never_published() {
    let local = BASE.replace("80px", "110px");
    let upstream = BASE.replace("80px", "90px");
    let before = state(&local);
    let upgrade = plan(&before, &source("2"), &tree(&upstream)).unwrap();
    let (path, conflict) = upgrade.conflicts().next().unwrap();
    assert_eq!(path, "src/panel.fret");
    assert_eq!(conflict.kind, ConflictKind::EditEdit);
    assert_eq!(conflict.address, ["component Panel", "&panel", "w"]);
    assert_eq!(conflict.base.as_deref(), Some("w: 80px"));
    assert_eq!(conflict.local.as_deref(), Some("w: 110px"));
    assert_eq!(conflict.upstream.as_deref(), Some("w: 90px"));
    assert_eq!(
        upgrade.candidate().files["src/panel.fret"],
        local.as_bytes()
    );
    let mut fs = MemoryFs::new(before.clone());
    assert!(matches!(
        apply(&mut fs, &upgrade),
        Err(UpgradeError::Conflicts)
    ));
    assert_eq!(fs.current, before);
    assert_eq!(fs.writes, 0);
}

#[test]
fn apply_rejects_mid_write_fault_and_semantically_invalid_candidate() {
    let before = state(BASE);
    let upgraded = BASE.replace("80px", "90px");
    let upgrade = plan(&before, &source("2"), &tree(&upgraded)).unwrap();
    let mut fs = MemoryFs::new(before.clone());
    fs.fail_write = Some(2);
    assert!(matches!(apply(&mut fs, &upgrade), Err(UpgradeError::Io(_))));
    assert_eq!(fs.writes, 2);
    assert_eq!(fs.current, before);

    let invalid = BASE.replace("w: 80px", "w: true");
    let upgrade = plan(&before, &source("2"), &tree(&invalid)).unwrap();
    let mut fs = MemoryFs::new(before.clone());
    assert!(
        matches!(
            apply(&mut fs, &upgrade),
            Err(UpgradeError::Validation { .. })
        ),
        "width with a Boolean value must fail the Fret check"
    );
    assert_eq!(fs.writes, tree(BASE).len());
    assert_eq!(fs.current, before);
}

#[test]
fn apply_rolls_back_and_reapplies_exactly_then_noops() {
    let local = BASE.replace("80px", "110px");
    let upstream = tree(&BASE.replace("opacity: 0.5", "opacity: 0.8"));
    let next = source("2");
    let before = state(&local);
    let upgrade = plan(&before, &next, &upstream).unwrap();
    assert_eq!(upgrade.local_drift().len(), 1);
    let mut fs = MemoryFs::new(before.clone());
    let receipt = apply(&mut fs, &upgrade).unwrap().unwrap();
    let after = fs.current.clone();
    assert_ne!(before.lock, after.lock);
    assert_ne!(before.snapshot, after.snapshot);
    assert_eq!(
        after.files["src/panel.fret"],
        local.replace("opacity: 0.5", "opacity: 0.8").as_bytes()
    );
    assert_eq!(after.base, upstream);
    rollback(&mut fs, &receipt).unwrap();
    assert_eq!(fs.current, before);
    apply(&mut fs, &upgrade).unwrap().unwrap();
    assert_eq!(fs.current, after);
    let second = plan(&after, &next, &upstream).unwrap();
    assert!(second.is_empty());
    assert!(second.files().is_empty());
    let writes = fs.writes;
    assert!(apply(&mut fs, &second).unwrap().is_none());
    assert_eq!(fs.writes, writes);
    assert_eq!(fs.current, after);

    let third = tree(
        &String::from_utf8(upstream["src/panel.fret"].clone())
            .unwrap()
            .replace("80px", "120px"),
    );
    let third = plan(&after, &source("3"), &third).unwrap();
    assert_eq!(
        third.conflicts().next().unwrap().1.local.as_deref(),
        Some("w: 110px")
    );
}

#[test]
fn stale_inputs_and_publication_faults_do_not_clobber_local_bytes() {
    let before = state(BASE);
    let upgrade = plan(&before, &source("2"), &tree(&BASE.replace("80px", "90px"))).unwrap();
    let mut fs = MemoryFs::new(before.clone());
    fs.fail_publish = true;
    assert!(matches!(apply(&mut fs, &upgrade), Err(UpgradeError::Io(_))));
    assert_eq!(fs.current, before);
    assert_eq!(fs.writes, tree(BASE).len());

    fs.fail_publish = false;
    fs.corrupt_stage = true;
    assert!(matches!(
        apply(&mut fs, &upgrade),
        Err(UpgradeError::StageMismatch)
    ));
    assert_eq!(fs.current, before);
    fs.corrupt_stage = false;

    fs.current
        .files
        .insert("note.txt".into(), b"local edit".to_vec());
    let stale = fs.current.clone();
    assert!(matches!(apply(&mut fs, &upgrade), Err(UpgradeError::Stale)));
    assert_eq!(fs.current, stale);

    fs.current = before;
    let receipt = apply(&mut fs, &upgrade).unwrap().unwrap();
    fs.current
        .files
        .insert("note.txt".into(), b"post-apply edit".to_vec());
    let stale = fs.current.clone();
    assert!(matches!(
        rollback(&mut fs, &receipt),
        Err(UpgradeError::Stale)
    ));
    assert_eq!(fs.current, stale);
}

#[test]
fn staged_package_cannot_import_a_removed_module() {
    let entry = "@fret(1)\nimport { Shared } from \"./shared.fret\"\nexport component Panel() { Shared() }\n";
    let shared = "@fret(1)\nexport component Shared() { row() }\n";
    let mut files = tree(entry);
    files.insert("src/shared.fret".into(), shared.as_bytes().to_vec());
    let before = UpgradeState::capture(LOCK, source("1"), &files, &files).unwrap();
    let upgrade = plan(&before, &source("2"), &tree(entry)).unwrap();
    let mut fs = MemoryFs::new(before.clone());
    assert!(matches!(
        apply(&mut fs, &upgrade),
        Err(UpgradeError::Validation { .. })
    ));
    assert_eq!(fs.current, before);
}

#[test]
fn upgraded_library_checks_use_palettes_in_the_staged_package() {
    let panel = "@fret(1)\nimport \"./themes/nord_dark.fret\" as palette\nexport component Panel() { row(opacity: $palette::Palette.opacity) @theme(apply: palette::dark) }\n";
    let palette = "@fret(1)\nexport tokens Palette { opacity: Ratio = 0.6 }\nexport theme dark for Palette { opacity = 0.8 }\n";
    let mut files = tree(panel);
    files.insert(
        "src/themes/nord_dark.fret".into(),
        palette.as_bytes().to_vec(),
    );
    let before = UpgradeState::capture(LOCK, source("1"), &files, &files).unwrap();
    let mut fs = MemoryFs::new(before.clone());
    let without_palette = plan(&before, &source("2"), &tree(panel)).unwrap();
    assert!(matches!(
        apply(&mut fs, &without_palette),
        Err(UpgradeError::Validation { message, .. }) if message.contains("themes/nord_dark.fret")
    ));
    assert_eq!(fs.current, before);

    files.insert("src/panel.fret".into(), format!("{panel}\n").into_bytes());
    let update = plan(&before, &source("2"), &files).unwrap();
    apply(&mut fs, &update).unwrap().unwrap();
}

#[test]
fn file_additions_removals_and_local_only_assets_show_correct_provenance() {
    let mut base = tree(BASE);
    base.insert(
        "src/obsolete.fret".into(),
        b"@fret(1)\ncomponent Obsolete() { row {} }\n".to_vec(),
    );
    let mut before = UpgradeState::capture(LOCK, source("1"), &base, &base).unwrap();
    before
        .files
        .insert("notes.txt".into(), b"keep local file".to_vec());
    let mut upstream = tree(BASE);
    upstream.insert(
        "src/new.fret".into(),
        b"@fret(1)\ncomponent NewPanel() { row {} }\n".to_vec(),
    );
    let upgrade = plan(&before, &source("2"), &upstream).unwrap();
    assert!(upgrade.conflicts().next().is_none());
    let added = upgrade
        .files()
        .iter()
        .find(|file| file.path == "src/new.fret")
        .unwrap();
    let removed = upgrade
        .files()
        .iter()
        .find(|file| file.path == "src/obsolete.fret")
        .unwrap();
    assert!(
        added.upstream_changes.iter().any(
            |change| change.kind == ChangeKind::Add && change.address == ["component NewPanel"]
        )
    );
    assert!(removed.upstream_changes.iter().any(
        |change| change.kind == ChangeKind::Remove && change.address == ["component Obsolete"]
    ));
    let mut fs = MemoryFs::new(before);
    apply(&mut fs, &upgrade).unwrap().unwrap();
    assert!(!fs.current.files.contains_key("src/obsolete.fret"));
    assert_eq!(fs.current.files["notes.txt"], b"keep local file");
    let snapshot = fs.current.projection().unwrap();
    assert!(!snapshot.base_files.contains_key("notes.txt"));
    assert_eq!(
        snapshot.installed_files["notes.txt"],
        sha256(b"keep local file")
    );
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn native_transaction_switches_import_and_snapshot_then_restores_the_original() {
    use fret_tooling::upgrade::{NativeUpgradeFs, UpgradeReceipt};
    use std::{fs, path::PathBuf};

    struct Workspace(PathBuf);
    impl Drop for Workspace {
        fn drop(&mut self) {
            fs::remove_dir_all(&self.0).unwrap();
        }
    }
    let root = PathBuf::from(env!("CARGO_TARGET_TMPDIR"))
        .join(format!("native-upgrade-{}", std::process::id()));
    fs::create_dir(&root).unwrap();
    let root = Workspace(root);
    let original = root.0.join("imports/vendor/ui");
    fs::create_dir_all(original.join("icons")).unwrap();
    fs::create_dir_all(original.join("src")).unwrap();
    fs::create_dir(original.join("empty")).unwrap();
    for (path, bytes) in tree(BASE) {
        fs::write(original.join(path), bytes).unwrap();
    }
    fs::write(root.0.join("fret-lock.json"), LOCK).unwrap();

    let mut disk = NativeUpgradeFs::new(&root.0, PACKAGE).unwrap();
    disk.record_install(source("1"), &tree(BASE)).unwrap();
    let local = BASE.replace("80px", "110px");
    fs::write(original.join("src/panel.fret"), &local).unwrap();
    let before = disk.read().unwrap();

    let invalid = BASE.replace("w: 80px", "w: true");
    let invalid = plan(&before, &source("2"), &tree(&invalid)).unwrap();
    assert!(matches!(
        apply(&mut disk, &invalid),
        Err(UpgradeError::Conflicts)
    ));
    assert_eq!(disk.read().unwrap(), before);
    let broken = BASE.replace("opacity: 0.5", "opacity: true");
    let invalid = plan(&before, &source("2"), &tree(&broken)).unwrap();
    assert!(matches!(
        apply(&mut disk, &invalid),
        Err(UpgradeError::Validation { .. })
    ));
    assert_eq!(disk.read().unwrap(), before);
    assert_eq!(fs::read_dir(original.parent().unwrap()).unwrap().count(), 1);

    let upstream = tree(&BASE.replace("opacity: 0.5", "opacity: 0.8"));
    let upgrade = plan(&before, &source("2"), &upstream).unwrap();
    let receipt = apply(&mut disk, &upgrade).unwrap().unwrap();
    let after = disk.read().unwrap();
    let active = root
        .0
        .join(&read_package_mappings(&after.lock).unwrap()[PACKAGE]);
    assert_ne!(original, active);
    assert_eq!(original.parent(), active.parent());
    assert_eq!(
        fs::read(original.join("src/panel.fret")).unwrap(),
        local.as_bytes()
    );
    assert!(original.join("empty").is_dir());
    assert_eq!(
        fs::read(active.join("src/panel.fret")).unwrap(),
        after.files["src/panel.fret"]
    );
    assert_eq!(
        serde_json::from_slice::<serde_json::Value>(&after.lock).unwrap()["host_metadata"],
        serde_json::json!({ "keep": true })
    );

    let encoded = serde_json::to_vec(&receipt).unwrap();
    let receipt: UpgradeReceipt = serde_json::from_slice(&encoded).unwrap();
    let mut reopened = NativeUpgradeFs::new(&root.0, PACKAGE).unwrap();
    rollback(&mut reopened, &receipt).unwrap();
    assert_eq!(reopened.read().unwrap(), before);
    assert_eq!(
        fs::read(root.0.join("fret-lock.json")).unwrap(),
        before.lock
    );
    assert!(original.join("empty").is_dir());
    apply(&mut reopened, &upgrade).unwrap().unwrap();
    assert_eq!(reopened.read().unwrap(), after);
    assert!(plan(&after, &source("2"), &upstream).unwrap().is_empty());
}

struct MemoryFs {
    current: UpgradeState,
    writes: usize,
    fail_write: Option<usize>,
    fail_publish: bool,
    corrupt_stage: bool,
}

impl MemoryFs {
    fn new(current: UpgradeState) -> Self {
        Self {
            current,
            writes: 0,
            fail_write: None,
            fail_publish: false,
            corrupt_stage: false,
        }
    }
}

impl UpgradeFs for MemoryFs {
    type Stage = FileTree;

    fn read(&self) -> Result<UpgradeState, UpgradeError> {
        Ok(self.current.clone())
    }

    fn stage(&mut self, _replacement: &UpgradeState) -> io::Result<Self::Stage> {
        Ok(BTreeMap::new())
    }

    fn write(&mut self, stage: &mut Self::Stage, path: &str, bytes: &[u8]) -> io::Result<()> {
        self.writes += 1;
        if self.fail_write == Some(self.writes) {
            return Err(io::Error::other("injected write failure"));
        }
        stage.insert(path.into(), bytes.into());
        Ok(())
    }

    fn read_stage(&self, stage: &Self::Stage) -> io::Result<FileTree> {
        let mut files = stage.clone();
        if self.corrupt_stage {
            files.insert("injected.bin".into(), vec![0]);
        }
        Ok(files)
    }

    fn publish(
        &mut self,
        stage: Self::Stage,
        expected: &UpgradeState,
        replacement: &UpgradeState,
    ) -> Result<(), UpgradeError> {
        if self.fail_publish {
            return Err(io::Error::other("injected publication failure").into());
        }
        if &self.current != expected {
            return Err(UpgradeError::Stale);
        }
        assert_eq!(stage, replacement.files);
        self.current = replacement.clone();
        Ok(())
    }
}
