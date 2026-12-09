#![forbid(unsafe_code)]

mod support;

use fret_tooling::{
    DocumentIndex, Severity,
    catalog::{TagScope, standard_descriptor_catalog},
    registry_lock::FRET_LOCK_FILE,
    source_diagnostics,
};
use serde_json::{Value, json};
use std::fs;
use support::{Session, at, position, uri};

#[tokio::test]
async fn hardware_inlays_use_authored_evidence_and_the_visible_utf16_range() {
    let directory = tempfile::tempdir().unwrap();
    let file = uri(&directory.path().join("hardware.fret"));
    let flat = "        box { bg: #fff }";
    let rounded = "        box { bg: #fff; radius: 4px }";
    let expensive = "        box { isolate-layer: true; backdrop-blur: 8px }";
    let numeric = "        /* 🦊 */ text(\"123.45 ms\") { font-variant-numeric: \"tabular\" }";
    let nonnumeric = "        text(\"🦊\") { font-variant-numeric: \"tabular\" }";
    let disabled = "        box { isolate-layer: false; backdrop-blur: 0px }";
    let source = format!(
        "@fret(1)\r\ntemplate Main {{\r\n    col {{\r\n{flat}\r\n{rounded}\r\n{expensive}\r\n{numeric}\r\n{nonnumeric}\r\n{disabled}\r\n        // backdrop-blur: 16px\r\n    }}\r\n}}\r\n"
    );
    let mut lsp = Session::new(directory.path()).await;
    lsp.open(&file, 1, &source).await;
    assert!(lsp.diagnostics(&file, Some(1)).await.is_empty());
    let request = |start, end| {
        json!({"textDocument": {"uri": file}, "range": {
            "start": {"line": start, "character": 0},
            "end": {"line": end, "character": 0}
        }})
    };
    let hints = lsp.request("textDocument/inlayHint", request(0, 12)).await;
    let labels = |line| {
        hints
            .as_array()
            .unwrap()
            .iter()
            .filter(|hint| hint["position"]["line"] == line)
            .filter_map(|hint| hint["label"].as_str())
            .collect::<Vec<_>>()
            .join(" ")
    };
    assert!(labels(3).contains("fs_simple"), "{hints}");
    assert!(labels(4).contains("fs_main"), "{hints}");
    assert!(!labels(4).contains("fs_simple"), "{hints}");
    assert!(labels(5).contains("isolation"), "{hints}");
    assert!(labels(5).contains("backdrop-blur"), "{hints}");
    assert!(labels(6).contains("tabular-ascii"), "{hints}");
    let numeric_end = source.find(numeric).unwrap() + numeric.rfind('"').unwrap() + 1;
    assert!(hints.as_array().unwrap().iter().any(|hint| {
        hint["position"] == position(&source, numeric_end)
            && hint["label"].as_str().unwrap().contains("tabular-ascii")
    }));
    for line in [7, 8, 9] {
        assert!(labels(line).is_empty(), "{hints}");
    }
    let visible = lsp.request("textDocument/inlayHint", request(5, 6)).await;
    assert_eq!(visible.as_array().unwrap().len(), 2);
    assert!(
        visible
            .as_array()
            .unwrap()
            .iter()
            .all(|hint| { hint["position"]["line"] == 5 && hint.get("textEdits").is_none() })
    );

    let draft = source.replace("radius: 4px", "radius: 0px");
    lsp.change(&file, 2, json!([{"text": draft}])).await;
    let updated = lsp.request("textDocument/inlayHint", request(4, 5)).await;
    assert_eq!(updated.as_array().unwrap().len(), 1);
    assert!(updated[0]["label"].as_str().unwrap().contains("fs_simple"));
}

const HUD_FRET: &str = include_str!("fixtures/bindings/hud.fret");
const HUD_RUST: &str = include_str!("fixtures/bindings/hud.rs");
const BINDING_INDEX: &str = include_str!("fixtures/bindings/index.json");

#[tokio::test]
async fn binding_definitions_round_trip_and_keep_native_fret_locations() {
    let hud_fret = HUD_FRET.replace("\r\n", "\n");
    let hud_rust = HUD_RUST.replace("\r\n", "\n");
    let directory = tempfile::tempdir().unwrap();
    let root = dunce::canonicalize(directory.path()).unwrap();
    let fret = uri(&root.join("hud.fret"));
    let rust = uri(&root.join("hud.rs"));
    fs::write(root.join("hud.fret"), &hud_fret).unwrap();
    fs::write(root.join("hud.rs"), &hud_rust).unwrap();
    fs::create_dir(root.join("target")).unwrap();
    fs::write(root.join("target/.fret-index.json"), BINDING_INDEX).unwrap();
    let mut lsp = Session::new(&root).await;

    let reverse = lsp
        .request(
            "textDocument/definition",
            at(&rust, &hud_rust, hud_rust.find("PLAYER_HP").unwrap()),
        )
        .await;
    let hp = hud_fret.find("hp:").unwrap();
    assert_eq!(reverse.as_array().unwrap().len(), 1);
    assert_eq!(reverse[0]["uri"], fret.as_str());
    assert_eq!(reverse[0]["range"]["start"], position(&hud_fret, hp));
    assert_eq!(reverse[0]["range"]["end"], position(&hud_fret, hp + 2));
    let generated = hud_rust.find("PLAYER_HP").unwrap();
    for byte in [generated - 1, generated + "PLAYER_HP".len()] {
        assert!(
            lsp.request("textDocument/definition", at(&rust, &hud_rust, byte))
                .await
                .is_null()
        );
    }

    lsp.open(&fret, 1, &hud_fret).await;
    let use_site = hud_fret.find("{hp:").unwrap() + 1;
    let forward = lsp
        .request("textDocument/definition", at(&fret, &hud_fret, use_site))
        .await;
    assert_eq!(forward.as_array().unwrap().len(), 2);
    assert_eq!(forward[0], reverse[0]);
    assert_eq!(forward[1]["uri"], rust.as_str());
    assert_eq!(forward[1]["range"]["start"]["line"], 2);

    let action = lsp
        .request(
            "textDocument/definition",
            at(&fret, &hud_fret, hud_fret.find("cast()").unwrap()),
        )
        .await;
    assert_eq!(action.as_array().unwrap().len(), 2);
    assert_eq!(action[1]["uri"], rust.as_str());
    assert_eq!(action[1]["range"]["start"]["line"], 6);
}

#[tokio::test]
async fn binding_definitions_use_live_overlays_and_discard_stale_anchors() {
    let hud_fret = HUD_FRET.replace("\r\n", "\n");
    let hud_rust = HUD_RUST.replace("\r\n", "\n");
    let directory = tempfile::tempdir().unwrap();
    let root = dunce::canonicalize(directory.path()).unwrap();
    let fret = uri(&root.join("hud.fret"));
    let rust = uri(&root.join("hud.rs"));
    fs::write(root.join("hud.fret"), &hud_fret).unwrap();
    fs::write(root.join("hud.rs"), &hud_rust).unwrap();
    fs::create_dir(root.join("target")).unwrap();
    let index = root.join("target/.fret-index.json");
    let mut lsp = Session::new(&root).await;
    lsp.open(&fret, 1, &hud_fret).await;
    let fret_site = at(&fret, &hud_fret, hud_fret.find("hp:").unwrap());
    let rust_site = at(&rust, &hud_rust, hud_rust.find("PLAYER_HP").unwrap());
    assert!(!index.exists());
    assert!(
        lsp.request("textDocument/definition", rust_site.clone())
            .await
            .is_null()
    );
    assert_eq!(
        lsp.request("textDocument/definition", fret_site.clone())
            .await
            .as_array()
            .unwrap()
            .len(),
        1
    );
    for malformed in ["{", r#"{"version":2,"entries":[]}"#] {
        fs::write(&index, malformed).unwrap();
        assert!(
            lsp.request("textDocument/definition", rust_site.clone())
                .await
                .is_null()
        );
    }
    fs::write(&index, BINDING_INDEX).unwrap();
    let renamed = hud_fret
        .replace("extern hp:", "extern mp:")
        .replace("{hp:", "{mp:");
    lsp.change(&fret, 2, json!([{"text": renamed}])).await;
    assert!(
        lsp.request("textDocument/definition", rust_site.clone())
            .await
            .is_null()
    );
    lsp.change(&fret, 3, json!([{"text": hud_fret}])).await;

    let draft = format!("// unsaved\n{hud_rust}");
    lsp.notify(
        "textDocument/didOpen",
        json!({"textDocument": {"uri": rust, "languageId": "rust", "version": 1, "text": draft}}),
    )
    .await;
    assert_eq!(
        lsp.request("textDocument/definition", fret_site.clone())
            .await
            .as_array()
            .unwrap()
            .len(),
        1
    );
    let mut refreshed: Value = serde_json::from_str(BINDING_INDEX).unwrap();
    refreshed["entries"][0]["rust_line"] = json!(4);
    refreshed["entries"][0]["fret_uri"] = json!(fret);
    fs::write(&index, refreshed.to_string()).unwrap();
    let forward = lsp
        .request("textDocument/definition", fret_site.clone())
        .await;
    assert_eq!(forward[1]["range"]["start"]["line"], 3);
    let reverse = lsp
        .request(
            "textDocument/definition",
            at(&rust, &draft, draft.find("PLAYER_HP").unwrap()),
        )
        .await;
    assert_eq!(reverse[0]["uri"], fret.as_str());
    assert_eq!(reverse[0]["range"]["start"], fret_site["position"]);
}

#[tokio::test]
async fn naming_warnings_match_the_source_api_even_when_loading_or_parsing_fails() {
    let directory = tempfile::tempdir().unwrap();
    let file = uri(&directory.path().join("MyModule.fret"));
    let mut lsp = Session::new(directory.path()).await;
    let source = "@fret(1)\nexport enum Direction { Self, Other }\naction choose(Direction)\ntemplate UIButton { let value = 0; box }\n";
    let missing = source.replacen("@fret(1)\n", "@fret(1)\nimport \"missing.fret\"\n", 1);
    let invalid = source.replace("box }", "box { disabled: #true } }");
    let catalog = standard_descriptor_catalog();
    for (version, text, error, codes) in [
        (
            1,
            source,
            false,
            &[
                "non_snake_module_filename",
                "rust_keyword_collision",
                "non_standard_acronym",
                "unused_binding",
            ][..],
        ),
        (
            2,
            missing.as_str(),
            true,
            &[
                "non_snake_module_filename",
                "rust_keyword_collision",
                "non_standard_acronym",
                "unused_binding",
            ][..],
        ),
        (
            3,
            invalid.as_str(),
            true,
            &["non_snake_module_filename"][..],
        ),
    ] {
        if version == 1 {
            lsp.open(&file, version, text).await;
        } else {
            lsp.change(&file, version, json!([{"text": text}])).await;
        }
        let actual = lsp.diagnostics(&file, Some(version)).await;
        assert_eq!(
            actual.iter().any(|item| item["severity"] == 1),
            error,
            "{actual:?}"
        );
        let actual: Vec<_> = actual.iter().filter(|item| item["severity"] == 2).collect();
        assert_eq!(
            actual
                .iter()
                .map(|item| item["code"].as_str().unwrap())
                .collect::<Vec<_>>(),
            codes
        );
        let index = DocumentIndex::new(file.as_str(), text);
        let expected = source_diagnostics(&index, &catalog, &TagScope::default());
        let expected: Vec<_> = expected
            .into_iter()
            .filter(|item| item.severity == Severity::Warning)
            .collect();
        assert_eq!(actual.len(), expected.len());
        for (published, local) in actual.into_iter().zip(expected) {
            assert_eq!(published["code"], local.code.as_str());
            let span = local.primary.bytes;
            let expected = local.into_diagnostic();
            let message = match expected.fix {
                Some(fix) => format!("{}\nFix: {fix}", expected.message),
                None => expected.message,
            };
            assert_eq!(published["message"], message);
            assert_eq!(
                published["range"],
                json!({
                    "start": position(text, span.start),
                    "end": position(text, span.end),
                })
            );
        }
    }
}

#[tokio::test]
async fn unsaved_import_revalidates_every_open_dependent() {
    let directory = tempfile::tempdir().unwrap();
    let root = dunce::canonicalize(directory.path()).unwrap();
    let part = root.join("part.fret");
    let middle = root.join("middle.fret");
    let entry = root.join("entry.fret");
    let exported = "@fret(1)\nexport template Card { box; }\n";
    let middle_text = "@fret(1)\nimport \"part.fret\" as ui\nexport template Panel { ui::Card; }\n";
    let entry_text = "@fret(1)\nimport \"middle.fret\" as kit\ntemplate Main { kit::Panel; }\n";
    for (file, text) in [
        (&part, exported),
        (&middle, middle_text),
        (&entry, entry_text),
    ] {
        fs::write(file, text).unwrap();
    }
    let part = uri(&part);
    let middle = uri(&middle);
    let entry = uri(&entry);
    let mut lsp = Session::new(&root).await;
    lsp.open(&entry, 1, entry_text).await;
    assert!(lsp.diagnostics(&entry, Some(1)).await.is_empty());
    lsp.open(&middle, 2, middle_text).await;
    assert!(lsp.diagnostics(&middle, Some(2)).await.is_empty());
    assert!(lsp.diagnostics(&entry, Some(1)).await.is_empty());
    lsp.open(&part, 3, exported).await;
    assert!(lsp.diagnostics(&part, Some(3)).await.is_empty());
    assert!(lsp.diagnostics(&middle, Some(2)).await.is_empty());
    assert!(lsp.diagnostics(&entry, Some(1)).await.is_empty());
    lsp.change(
        &part,
        4,
        json!([{"text": "@fret(1)\nexport template Card { box { disabled: #true }; }\n"}]),
    )
    .await;
    let diagnostics = lsp.diagnostics(&part, Some(4)).await;
    assert!(
        diagnostics
            .iter()
            .any(|item| item["code"] == "syntax.invalid-color")
    );
    for (uri, version) in [(&middle, 2), (&entry, 1)] {
        let diagnostics = lsp.diagnostics(uri, Some(version)).await;
        assert!(
            diagnostics
                .iter()
                .any(|item| item["relatedInformation"][0]["location"]["uri"] == part.as_str())
        );
    }
    assert_eq!(
        fs::read_to_string(root.join("part.fret")).unwrap(),
        exported
    );
    lsp.change(&part, 5, json!([{"text": exported}])).await;
    assert!(lsp.diagnostics(&part, Some(5)).await.is_empty());
    assert!(lsp.diagnostics(&middle, Some(2)).await.is_empty());
    assert!(lsp.diagnostics(&entry, Some(1)).await.is_empty());
}

#[tokio::test]
async fn style_fragment_uses_the_importing_entry_and_rechecks_changed_palette_visibility() {
    let dir = tempfile::tempdir().unwrap();
    let fragment_path = dir.path().join("_page_styles.fret");
    let entry_path = dir.path().join("main.fret");
    fs::create_dir(dir.path().join("themes")).unwrap();
    let fragment = "@fret(1)\nexport style (.panel) { opacity: $(surface.opacity) }\n";
    let entry = "@fret(1)\nimport \"_page_styles.fret\"\nimport \"themes/nord_dark.fret\"\ntemplate Main { box { class: \"panel\" } }\n";
    fs::write(&fragment_path, fragment).unwrap();
    fs::write(&entry_path, entry).unwrap();
    fs::write(
        dir.path().join("themes/nord_dark.fret"),
        "@fret(1)\n@tokens { export surface.opacity: Number = 0.75 }\n",
    )
    .unwrap();
    let fragment_uri = uri(&fragment_path);
    let entry_uri = uri(&entry_path);
    let mut lsp = Session::new(dir.path()).await;
    lsp.open(&fragment_uri, 1, fragment).await;
    let clean = lsp.diagnostics(&fragment_uri, Some(1)).await;
    assert!(
        !clean.iter().any(|issue| issue["severity"] == 1),
        "{clean:?}"
    );
    lsp.open(&entry_uri, 10, entry).await;
    lsp.diagnostics(&entry_uri, Some(10)).await;
    lsp.diagnostics(&fragment_uri, Some(1)).await;
    let missing_palette = entry.replace("import \"themes/nord_dark.fret\"\n", "");
    lsp.change(&entry_uri, 11, json!([{"text": missing_palette}]))
        .await;
    let errors = lsp.diagnostics(&fragment_uri, Some(1)).await;
    assert!(
        errors.iter().any(|issue| issue["severity"] == 1
            && issue["message"]
                .as_str()
                .unwrap()
                .contains("surface.opacity")),
        "{errors:?}"
    );
    let without_fragment = missing_palette.replace("import \"_page_styles.fret\"\n", "");
    lsp.change(&entry_uri, 12, json!([{"text": without_fragment}]))
        .await;
    let standalone = lsp.diagnostics(&fragment_uri, Some(1)).await;
    assert!(
        standalone.iter().any(|issue| issue["severity"] == 1),
        "{standalone:?}"
    );
}

#[tokio::test]
async fn selector_variant_quickfix_uses_the_authored_value_span() {
    let dir = tempfile::tempdir().unwrap();
    let path = uri(&dir.path().join("main.fret"));
    let source = "@fret(1)\nenum Variant { Solid, Ghost }\n@style-facts { variant: Variant }\nstyle (.panel[variant=solid]) { opacity: 0.7 }\ntemplate Main { box { class: \"panel\"; @fact(variant, Solid) } }\n";
    let mut lsp = Session::new(dir.path()).await;
    lsp.open(&path, 2, source).await;
    let diagnostics = lsp.diagnostics(&path, Some(2)).await;
    let issue = diagnostics
        .iter()
        .find(|issue| issue["code"] == "E032_SELECTOR_VARIANT")
        .unwrap_or_else(|| panic!("{diagnostics:?}"));
    let start = source.find("=solid").unwrap() + 1;
    let range =
        json!({"start": position(source, start), "end": position(source, start + "solid".len())});
    assert_eq!(issue["range"], range);
    let actions = lsp
        .request(
            "textDocument/codeAction",
            json!({
                "textDocument": {"uri": path}, "range": range, "context": {"diagnostics": [issue]}
            }),
        )
        .await;
    assert_eq!(
        actions[0]["edit"]["documentChanges"][0],
        json!({
            "textDocument": {"uri": path, "version": 2}, "edits": [{"range": range, "newText": "Solid"}]
        })
    );
}

#[tokio::test]
async fn open_string_class_offers_a_reviewable_conditional_class_edit() {
    let dir = tempfile::tempdir().unwrap();
    let path = uri(&dir.path().join("main.fret"));
    let source = "@fret(1)\nextern mood: String\ntemplate Main { box { class: mood } }\n";
    let mut lsp = Session::new(dir.path()).await;
    lsp.open(&path, 1, source).await;
    let diagnostics = lsp.diagnostics(&path, Some(1)).await;
    let issue = diagnostics
        .iter()
        .find(|issue| issue["code"] == "E033_DYNAMIC_CLASS")
        .unwrap_or_else(|| panic!("{diagnostics:?}"));
    let message = issue["message"].as_str().unwrap();
    assert!(message.contains("@style-facts") && message.contains("[fact=Variant]"));
    let actions = lsp
        .request(
            "textDocument/codeAction",
            json!({
                "textDocument": {"uri": path}, "range": issue["range"],
                "context": {"diagnostics": [issue]}
            }),
        )
        .await;
    let start = source.find("class: mood").unwrap();
    let range = json!({"start": position(source, start), "end": position(source, start + "class: mood".len())});
    assert_eq!(actions[0]["isPreferred"], false);
    assert_eq!(
        actions[0]["edit"]["documentChanges"][0],
        json!({
            "textDocument": {"uri": path, "version": 1},
            "edits": [{"range": range, "newText": "@class(active, (mood) == \"active\")"}]
        })
    );
}

#[tokio::test]
async fn check_lints_supply_versioned_lsp_quick_fixes() {
    let directory = tempfile::tempdir().unwrap();
    let file = uri(&directory.path().join("fixes.fret"));
    let source = r#"@fret(1)
template Main {
    let unused = 2
    state selected: List<String> = []
    row {
        select {
            button @part(trigger) { label: "Choose" }
            scroll_view @part(content) { height: 120px }
        }
        split_pane { orientation: "vertical"; box @part(first); box @part(second); box @part(handle) }
        icon { path: "M0 0 H10"; mirror-rtl: true; rotation: $(locale.dir) == "rtl" ? 180deg : 0deg }
        checkbox_group { value <=> selected; text("One") @part(item) { item-key: 1 } }
    }
}
"#;
    let mut lsp = Session::new(directory.path()).await;
    lsp.open(&file, 17, source).await;
    let diagnostics = lsp.diagnostics(&file, Some(17)).await;
    for (code, replacement) in [
        ("unused_binding", "_unused"),
        ("W105_FIXED_POPUP_SCROLL_HEIGHT", "max-height"),
        (
            "W114_SPLITTER_MISSING_RESIZE_CURSOR",
            " { cursor: \"ns-resize\" }",
        ),
        ("W120_DUPLICATE_RTL_ICON_FLIP", ""),
        ("W116_KEYED_PART_VALUE_TYPE_MISMATCH", "\"1\""),
    ] {
        let issue = diagnostics
            .iter()
            .find(|item| item["code"] == code)
            .unwrap_or_else(|| panic!("{code}: {diagnostics:?}"));
        let result = lsp
            .request(
                "textDocument/codeAction",
                json!({
                    "textDocument":{"uri":file}, "range":issue["range"],
                    "context":{"diagnostics":[issue], "only":["quickfix"]}
                }),
            )
            .await;
        assert_eq!(result.as_array().unwrap().len(), 1, "{code}: {result}");
        let change = &result[0]["edit"]["documentChanges"][0];
        assert_eq!(change["textDocument"]["version"], 17);
        assert_eq!(
            change["edits"][0]["newText"], replacement,
            "{code}: {result}"
        );
    }
}

#[tokio::test]
async fn beginner_diagnostics_distinguish_help_from_versioned_edits() {
    let directory = tempfile::tempdir().unwrap();
    let file = uri(&directory.path().join("panel.fret"));
    let mut lsp = Session::new(directory.path()).await;
    let source = "@fret(1)\r\ntemplate Main { box { align-items: /* 🦊 */ \"cetner\" } }\r\n";
    lsp.open(&file, 1, source).await;
    let items = lsp.diagnostics(&file, Some(1)).await;
    let issue = items
        .iter()
        .find(|issue| issue["code"] == "E012_INVALID_ENUM")
        .unwrap_or_else(|| panic!("{items:?}"));
    let actions = |issue: &Value| {
        json!({
            "textDocument": {"uri": file},
            "range": issue["range"],
            "context": {"diagnostics": [issue], "only": ["quickfix"]}
        })
    };
    let edits = lsp.request("textDocument/codeAction", actions(issue)).await;
    assert_eq!(edits.as_array().unwrap().len(), 1, "{edits}");
    let change = &edits[0]["edit"]["documentChanges"][0];
    let start = source.find("\"cetner\"").unwrap();
    assert_eq!(change["textDocument"]["version"], 1);
    assert_eq!(
        change["edits"],
        json!([{
            "newText": "\"center\"",
            "range": {"start": position(source, start), "end": position(source, start + 8)}
        }])
    );

    let draft = "@fret(1)\ntemplate Main { text(display_name) }\n";
    lsp.change(&file, 2, json!([{"text": draft}])).await;
    let items = lsp.diagnostics(&file, Some(2)).await;
    let issue = items
        .iter()
        .find(|issue| issue["code"] == "W121_UNDECLARED_EXTERN")
        .unwrap_or_else(|| panic!("{items:?}"));
    assert!(
        issue["message"]
            .as_str()
            .unwrap()
            .contains("\nhelp: Use `extern readonly display_name: Type`")
    );
    assert_eq!(
        lsp.request("textDocument/codeAction", actions(issue)).await,
        json!([])
    );
}

#[tokio::test]
async fn fixes_use_published_versions_and_exact_utf16_ranges() {
    let directory = tempfile::tempdir().unwrap();
    let uri = uri(&directory.path().join("unicode.fret"));
    let original = "@fret(1)\r\ntemplate Main {\r\n    text(\"🦊é\") { font-siz: 12px }\r\n}\r\n";
    let mut lsp = Session::new(directory.path()).await;
    lsp.open(&uri, 7, original).await;
    let old = lsp.diagnostics(&uri, Some(7)).await;
    assert_eq!(old[0]["code"], "descriptor.unknown-property");
    let bool_range =
        json!({"start": {"line": 2, "character": 18}, "end": {"line": 2, "character": 26}});
    assert_eq!(old[0]["range"], bool_range);
    let actions = |range: Value, diagnostics: &[Value]| {
        json!({
            "textDocument": {"uri": uri}, "range": range, "context": {"diagnostics": diagnostics}
        })
    };
    let action = lsp
        .request("textDocument/codeAction", actions(bool_range.clone(), &old))
        .await;
    assert_eq!(
        action[0]["edit"]["documentChanges"],
        json!([{
            "textDocument": {"uri": uri, "version": 7}, "edits": [{"range": bool_range, "newText": "font-size"}]
        }])
    );
    assert!(action[0]["edit"].get("changes").is_none());
    let split = json!({"start": {"line": 2, "character": 11}, "end": {"line": 2, "character": 12}});
    assert_eq!(
        lsp.request("textDocument/codeAction", actions(split, &old))
            .await,
        json!([])
    );
    lsp.change(&uri, 9, json!([
        {"range": {"start": {"line": 2, "character": 10}, "end": {"line": 2, "character": 12}}, "rangeLength": 2, "text": "界"},
        {"range": {"start": {"line": 2, "character": 11}, "end": {"line": 2, "character": 12}}, "text": "éé"}
    ])).await;
    let current = lsp.diagnostics(&uri, Some(9)).await;
    assert_eq!(current[0]["range"], bool_range);
    assert_eq!(
        lsp.request("textDocument/codeAction", actions(bool_range.clone(), &old))
            .await,
        json!([])
    );
    let action = lsp
        .request(
            "textDocument/codeAction",
            actions(bool_range.clone(), &current),
        )
        .await;
    assert_eq!(
        action[0]["edit"]["documentChanges"][0]["textDocument"]["version"],
        9
    );
    lsp.change(
        &uri,
        8,
        json!([{"text": "@fret(1)\ntemplate Main { box; }"}]),
    )
    .await;
    assert_eq!(
        lsp.request(
            "textDocument/codeAction",
            actions(bool_range.clone(), &current)
        )
        .await,
        action
    );
    let mut forged = current.clone();
    forged[0]["code"] = json!("E012_INVALID_ENUM");
    assert_eq!(
        lsp.request("textDocument/codeAction", actions(bool_range, &forged))
            .await,
        json!([])
    );
}

#[tokio::test]
async fn incremental_changes_clamp_utf16_columns_to_the_end_of_crlf_lines() {
    let directory = tempfile::tempdir().unwrap();
    let uri = uri(&directory.path().join("unicode.fret"));
    let mut lsp = Session::new(directory.path()).await;
    lsp.open(
        &uri,
        1,
        "@fret(1)\r\ntemplate Main {\r\n    text(\"🦊é\")\r\n}\r\n",
    )
    .await;
    assert!(lsp.diagnostics(&uri, Some(1)).await.is_empty());
    lsp.change(
        &uri,
        2,
        json!([{
            "range": {"start": {"line": 2, "character": 50}, "end": {"line": 2, "character": 70}},
            "rangeLength": 0, "text": " { font-siz: 12px }"
        }]),
    )
    .await;
    let diagnostic = &lsp.diagnostics(&uri, Some(2)).await[0];
    assert_eq!(diagnostic["code"], "descriptor.unknown-property");
    assert_eq!(
        diagnostic["range"],
        json!({
            "start": {"line": 2, "character": 18}, "end": {"line": 2, "character": 26}
        })
    );
}

#[tokio::test]
async fn split_surrogate_batch_suppresses_edits_until_full_sync() {
    let directory = tempfile::tempdir().unwrap();
    let uri = uri(&directory.path().join("unicode.fret"));
    let text = "@fret(1)\r\ntemplate Main {\r\n    text(\"🦊é\") { font-siz: 12px }\r\n}\r\n";
    let mut lsp = Session::new(directory.path()).await;
    lsp.open(&uri, 7, text).await;
    let old = lsp.diagnostics(&uri, Some(7)).await;
    let quickfix = |diagnostics: &[Value]| {
        json!({
            "textDocument": {"uri": uri}, "range": old[0]["range"], "context": {"diagnostics": diagnostics}
        })
    };
    let site = at(&uri, text, text.find("Main").unwrap());
    let mut rename = site.clone();
    rename["newName"] = json!("Renamed");
    assert!(
        !lsp.request("textDocument/prepareRename", site.clone())
            .await
            .is_null()
    );
    lsp.change(&uri, 8, json!([
        {"range": old[0]["range"], "rangeLength": 8, "text": "font-size"},
        {"range": {"start": {"line": 2, "character": 11}, "end": {"line": 2, "character": 12}}, "text": "X"}
    ])).await;
    assert_eq!(
        lsp.request("textDocument/codeAction", quickfix(&old)).await,
        json!([])
    );
    assert!(
        lsp.request("textDocument/prepareRename", site.clone())
            .await
            .is_null()
    );
    assert_eq!(
        lsp.response("textDocument/rename", rename.clone()).await["error"]["code"],
        -32801
    );

    lsp.change(
        &uri,
        9,
        json!([{ "range": old[0]["range"], "text": "font-size" }]),
    )
    .await;
    lsp.change(&uri, 8, json!([{"text": text}])).await;
    assert!(
        lsp.request("textDocument/prepareRename", site)
            .await
            .is_null()
    );

    lsp.change(
        &uri,
        10,
        json!([
            {"text": text.replace("🦊é", "界éé")},
            {"range": old[0]["range"], "text": "font-siz"}
        ]),
    )
    .await;
    let current = lsp.diagnostics(&uri, Some(10)).await;
    assert_eq!(
        lsp.request("textDocument/codeAction", quickfix(&old)).await,
        json!([])
    );
    let action = lsp
        .request("textDocument/codeAction", quickfix(&current))
        .await;
    let edit = &action[0]["edit"]["documentChanges"][0];
    assert_eq!(edit["textDocument"]["version"], 10);
    assert_eq!(edit["edits"][0]["newText"], "font-size");
    lsp.change(
        &uri,
        11,
        json!([{"text": text.replace("font-siz", "font-size")}]),
    )
    .await;
    assert!(lsp.diagnostics(&uri, Some(11)).await.is_empty());
    let result = lsp.request("textDocument/rename", rename).await;
    assert_eq!(result["documentChanges"][0]["textDocument"]["version"], 11);
}

#[tokio::test]
async fn quick_fixes_use_current_diagnostics_when_clients_omit_data() {
    let directory = tempfile::tempdir().unwrap();
    let uri = uri(&directory.path().join("main.fret"));
    let text = "@fret(1)\ntemplate Main { text { font-siz: 12px } }\n";
    for capability in [None, Some("publishDiagnostics"), Some("diagnostic")] {
        let mut caps = json!({"workspace": {"workspaceEdit": {"documentChanges": true}}});
        if let Some(capability) = capability {
            caps["textDocument"] = json!({(capability): {"dataSupport": true}});
        }
        let mut lsp = Session::with_capabilities(directory.path(), caps).await;
        lsp.open(&uri, 1, text).await;
        let mut diagnostics = lsp.diagnostics(&uri, Some(1)).await;
        assert_eq!(diagnostics[0].get("data").is_some(), capability.is_some());
        diagnostics[0].as_object_mut().unwrap().remove("data");
        let params = json!({"textDocument": {"uri": uri}, "range": diagnostics[0]["range"],
            "context": {"diagnostics": diagnostics}});
        let action = lsp.request("textDocument/codeAction", params.clone()).await;
        assert_eq!(
            action[0]["edit"]["documentChanges"][0]["textDocument"]["version"],
            1
        );
        assert_eq!(
            action[0]["edit"]["documentChanges"][0]["edits"][0]["newText"],
            "font-size"
        );
        let mut wrong_range = params.clone();
        wrong_range["range"] = json!({"start": position(text, 0), "end": position(text, 0)});
        assert_eq!(
            lsp.request("textDocument/codeAction", wrong_range).await,
            json!([])
        );
        lsp.change(
            &uri,
            2,
            json!([{"text": text.replace("font-siz", "font-size")}]),
        )
        .await;
        assert!(lsp.diagnostics(&uri, Some(2)).await.is_empty());
        assert_eq!(
            lsp.request("textDocument/codeAction", params).await,
            json!([])
        );
    }
}

#[tokio::test]
async fn clients_without_document_edits_receive_no_document_changes() {
    let directory = tempfile::tempdir().unwrap();
    let uri = uri(&directory.path().join("main.fret"));
    let mut lsp = Session::with_capabilities(
        directory.path(),
        json!({
            "textDocument": {"publishDiagnostics": {"dataSupport": true}},
            "workspace": {"workspaceEdit": {"resourceOperations": ["rename"]}}
        }),
    )
    .await;
    let text = "@fret(1)\ntemplate Main { text { font-siz: 12px } }\n";
    lsp.open(&uri, 1, text).await;
    let diagnostics = lsp.diagnostics(&uri, Some(1)).await;
    assert_eq!(
        lsp.request(
            "textDocument/codeAction",
            json!({
                "textDocument": {"uri": uri}, "range": diagnostics[0]["range"],
                "context": {"diagnostics": diagnostics}
            })
        )
        .await,
        json!([])
    );
    let clean = "@fret(1)\ntemplate Main { box; }\n";
    lsp.change(&uri, 2, json!([{"text": clean}])).await;
    let mut params = at(&uri, clean, clean.find("Main").unwrap());
    params["newName"] = json!("Renamed");
    let edit = lsp.request("textDocument/rename", params).await;
    assert!(edit.get("documentChanges").is_none());
    assert_eq!(edit["changes"][uri.as_str()][0]["newText"], "Renamed");
}

#[cfg(unix)]
#[tokio::test]
async fn opening_a_workspace_symlink_cannot_index_or_rename_external_sources() {
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path().join("workspace");
    let outside = directory.path().join("outside");
    fs::create_dir(&root).unwrap();
    fs::create_dir(&outside).unwrap();
    let target = outside.join("panel.fret");
    let text = "@fret(1)\nexport template Panel { box; }\n";
    fs::write(&target, text).unwrap();
    fs::write(
        outside.join("consumer.fret"),
        "@fret(1)\nimport \"panel.fret\"\ntemplate Main { Panel; }\n",
    )
    .unwrap();
    let linked_file = root.join("file.fret");
    let linked_dir = root.join("linked");
    std::os::unix::fs::symlink(&target, &linked_file).unwrap();
    std::os::unix::fs::symlink(&outside, &linked_dir).unwrap();
    let mut lsp = Session::new(&root).await;
    for path in [linked_file, linked_dir.join("panel.fret")] {
        let uri = uri(&path);
        lsp.open(&uri, 1, text).await;
        let mut params = at(&uri, text, text.find("Panel").unwrap());
        assert!(
            lsp.request("textDocument/definition", params.clone())
                .await
                .is_null()
        );
        assert!(
            lsp.request("textDocument/prepareRename", params.clone())
                .await
                .is_null()
        );
        params["newName"] = json!("Card");
        assert!(lsp.response("textDocument/rename", params).await["error"].is_object());
    }
}

#[tokio::test]
async fn package_and_relative_imports_share_unsaved_sources_and_diagnostics() {
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path();
    fs::create_dir(root.join("vendor")).unwrap();
    fs::write(
        root.join(FRET_LOCK_FILE),
        r#"{"schema_version":1,"packages":{"@vendor/ui":"./vendor/"}}"#,
    )
    .unwrap();
    let path = root.join("vendor/card.fret");
    let disk = "@fret(1)\nexport template Card { box; }\n";
    fs::write(&path, disk).unwrap();
    let card = uri(&path);
    let draft = "@fret(1)\n\nexport template Card { box; }\n";
    let mut lsp = Session::new(root).await;
    let entries = [
        (
            uri(&root.join("package.fret")),
            "@fret(1)\nimport \"@vendor/ui/card.fret\"\ntemplate Main { Card; }\n",
        ),
        (
            uri(&root.join("relative.fret")),
            "@fret(1)\nimport \"vendor/card.fret\"\ntemplate Main { Card; }\n",
        ),
    ];
    for (entry, text) in &entries {
        lsp.open(entry, 1, text).await;
        assert!(lsp.diagnostics(entry, Some(1)).await.is_empty());
    }
    lsp.open(&card, 2, draft).await;
    assert!(lsp.diagnostics(&card, Some(2)).await.is_empty());
    for (entry, text) in &entries {
        assert!(lsp.diagnostics(entry, Some(1)).await.is_empty());
        let definition = lsp
            .request(
                "textDocument/definition",
                at(entry, text, text.find("Card").unwrap()),
            )
            .await;
        assert_eq!(definition[0]["uri"], card.as_str());
        assert_eq!(definition[0]["range"]["start"]["line"], 2);
    }
    lsp.change(
        &card,
        3,
        json!([{"text": draft.replace("box;", "box { disabled: #true };")}]),
    )
    .await;
    for (entry, _) in &entries {
        assert_eq!(
            lsp.diagnostics(entry, Some(1)).await[0]["code"],
            "syntax.invalid-color"
        );
    }
    lsp.notify(
        "textDocument/didClose",
        json!({"textDocument": {"uri": card}}),
    )
    .await;
    assert!(lsp.diagnostics(&card, None).await.is_empty());
    for (entry, _) in &entries {
        assert!(lsp.diagnostics(entry, Some(1)).await.is_empty());
    }
}

#[cfg(unix)]
#[tokio::test]
async fn closing_a_deleted_symlink_uses_the_original_open_session() {
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path();
    let path = root.join("card.fret");
    let alias = root.join("alternate.fret");
    fs::write(&path, "@fret(1)\nexport template Card { box; }\n").unwrap();
    std::os::unix::fs::symlink(&path, &alias).unwrap();
    let mut lsp = Session::new(root).await;
    let entries = [
        (
            uri(&root.join("direct.fret")),
            "@fret(1)\nimport \"card.fret\"\ntemplate Main { Card; }\n",
        ),
        (
            uri(&root.join("linked.fret")),
            "@fret(1)\nimport \"alternate.fret\"\ntemplate Main { Card; }\n",
        ),
    ];
    for (entry, text) in &entries {
        lsp.open(entry, 1, text).await;
        assert!(lsp.diagnostics(entry, Some(1)).await.is_empty());
    }
    let direct = uri(&path);
    let direct_draft = "@fret(1)\n\nexport template Card { box; }\n";
    lsp.open(&direct, 10, direct_draft).await;
    assert!(lsp.diagnostics(&direct, Some(10)).await.is_empty());
    for (entry, _) in &entries {
        assert!(lsp.diagnostics(entry, Some(1)).await.is_empty());
    }
    let linked = uri(&alias);
    lsp.open(
        &linked,
        2,
        "@fret(1)\nexport template Card { box { disabled: #true }; }\n",
    )
    .await;
    assert_eq!(
        lsp.diagnostics(&linked, Some(2)).await[0]["code"],
        "syntax.invalid-color"
    );
    for (entry, _) in &entries {
        let issue = &lsp.diagnostics(entry, Some(1)).await[0];
        assert_eq!(issue["code"], "syntax.invalid-color");
        assert_eq!(
            issue["relatedInformation"][0]["location"]["uri"],
            linked.as_str()
        );
    }
    fs::remove_file(alias).unwrap();
    lsp.notify(
        "textDocument/didClose",
        json!({"textDocument": {"uri": linked}}),
    )
    .await;
    assert!(lsp.diagnostics(&linked, None).await.is_empty());
    assert!(lsp.diagnostics(&entries[0].0, Some(1)).await.is_empty());
    let (entry, text) = &entries[0];
    let definition = lsp
        .request(
            "textDocument/definition",
            at(entry, text, text.find("Card").unwrap()),
        )
        .await;
    assert_eq!(definition[0]["uri"], direct.as_str());
    assert_eq!(definition[0]["range"]["start"]["line"], 2);
    let broken = lsp.diagnostics(&entries[1].0, Some(1)).await;
    assert!(
        broken[0]["message"]
            .as_str()
            .unwrap()
            .contains("alternate.fret")
    );
}

#[tokio::test]
async fn completions_resolve_partial_documents_and_context() {
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path();
    fs::write(
        root.join("shared.fret"),
        "@fret(1)\ntemplate Private { box }\nexport template Card { box }\n",
    )
    .unwrap();
    let uri = uri(&root.join("main.fret"));
    let start = concat!(
        "@fret(1)\nimport \"shared.fret\" as ui\n",
        "state ready: Bool = true\n",
        "computed chosen: Bool = ready\n",
        "template Main {\n    param title: String = \"Hello\"\n",
    );
    let mut lsp = Session::new(root).await;
    lsp.open(&uri, 1, &format!("{start}    box\n}}\n")).await;
    for (index, (input, expected, excluded)) in [
        ("    se|", "select", "state"),
        ("    text_|", "text_input", "select"),
        ("    text_input { placeh| }", "placeholder", "icon-path"),
        ("    box { flex-wr| }", "flex-wrap", "placeholder"),
        ("    ui::Ca|", "ui::Card", "ui::Private"),
        ("    text(f\"{rea|}\")", "ready", "chosen"),
        ("    text(f\"{cho|}\")", "chosen", "ready"),
        ("    text(f\"{ti|}\")", "title", "ready"),
        ("    box @par|", "@part", "@story"),
    ]
    .into_iter()
    .enumerate()
    {
        let marked = format!("{start}{input}\n}}\n");
        let cursor = marked.find('|').unwrap();
        let text = marked.replacen('|', "", 1);
        lsp.change(&uri, index as i32 + 2, json!([{"text": text}]))
            .await;
        let result = lsp
            .request("textDocument/completion", at(&uri, &text, cursor))
            .await;
        let items = result.as_array().unwrap();
        let selected = items
            .iter()
            .find(|item| item["label"] == expected)
            .unwrap_or_else(|| panic!("missing {expected} for {input}: {result}"));
        assert_eq!(selected["textEdit"]["newText"], expected);
        assert!(
            !items.iter().any(|item| item["label"] == excluded),
            "{input}: {result}"
        );
    }
}

#[tokio::test]
async fn nominal_motion_and_theme_references_navigate_nested_exports() {
    let directory = tempfile::tempdir().unwrap();
    let root = dunce::canonicalize(directory.path()).unwrap();
    let leaf = "@fret(1)\nexport keyframes pulse { to { opacity: 1 } }\nexport theme dark {}\ntheme private {}\n";
    let barrel = "@fret(1)\nexport import \"motion.fret\" as skin\n";
    let entry = r#"@fret(1)
import "barrel.fret" as ui
enum Stage { Ready, Done }
template Main {
    state step: Stage = Ready
    choreography flow(step) {
        from Ready -> Done { &panel { play ui::skin::pulse duration: 80ms curve: "linear" } }
    }
    box &panel @theme(apply: ui::skin::dark) @animation(track: "base", frames: ui::skin::pulse, duration: 80ms, curve: "linear")
    box @theme(apply: ui::skin::private)
}
"#;
    for (name, text) in [
        ("motion.fret", leaf),
        ("barrel.fret", barrel),
        ("main.fret", entry),
    ] {
        fs::write(root.join(name), text).unwrap();
    }
    let main_uri = uri(&root.join("main.fret"));
    let motion_uri = uri(&root.join("motion.fret"));
    let mut lsp = Session::new(&root).await;
    lsp.open(&main_uri, 1, entry).await;
    let diagnostics = lsp.diagnostics(&main_uri, Some(1)).await;
    assert!(
        diagnostics.iter().any(|item| item["message"]
            .as_str()
            .is_some_and(|message| message.contains("unknown theme"))),
        "{diagnostics:?}"
    );
    for (name, line) in [("pulse", 1), ("dark", 2)] {
        let offset = entry.find(&format!("::{name}")).unwrap() + 2;
        let site = at(&main_uri, entry, offset);
        let definitions = lsp.request("textDocument/definition", site.clone()).await;
        assert_eq!(definitions[0]["uri"], motion_uri.as_str());
        assert_eq!(definitions[0]["range"]["start"]["line"], line);
        if name == "pulse" {
            let mut references = site;
            references["context"] = json!({"includeDeclaration": false});
            let locations = lsp.request("textDocument/references", references).await;
            assert_eq!(locations.as_array().unwrap().len(), 2, "{locations}");
        }
    }
    let offset = entry.find("::private").unwrap() + 2;
    let private = lsp
        .request("textDocument/definition", at(&main_uri, entry, offset))
        .await;
    assert!(private.as_array().is_none_or(Vec::is_empty), "{private}");
}

#[tokio::test]
async fn nominal_symbols_keep_their_declarations_and_selective_aliases() {
    let directory = tempfile::tempdir().unwrap();
    let root = dunce::canonicalize(directory.path()).unwrap();
    let library = r#"@fret(1)
export(package) context tone: String = "fallback"
/// Use a **named** greeting.
export(package) const greeting: String = "hello" @deprecated(note: "Use a context value", since: "2.0")
export(package) fn label<T>(input: T) -> T = input
export(package) type Caption = String
export(package) enum Mode { Idle, Active }
export(package) struct Entry<T> { value: T }
"#;
    let barrel = r#"@fret(1)
export(package) import { tone as palette, greeting as message, label, Caption, Mode, Entry } from "nominal.fret"
"#;
    let source = r#"@fret(1)
import "barrel.fret" as ui
import { message as headline } from "barrel.fret"
state choice: ui::Mode = ui::Mode::Idle
state example: ui::Entry<ui::Caption> = { value: "hi" }
template Child {
    consume ui::palette as caption
    text(caption)
}
template Main {
    provide ui::palette: ui::label::<ui::Caption>(headline)
    Child
}
"#;
    for (file, text) in [
        ("nominal.fret", library),
        ("barrel.fret", barrel),
        ("main.fret", source),
    ] {
        fs::write(root.join(file), text).unwrap();
    }
    let main_uri = uri(&root.join("main.fret"));
    let library_uri = uri(&root.join("nominal.fret"));
    let barrel_uri = uri(&root.join("barrel.fret"));
    let mut lsp = Session::new(&root).await;
    lsp.open(&main_uri, 1, source).await;
    let diagnostics = lsp.diagnostics(&main_uri, Some(1)).await;
    assert!(
        diagnostics
            .iter()
            .all(|diagnostic| diagnostic["severity"] == 2),
        "{diagnostics:?}"
    );
    let usage = source.find("(headline)").unwrap() + 1;
    let deprecated = diagnostics
        .iter()
        .filter(|item| item["code"] == "W002_DEPRECATED")
        .collect::<Vec<_>>();
    assert_eq!(deprecated.len(), 1, "{diagnostics:?}");
    assert_eq!(deprecated[0]["tags"], json!([2]));
    // Keep the compiler's expression span, including the closing delimiter.
    assert_eq!(
        deprecated[0]["range"],
        json!({"start": position(source, usage), "end": position(source, usage + "headline)".len())})
    );

    for (text, start, length) in [
        ("consume ui::palette", "tone:", 4),
        ("provide ui::palette", "tone:", 4),
        ("ui::label", "label<T>", 5),
        ("ui::Caption", "Caption =", 7),
        ("ui::Entry", "Entry<T>", 5),
        ("ui::Mode", "Mode {", 4),
        ("ui::Mode::Idle", "Idle,", 4),
        ("headline", "greeting:", 8),
        ("(headline", "greeting:", 8),
    ] {
        let offset = source.find(text).unwrap()
            + text.rsplit_once("::").map_or_else(
                || usize::from(text.starts_with('(')),
                |(prefix, _)| prefix.len() + 2,
            );
        let target = library.find(start).unwrap();
        let definition = lsp
            .request("textDocument/definition", at(&main_uri, source, offset))
            .await;
        assert_eq!(
            definition,
            json!([{"uri":library_uri,"range":{"start":position(library,target),"end":position(library,target+length)}}]),
            "{text}"
        );
    }
    let mut params = at(
        &main_uri,
        source,
        source.find("provide ui::palette").unwrap() + "provide ui::".len(),
    );
    params["context"] = json!({"includeDeclaration": false});
    let references = lsp.request("textDocument/references", params).await;
    assert_eq!(references.as_array().unwrap().len(), 4, "{references}");

    lsp.open(&library_uri, 2, library).await;
    let generic = at(
        &library_uri,
        library,
        library.find("input: T").unwrap() + "input: ".len(),
    );
    let definition = lsp
        .request("textDocument/definition", generic.clone())
        .await;
    let start = library.find("label<T>").unwrap() + "label<".len();
    assert_eq!(definition[0]["range"]["start"], position(library, start));
    for (mut params, new_name, expected) in [
        (
            at(&main_uri, source, usage),
            "heading",
            vec![(&main_uri, 2)],
        ),
        (
            at(&library_uri, library, library.find("greeting:").unwrap()),
            "salutation",
            vec![(&barrel_uri, 1), (&library_uri, 1)],
        ),
        (generic, "ValueType", vec![(&library_uri, 3)]),
    ] {
        params["newName"] = json!(new_name);
        let result = lsp.request("textDocument/rename", params).await;
        let changes = result["documentChanges"].as_array().unwrap();
        assert_eq!(changes.len(), expected.len(), "{result}");
        for (uri, count) in expected {
            let edits = changes
                .iter()
                .find(|item| item["textDocument"]["uri"] == uri.as_str())
                .unwrap()["edits"]
                .as_array()
                .unwrap();
            assert_eq!(edits.len(), count, "{result}");
            assert!(
                edits.iter().all(|edit| edit["newText"] == new_name),
                "{edits:?}"
            );
        }
    }
    let params = at(&main_uri, source, usage + 3);
    let hover = lsp.request("textDocument/hover", params.clone()).await;
    assert_eq!(hover["contents"]["kind"], "markdown");
    let text = hover["contents"]["value"].as_str().unwrap();
    for expected in [
        "**named** greeting",
        "**Deprecated** since 2.0",
        "Use a context value",
    ] {
        assert!(text.contains(expected), "{text}");
    }
    let completion = lsp.request("textDocument/completion", params).await;
    let item = completion
        .as_array()
        .unwrap()
        .iter()
        .find(|item| item["label"] == "headline")
        .unwrap();
    assert_eq!(item["tags"], json!([1]));
    assert_eq!(item["documentation"]["kind"], "markdown");
    assert!(
        item["documentation"]["value"]
            .as_str()
            .unwrap()
            .contains("**named** greeting")
    );

    for (version, annotation, note) in [
        (
            3,
            r#"@deprecated("Use the new greeting")"#,
            "Use the new greeting",
        ),
        (4, "@deprecated", "**Deprecated**"),
    ] {
        let changed = library.replace(
            r#"@deprecated(note: "Use a context value", since: "2.0")"#,
            annotation,
        );
        lsp.change(&library_uri, version, json!([{"text": changed}]))
            .await;
        lsp.diagnostics(&library_uri, Some(version)).await;
        lsp.change(&main_uri, version, json!([{"text": source}]))
            .await;
        let issues = lsp.diagnostics(&main_uri, Some(version)).await;
        let warning = issues
            .iter()
            .find(|item| item["code"] == "W002_DEPRECATED")
            .unwrap_or_else(|| panic!("{issues:?}"));
        assert_eq!(warning["tags"], json!([2]));
        assert_eq!(
            warning["range"],
            json!({"start": position(source, usage), "end": position(source, usage + "headline".len())})
        );
        let params = at(&main_uri, source, usage + 3);
        let hover = lsp.request("textDocument/hover", params.clone()).await;
        assert!(
            hover["contents"]["value"]
                .as_str()
                .is_some_and(|text| text.contains(note)),
            "{hover}"
        );
        let items = lsp.request("textDocument/completion", params).await;
        assert!(
            items
                .as_array()
                .unwrap()
                .iter()
                .any(|item| item["label"] == "headline" && item["tags"] == json!([1])),
            "{items}"
        );
    }
}

#[tokio::test]
async fn dependency_deprecations_tag_the_usage_and_keep_its_location_on_the_relay() {
    let directory = tempfile::tempdir().unwrap();
    let root = dunce::canonicalize(directory.path()).unwrap();
    let library = r#"@fret(1)
const old: Int = 1 @deprecated(note: "Use the new value")
export template Panel { text(f"Value: {old}") }
"#;
    let source = "@fret(1)\nimport \"library.fret\"\ntemplate Main { Panel }\n";
    fs::write(root.join("library.fret"), library).unwrap();
    fs::write(root.join("main.fret"), source).unwrap();
    let library_uri = uri(&root.join("library.fret"));
    let main_uri = uri(&root.join("main.fret"));
    let mut lsp = Session::new(&root).await;
    lsp.open(&main_uri, 1, source).await;
    let relayed = lsp.diagnostics(&main_uri, Some(1)).await;
    let warning = relayed
        .iter()
        .find(|issue| issue["code"] == "W002_DEPRECATED")
        .unwrap_or_else(|| panic!("{relayed:?}"));
    let import = source.find("\"library.fret\"").unwrap();
    assert_eq!(
        warning["range"],
        json!({"start": position(source, import), "end": position(source, import + "\"library.fret\"".len())})
    );
    assert!(warning["tags"].is_null(), "{warning}");
    let related = &warning["relatedInformation"][0]["location"];
    assert_eq!(related["uri"], library_uri.as_str());
    assert_eq!(
        related["range"]["start"],
        position(library, library.find("{old}").unwrap() + 1)
    );

    lsp.open(&library_uri, 1, library).await;
    let direct = lsp.diagnostics(&library_uri, Some(1)).await;
    let warning = direct
        .iter()
        .find(|issue| issue["code"] == "W002_DEPRECATED")
        .unwrap_or_else(|| panic!("{direct:?}"));
    assert_eq!(warning["tags"], json!([2]));
    assert_eq!(warning["range"], related["range"]);
}

#[tokio::test]
async fn selective_import_completion_uses_the_target_exports_through_diamond_reexports() {
    let directory = tempfile::tempdir().unwrap();
    let root = dunce::canonicalize(directory.path()).unwrap();
    let leaf = r#"@fret(1)
/// Enter or leave the panel.
/// Use this animation on the root.
export keyframes pulse @deprecated(note: "Use appear", since: "2.0") { to { opacity: 1 } }
keyframes private { to { opacity: 0 } }
"#;
    let branch = "@fret(1)\nexport import { pulse as reveal } from \"motion.fret\"\n";
    let barrel = "@fret(1)\nexport import \"left.fret\"\nexport import \"right.fret\"\n";
    let source = r#"@fret(1)
import { reveal } from "barrel.fret"
template Main { box @animation(track: "base", frames: reveal, duration: 80ms, curve: "linear") }
"#;
    for (file, text) in [
        ("motion.fret", leaf),
        ("left.fret", branch),
        ("right.fret", branch),
        ("barrel.fret", barrel),
        ("main.fret", source),
    ] {
        fs::write(root.join(file), text).unwrap();
    }
    let main_uri = uri(&root.join("main.fret"));
    let leaf_uri = uri(&root.join("motion.fret"));
    let mut lsp = Session::new(&root).await;
    lsp.open(&main_uri, 1, source).await;
    let diagnostics = lsp.diagnostics(&main_uri, Some(1)).await;
    assert!(
        diagnostics.iter().all(|item| item["severity"] == 2),
        "{diagnostics:?}"
    );
    let declaration = leaf.find("pulse").unwrap();
    for (offset, _) in source.match_indices("reveal") {
        let definition = lsp
            .request("textDocument/definition", at(&main_uri, source, offset))
            .await;
        assert_eq!(
            definition,
            json!([{"uri": leaf_uri, "range": {"start": position(leaf, declaration), "end": position(leaf, declaration + "pulse".len())}}])
        );
    }

    for (version, prefix, label, target) in [
        (2, "pu", "pulse", "motion.fret"),
        (3, "re", "reveal", "barrel.fret"),
    ] {
        let partial = source.replace(
            "{ reveal } from \"barrel.fret\"",
            &format!("{{ {prefix} }} from \"{target}\""),
        );
        lsp.change(&main_uri, version, json!([{"text": partial}]))
            .await;
        lsp.diagnostics(&main_uri, Some(version)).await;
        let offset = partial.find("{ ").unwrap() + 2;
        let choices = lsp
            .request(
                "textDocument/completion",
                at(&main_uri, &partial, offset + prefix.len()),
            )
            .await;
        let [item] = choices.as_array().unwrap().as_slice() else {
            panic!("{choices}")
        };
        assert_eq!(item["label"], label);
        assert_eq!(item["tags"], json!([1]));
        assert_eq!(
            item["documentation"],
            json!({"kind": "markdown", "value": "**Deprecated** since 2.0\n\nUse appear\n\nEnter or leave the panel.\nUse this animation on the root."})
        );
        assert_eq!(
            item["textEdit"],
            json!({"newText": label, "range": {"start": position(&partial, offset), "end": position(&partial, offset + prefix.len())}})
        );
    }
}

#[tokio::test]
async fn function_calls_resolve_past_same_named_parameters() {
    let directory = tempfile::tempdir().unwrap();
    let root = dunce::canonicalize(directory.path()).unwrap();
    let source = "@fret(1)\nfn label() -> Int = 1\nfn other(label: Int) -> Int = label()\ntemplate Main { text(f\"{other(2)}\") }\n";
    let path = root.join("main.fret");
    fs::write(&path, source).unwrap();
    let file = uri(&path);
    let mut lsp = Session::new(&root).await;
    lsp.open(&file, 1, source).await;
    let diagnostics = lsp.diagnostics(&file, Some(1)).await;
    assert!(
        diagnostics.iter().all(|item| item["severity"] == 2),
        "{diagnostics:?}"
    );

    let declaration = source.find("label()").unwrap();
    let call = source.rfind("label()").unwrap();
    let parameter = source.find("label: Int").unwrap();
    let range = |offset| json!({"start": position(source, offset), "end": position(source, offset + "label".len())});
    let use_site = at(&file, source, call);
    let definition = lsp
        .request("textDocument/definition", use_site.clone())
        .await;
    assert_eq!(
        definition,
        json!([{"uri": file, "range": range(declaration)}])
    );
    for (mut params, name, sites) in [
        (use_site, "caption", vec![declaration, call]),
        (at(&file, source, parameter), "input", vec![parameter]),
    ] {
        params["newName"] = json!(name);
        let result = lsp.request("textDocument/rename", params).await;
        let edits: Vec<_> = sites
            .into_iter()
            .map(|offset| json!({"range": range(offset), "newText": name}))
            .collect();
        assert_eq!(
            result["documentChanges"][0]["edits"],
            json!(edits),
            "{result}"
        );
    }
}

#[tokio::test]
async fn nominal_motion_references_and_completions_follow_selective_reexports() {
    let directory = tempfile::tempdir().unwrap();
    let root = dunce::canonicalize(directory.path()).unwrap();
    let leaf = "@fret(1)\n/// Enter or leave the panel.\nexport keyframes pulse { to { opacity: 1 } }\nexport theme dark {}\nexport keyframes hidden { to { opacity: 0 } }\n";
    let barrel = r#"@fret(1)
export import { pulse as reveal, dark as dusk } from "motion.fret"
"#;
    let entry = r#"@fret(1)
import "barrel.fret" as ui
enum Stage { Ready, Done }
template Main {
    state step: Stage = Ready
    choreography flow(step) {
        from Ready -> Done { &panel { play ui::reveal duration: 80ms curve: "linear" } }
    }
    box &panel @theme(apply: ui::dusk) @animation(track: "base", frames: ui::reveal, duration: 80ms, curve: "linear", phase: "exit")
}
"#;
    for (file, text) in [
        ("motion.fret", leaf),
        ("barrel.fret", barrel),
        ("main.fret", entry),
    ] {
        fs::write(root.join(file), text).unwrap();
    }
    let main_uri = uri(&root.join("main.fret"));
    let motion_uri = uri(&root.join("motion.fret"));
    let barrel_uri = uri(&root.join("barrel.fret"));
    let mut lsp = Session::new(&root).await;
    lsp.open(&main_uri, 1, entry).await;
    let diagnostics = lsp.diagnostics(&main_uri, Some(1)).await;
    assert!(
        diagnostics.iter().all(|item| item["severity"] == 2),
        "{diagnostics:?}"
    );
    for (name, line) in [("ui::reveal", 2), ("ui::dusk", 3)] {
        for (offset, _) in entry.match_indices(name) {
            let site = at(&main_uri, entry, offset + 4);
            let definitions = lsp.request("textDocument/definition", site.clone()).await;
            assert_eq!(
                definitions[0]["uri"],
                motion_uri.as_str(),
                "{name}: {definitions}"
            );
            assert_eq!(definitions[0]["range"]["start"]["line"], line);
            let completion = lsp.request("textDocument/completion", site).await;
            let items = completion.as_array().unwrap();
            assert!(
                items.iter().any(|item| item["label"] == name),
                "{name}: {completion}"
            );
            assert!(
                items.iter().all(|item| item["label"] != "ui::hidden"),
                "{completion}"
            );
        }
    }
    let offset = entry.find("ui::reveal").unwrap() + "ui::".len();
    let mut site = at(&main_uri, entry, offset);
    site["context"] = json!({"includeDeclaration": true});
    let references = lsp.request("textDocument/references", site.clone()).await;
    assert_eq!(references.as_array().unwrap().len(), 5, "{references}");
    site["newName"] = json!("unfold");
    let result = lsp.request("textDocument/rename", site).await;
    let changes = result["documentChanges"].as_array().unwrap();
    assert_eq!(changes.len(), 2, "{result}");
    for (uri, count) in [(&main_uri, 2), (&barrel_uri, 1)] {
        let edits = changes
            .iter()
            .find(|item| item["textDocument"]["uri"] == uri.as_str())
            .unwrap()["edits"]
            .as_array()
            .unwrap();
        assert_eq!(edits.len(), count, "{result}");
        assert!(
            edits.iter().all(|edit| edit["newText"] == "unfold"),
            "{result}"
        );
    }

    for (version, directive) in [(2, "@animation("), (3, "@exit(")] {
        let shorthand = entry.replace(
            r#"@animation(track: "base", frames: ui::reveal, duration: 80ms, curve: "linear", phase: "exit")"#,
            &format!("{directive}ui::reveal)"),
        );
        lsp.change(&main_uri, version, json!([{"text": shorthand}]))
            .await;
        lsp.diagnostics(&main_uri, Some(version)).await;
        let offset = shorthand.find(directive).unwrap() + directive.len() + "ui::".len();
        let result = lsp
            .request("textDocument/definition", at(&main_uri, &shorthand, offset))
            .await;
        assert_eq!(
            result[0]["uri"],
            motion_uri.as_str(),
            "{directive}: {result}"
        );
        assert_eq!(result[0]["range"]["start"]["line"], 2);
    }
}

#[tokio::test]
async fn navigation_and_rename_follow_namespaces_and_lexical_scopes() {
    let directory = tempfile::tempdir().unwrap();
    let root = dunce::canonicalize(directory.path()).unwrap();
    let leaf_path = root.join("shared file.fret");
    let main_path = root.join("main.fret");
    let other_path = root.join("other.fret");
    let leaf = r#"@fret(1)
state count: Int = 1
computed doubled: Int = count + count
export template Card {
    param title: String = "Label"
    box { text(f"{doubled} {title}") }
}
export template Taken { box }
template Local { state count: Int = 7; text(f"{count}") }
"#;
    let main = r#"@fret(1)
import "shared file.fret" as ui
template Main { text("🐈"); ui::Card(title: "Call") }
"#;
    let other = r#"@fret(1)
import "./shared file.fret" as lib
template Another { lib::Card }
"#;
    for (path, text) in [(&leaf_path, leaf), (&main_path, main), (&other_path, other)] {
        fs::write(path, text).unwrap();
    }
    let (leaf_uri, main_uri, other_uri) = (uri(&leaf_path), uri(&main_path), uri(&other_path));
    let mut lsp = Session::new(&root).await;
    lsp.open(&main_uri, 11, main).await;
    lsp.open(&leaf_uri, 21, leaf).await;
    let from_main =
        |word: &str, offset: usize| at(&main_uri, main, main.find(word).unwrap() + offset);
    let refs = |mut params: Value, include| {
        params["context"] = json!({"includeDeclaration": include});
        params
    };
    let rename = |mut params: Value, name: &str| {
        params["newName"] = json!(name);
        params
    };
    for (word, offset, target) in [
        ("shared file.fret", 2, ""),
        ("ui::Card", 1, ""),
        ("ui::Card", 5, "Card"),
        ("title: \"Call\"", 1, "title"),
    ] {
        let definitions = lsp
            .request("textDocument/definition", from_main(word, offset))
            .await;
        let start = if target.is_empty() {
            0
        } else {
            leaf.find(target).unwrap()
        };
        assert_eq!(
            definitions,
            json!([{
                "uri": leaf_uri, "range": {"start": position(leaf, start), "end": position(leaf, start + target.len())}
            }]),
            "{word} -> {target}"
        );
    }
    let template = from_main("ui::Card", 5);
    let locations = lsp
        .request("textDocument/references", refs(template.clone(), false))
        .await;
    assert_eq!(locations.as_array().unwrap().len(), 2);
    assert!(
        locations
            .as_array()
            .unwrap()
            .iter()
            .any(|location| location["uri"] == other_uri.as_str())
    );
    let prepare = lsp
        .request("textDocument/prepareRename", template.clone())
        .await;
    let leaf_start = main.find("ui::Card").unwrap() + "ui::".len();
    assert_eq!(
        prepare,
        json!({"start": position(main, leaf_start), "end": position(main, leaf_start + 4)})
    );
    for (params, replacement, count) in [
        (template.clone(), "Panel", 3),
        (
            at(&leaf_uri, leaf, leaf.find("state count").unwrap() + 7),
            "total",
            3,
        ),
        (from_main("ui::Card", 1), "controls", 2),
        (from_main("title: \"Call\"", 1), "caption", 3),
    ] {
        let result = lsp
            .request("textDocument/rename", rename(params, replacement))
            .await;
        let changes = result["documentChanges"].as_array().unwrap();
        let mut count_edits = 0;
        for change in changes {
            let doc = &change["textDocument"];
            let expected = match doc["uri"].as_str().unwrap() {
                value if value == main_uri.as_str() => json!(11),
                value if value == leaf_uri.as_str() => json!(21),
                value if value == other_uri.as_str() => Value::Null,
                other => panic!("unexpected rename target {other}"),
            };
            assert_eq!(doc["version"], expected);
            let edits = change["edits"].as_array().unwrap();
            count_edits += edits.len();
            assert!(
                edits.iter().all(|edit| edit["newText"] == replacement),
                "{result}"
            );
        }
        assert_eq!(count_edits, count, "{replacement}: {result}");
    }
    for invalid in ["Taken", "bad name", "other::Card"] {
        let result = lsp
            .response("textDocument/rename", rename(template.clone(), invalid))
            .await;
        assert_eq!(result["error"]["code"], -32602, "{result}");
    }
    let import = from_main("shared file.fret", 2);
    let result = lsp
        .request("textDocument/rename", rename(import, "widgets.fret"))
        .await;
    let changes = result["documentChanges"].as_array().unwrap();
    assert_eq!(changes.len(), 3);
    assert_eq!(changes[0]["textDocument"]["version"], 11);
    assert!(changes[1]["textDocument"]["version"].is_null());
    assert_eq!(changes[2]["kind"], "rename");
    assert_eq!(changes[2]["oldUri"], leaf_uri.as_str());
    assert_eq!(
        changes[2]["newUri"],
        uri(&root.join("widgets.fret")).as_str()
    );
    assert_eq!(fs::read_to_string(leaf_path).unwrap(), leaf);

    fs::write(
        other_path,
        format!("// changed outside the editor\n{other}"),
    )
    .unwrap();
    let result = lsp
        .response("textDocument/rename", rename(template, "Panel"))
        .await;
    assert_eq!(result["error"]["code"], -32801, "{result}");
}

#[tokio::test]
async fn registry_and_disk_lifecycle_feed_the_same_overlay() {
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path();
    let library_path = root.join(".fret/card/index.fret");
    fs::create_dir_all(library_path.parent().unwrap()).unwrap();
    let installed = "@fret(1)\nexport template Tile { box; }\n";
    fs::write(&library_path, installed).unwrap();
    let lock = root.join(FRET_LOCK_FILE);
    let write_lock = || {
        fs::write(
            &lock,
            r#"{"schema_version":1,"packages":{"@vendor/tile":".fret/card"}}"#,
        )
        .unwrap()
    };
    write_lock();
    let main = concat!(
        "@fret(1)\nimport \"@vendor/tile/index.fret\" as local\n",
        "template Main { local::Tile; }\n",
    );
    let (main_uri, library_uri) = (uri(&root.join("main.fret")), uri(&library_path));
    let mut lsp = Session::new(root).await;
    lsp.open(&main_uri, 1, main).await;
    assert!(
        lsp.diagnostics(&main_uri, Some(1))
            .await
            .iter()
            .all(|item| item["severity"] != 1)
    );
    let definition = lsp
        .request(
            "textDocument/definition",
            at(&main_uri, main, main.find("::Tile").unwrap() + 3),
        )
        .await;
    assert!(
        definition[0]["uri"]
            .as_str()
            .unwrap()
            .ends_with("/.fret/card/index.fret")
    );
    lsp.open(
        &library_uri,
        5,
        "@fret(1)\nexport template Tile { box { disabled: #false }; }\n",
    )
    .await;
    assert_eq!(
        lsp.diagnostics(&library_uri, Some(5)).await[0]["code"],
        "syntax.invalid-color"
    );
    assert_eq!(
        lsp.diagnostics(&main_uri, Some(1)).await[0]["code"],
        "syntax.invalid-color"
    );
    lsp.notify(
        "textDocument/didSave",
        json!({"textDocument": {"uri": library_uri}}),
    )
    .await;
    assert_eq!(
        lsp.diagnostics(&main_uri, Some(1)).await[0]["code"],
        "syntax.invalid-color"
    );
    lsp.notify(
        "textDocument/didClose",
        json!({"textDocument": {"uri": library_uri}}),
    )
    .await;
    assert!(lsp.diagnostics(&library_uri, None).await.is_empty());
    assert!(
        lsp.diagnostics(&main_uri, Some(1))
            .await
            .iter()
            .all(|item| item["severity"] != 1)
    );
    let watch =
        |path: &std::path::Path, kind| json!({"changes": [{"uri": uri(path), "type": kind}]});
    fs::remove_file(&lock).unwrap();
    lsp.notify("workspace/didChangeWatchedFiles", watch(&lock, 3))
        .await;
    assert!(
        lsp.diagnostics(&main_uri, Some(1))
            .await
            .iter()
            .any(|item| item["severity"] == 1)
    );
    write_lock();
    lsp.notify("workspace/didChangeWatchedFiles", watch(&lock, 1))
        .await;
    assert!(
        lsp.diagnostics(&main_uri, Some(1))
            .await
            .iter()
            .all(|item| item["severity"] != 1)
    );
    fs::write(
        &library_path,
        "@fret(1)\nexport template Tile { box { disabled: #false }; }\n",
    )
    .unwrap();
    lsp.notify("workspace/didChangeWatchedFiles", watch(&library_path, 2))
        .await;
    assert_eq!(
        lsp.diagnostics(&main_uri, Some(1)).await[0]["code"],
        "syntax.invalid-color"
    );
}

#[tokio::test]
async fn lock_updates_open_imports_through_the_registered_watcher() {
    let directory = tempfile::tempdir().unwrap();
    let root = dunce::canonicalize(directory.path()).unwrap();
    let install = |dest: &str| {
        let relative = format!("{dest}/vendor/tile");
        let package = root.join(&relative);
        fs::create_dir_all(&package).unwrap();
        fs::write(
            package.join("index.fret"),
            "@fret(1)\nexport template Tile { box }\n",
        )
        .unwrap();
        fs::write(
            root.join(FRET_LOCK_FILE),
            json!({
                "schema_version": 1, "packages": {"@vendor/tile": relative}
            })
            .to_string(),
        )
        .unwrap();
    };

    let main =
        "@fret(1)\nimport \"@vendor/tile/index.fret\" as local\ntemplate Main { local::Tile; }\n";
    let main_uri = uri(&root.join("main.fret"));
    let definition = at(&main_uri, main, main.find("Tile").unwrap());
    let lock = root.join(FRET_LOCK_FILE);
    let watch = |kind| json!({"changes": [{"uri": uri(&lock), "type": kind}]});
    let mut lsp = Session::with_capabilities(
        &root,
        json!({"workspace": {
            "didChangeWatchedFiles": {"dynamicRegistration": true}
        }}),
    )
    .await;
    let registration = lsp.accept_registration().await;
    assert_eq!(registration[0]["method"], "workspace/didChangeWatchedFiles");
    assert_eq!(
        registration[0]["registerOptions"]["watchers"],
        json!([
            {"globPattern": "**/*.fret"}, {"globPattern": format!("**/{FRET_LOCK_FILE}")}
        ])
    );

    lsp.open(&main_uri, 1, main).await;
    assert!(
        lsp.diagnostics(&main_uri, Some(1))
            .await
            .iter()
            .any(|item| item["severity"] == 1)
    );
    for (kind, dest) in [(1, "vendor"), (2, "relocated")] {
        install(dest);
        lsp.notify("workspace/didChangeWatchedFiles", watch(kind))
            .await;
        assert!(lsp.diagnostics(&main_uri, Some(1)).await.is_empty());
        let locations = lsp
            .request("textDocument/definition", definition.clone())
            .await;
        let path = root.join(dest).join("vendor/tile/index.fret");
        assert_eq!(locations[0]["uri"], uri(&path).as_str());
    }

    fs::remove_file(&lock).unwrap();
    lsp.notify("workspace/didChangeWatchedFiles", watch(3))
        .await;
    assert!(
        lsp.diagnostics(&main_uri, Some(1))
            .await
            .iter()
            .any(|item| item["severity"] == 1)
    );
    install("relocated");
    lsp.notify("workspace/didChangeWatchedFiles", watch(1))
        .await;
    assert!(lsp.diagnostics(&main_uri, Some(1)).await.is_empty());
}

#[tokio::test]
async fn canonical_story_resolves_to_its_exact_builtin_source() {
    let root = tempfile::tempdir().unwrap();
    let entry = uri(&root.path().join("main.fret"));
    let logical = "@fret-ui/stories/app/pin_input.fret";
    let source =
        format!("@fret(1)\nimport {logical:?} as demo\ntemplate Main {{ demo::Story; }}\n");
    let provider = fret_ui_assets::BuiltinAssetProvider::new();
    let catalog = fret_tooling::stories::StoryCatalog::discover(provider.story_sources()).unwrap();
    let story = catalog.get("app.pin-input").unwrap();
    assert_eq!(story.uri.as_str(), logical);
    let mut lsp = Session::new(root.path())
        .await
        .with_message_timeout(std::time::Duration::from_secs(45));
    lsp.open(&entry, 1, &source).await;
    let diagnostics = lsp.diagnostics(&entry, Some(1)).await;
    assert!(
        diagnostics.iter().all(|issue| issue["severity"] != 1),
        "{diagnostics:?}"
    );
    let definitions = lsp
        .request(
            "textDocument/definition",
            at(&entry, &source, source.find("::Story").unwrap() + 2),
        )
        .await;
    let target = definitions[0]["uri"]
        .as_str()
        .unwrap()
        .parse::<tower_lsp_server::ls_types::Uri>()
        .unwrap();
    let path = target.to_file_path().unwrap();
    assert!(path.ends_with("stories/app/pin_input.fret"), "{path:?}");
    let opened = fs::read_to_string(&path).unwrap();
    assert_eq!(opened, story.source);
    let declaration = opened.find(story.snippet()).unwrap() + "export template ".len();
    assert_eq!(
        definitions[0]["range"]["start"],
        position(&opened, declaration)
    );

    lsp.open(&target, 1, &opened).await;
    assert!(
        lsp.diagnostics(&target, Some(1))
            .await
            .iter()
            .all(|issue| issue["severity"] != 1)
    );
    assert!(
        lsp.diagnostics(&entry, Some(1))
            .await
            .iter()
            .all(|issue| issue["severity"] != 1)
    );
    let draft = format!("\n{opened}\nexport template StoryDraft {{ box; }}\n");
    lsp.change(&target, 2, json!([{"text": draft}])).await;
    assert!(
        lsp.diagnostics(&entry, Some(1))
            .await
            .iter()
            .all(|issue| issue["severity"] != 1)
    );
    let symbol = at(&entry, &source, source.find("::Story").unwrap() + 2);
    let current = lsp.request("textDocument/definition", symbol.clone()).await;
    assert_eq!(current[0]["uri"], target.as_str());
    assert_eq!(
        current[0]["range"]["start"],
        position(&draft, declaration + 1)
    );
    let completion = at(
        &entry,
        &source,
        source.find("::Story").unwrap() + "::Sto".len(),
    );
    let items = lsp
        .request("textDocument/completion", completion.clone())
        .await;
    assert!(
        items
            .as_array()
            .unwrap()
            .iter()
            .any(|item| item["label"] == "demo::StoryDraft"),
        "{items}"
    );
    assert!(
        lsp.request("textDocument/prepareRename", symbol.clone())
            .await
            .is_null()
    );

    let invalid = draft.replace(
        "StoryDraft { box; }",
        "StoryDraft { box { disabled: #true }; }",
    );
    let assert_invalid_color = |diagnostics: Vec<Value>| {
        assert!(
            diagnostics
                .iter()
                .any(|item| { item["severity"] == 1 && item["code"] == "syntax.invalid-color" }),
            "{diagnostics:?}"
        );
    };
    lsp.change(&target, 3, json!([{"text": invalid}])).await;
    assert_invalid_color(lsp.diagnostics(&entry, Some(1)).await);
    lsp.notify(
        "textDocument/didClose",
        json!({"textDocument": {"uri": target}}),
    )
    .await;
    assert!(lsp.diagnostics(&target, None).await.is_empty());
    assert!(
        lsp.diagnostics(&entry, Some(1))
            .await
            .iter()
            .all(|issue| issue["severity"] != 1)
    );
    assert_eq!(
        lsp.request("textDocument/definition", symbol.clone()).await,
        definitions
    );
    let items = lsp.request("textDocument/completion", completion).await;
    assert!(
        items
            .as_array()
            .unwrap()
            .iter()
            .all(|item| item["label"] != "demo::StoryDraft")
    );
    assert_eq!(fs::read_to_string(path).unwrap(), opened);

    lsp.open(&target, 1, &invalid).await;
    assert_invalid_color(lsp.diagnostics(&entry, Some(1)).await);
    let disk = root.path().join("vendor/ui/app/pin_input.fret");
    fs::create_dir_all(disk.parent().unwrap()).unwrap();
    fs::write(&disk, "@fret(1)\nexport template Story { box; }\n").unwrap();
    let lock = root.path().join(FRET_LOCK_FILE);
    fs::write(
        &lock,
        r#"{"schema_version":1,"packages":{"@fret-ui/stories":"./vendor/ui/"}}"#,
    )
    .unwrap();
    lsp.notify(
        "workspace/didChangeWatchedFiles",
        json!({"changes":[{"uri":uri(&lock), "type":1}]}),
    )
    .await;
    assert!(lsp.diagnostics(&entry, Some(1)).await.is_empty());
    let mapped = lsp.request("textDocument/definition", symbol).await;
    assert_eq!(
        mapped[0]["uri"],
        uri(&dunce::canonicalize(disk).unwrap()).as_str()
    );
}

#[tokio::test]
async fn bundled_palettes_and_templates_resolve_to_openable_sources() {
    let directory = tempfile::tempdir().unwrap();
    let uri = uri(&directory.path().join("main.fret"));
    let text = concat!(
        "@fret(1)\nimport \"@fret-ui/icons/index.fret\" as icons\n",
        "import \"@fret-ui/app/themes/dark.fret\" as palette\n",
        "template Main { icons::Icon(path: $(icons::icon.check)); box { bg: $(palette::accent.primary) } }\n",
    );
    let mut lsp = Session::new(directory.path()).await;
    lsp.open(&uri, 1, text).await;
    assert!(
        lsp.diagnostics(&uri, Some(1))
            .await
            .iter()
            .all(|issue| issue["severity"] != 1)
    );
    let template = at(&uri, text, text.find("::Icon").unwrap() + 3);
    let definitions = lsp
        .request("textDocument/definition", template.clone())
        .await;
    let target = definitions[0]["uri"]
        .as_str()
        .unwrap()
        .parse::<tower_lsp_server::ls_types::Uri>()
        .unwrap();
    let source = fs::read_to_string(target.to_file_path().unwrap()).unwrap();
    let declaration = source.find("export template Icon").unwrap() + "export template ".len();
    assert_eq!(
        definitions[0]["range"]["start"],
        position(&source, declaration)
    );
    assert!(
        lsp.request("textDocument/prepareRename", template)
            .await
            .is_null()
    );
    let alias_uri = support::uri(&directory.path().join("selective.fret"));
    let alias_source = r#"@fret(1)
import { Icon as Artwork } from "@fret-ui/icons/index.fret"
template View { Artwork(path: "M0 0 H10") }
"#;
    lsp.open(&alias_uri, 1, alias_source).await;
    let alias = alias_source.rfind("Artwork").unwrap();
    let mut params = at(&alias_uri, alias_source, alias + 1);
    let prepared = lsp
        .request("textDocument/prepareRename", params.clone())
        .await;
    assert_eq!(
        prepared,
        json!({"start":position(alias_source, alias),"end":position(alias_source, alias + "Artwork".len())})
    );
    params["newName"] = json!("LocalIcon");
    let result = lsp.request("textDocument/rename", params).await;
    let changes = result["documentChanges"].as_array().unwrap();
    assert_eq!(changes.len(), 1, "{result}");
    assert_eq!(changes[0]["textDocument"]["uri"], alias_uri.as_str());
    assert_eq!(changes[0]["edits"].as_array().unwrap().len(), 2);

    lsp.open(&target, 1, &source).await;
    let hover = lsp
        .request("textDocument/hover", at(&target, &source, declaration))
        .await;
    assert!(
        hover["contents"]["value"]
            .as_str()
            .unwrap()
            .contains("Template Icon")
    );

    let token = at(
        &uri,
        text,
        text.find("palette::accent.primary").unwrap() + "palette::".len(),
    );
    let definitions = lsp.request("textDocument/definition", token).await;
    let paths: Vec<_> = definitions
        .as_array()
        .unwrap()
        .iter()
        .map(|location| {
            let uri: tower_lsp_server::ls_types::Uri =
                location["uri"].as_str().unwrap().parse().unwrap();
            let path = uri.to_file_path().unwrap();
            assert!(
                fs::read_to_string(&path)
                    .unwrap()
                    .contains("accent.primary")
            );
            path.file_name().unwrap().to_string_lossy().into_owned()
        })
        .collect();
    assert_eq!(paths, ["dark.fret"]);
}

#[tokio::test]
async fn workspace_folder_changes_rebase_imports_and_republish_diagnostics() {
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path();
    let nested = root.join("pages");
    fs::create_dir(&nested).unwrap();
    fs::write(
        root.join("card.fret"),
        "@fret(1)\nexport template Card { box; }\n",
    )
    .unwrap();
    let main = uri(&nested.join("main.fret"));
    let text = "@fret(1)\nimport \"../card.fret\"\ntemplate Main { Card; }\n";
    let mut lsp = Session::new(root).await;
    lsp.open(&main, 1, text).await;
    assert!(lsp.diagnostics(&main, Some(1)).await.is_empty());
    let folder = json!({"uri": uri(&nested), "name": "pages"});
    let folders = |added, removed| json!({"event": {"added": added, "removed": removed}});
    lsp.notify(
        "workspace/didChangeWorkspaceFolders",
        folders(vec![folder.clone()], vec![]),
    )
    .await;
    assert!(
        lsp.diagnostics(&main, Some(1))
            .await
            .iter()
            .any(|item| item["severity"] == 1)
    );
    lsp.notify(
        "workspace/didChangeWorkspaceFolders",
        folders(vec![], vec![folder]),
    )
    .await;
    assert!(lsp.diagnostics(&main, Some(1)).await.is_empty());
}

#[tokio::test]
async fn lint_related_information_points_to_both_source_rules() {
    let directory = tempfile::tempdir().unwrap();
    let root = dunce::canonicalize(directory.path()).unwrap();
    let library_path = root.join("library.fret");
    let library_text = "@fret(1)\r\n/* 🦊 */ export style (.trigger:active) { bg: #111111 }\r\n";
    fs::write(&library_path, library_text).unwrap();
    let library = uri(&library_path);
    let entry = uri(&root.join("entry.fret"));
    let source = concat!(
        "@fret(1)\r\nimport \"library.fret\"\r\n",
        "/* 🦊 */ style (.trigger:hover) { bg: #222222 }\r\n",
        "template Main { button { class: \"trigger\" } }\r\n",
    );
    let mut lsp = Session::new(&root).await;
    lsp.open(&entry, 1, source).await;
    let issues = lsp.diagnostics(&entry, Some(1)).await;
    let warning = issues
        .iter()
        .find(|item| item["code"] == "W112_SAME_TIER_STATE_OVERRIDE")
        .unwrap_or_else(|| panic!("missing collision in {issues:?}"));
    let related = warning["relatedInformation"].as_array().unwrap();
    assert_eq!(related.len(), 2);
    for (site, file, text, rule) in [
        (&related[0], &library, library_text, "export style"),
        (&related[1], &entry, source, "style (.trigger:hover)"),
    ] {
        let start = text.find(rule).unwrap();
        let end = start + text[start..].find('}').unwrap() + 1;
        assert_eq!(site["location"]["uri"], file.as_str());
        assert_eq!(
            site["location"]["range"],
            json!({"start": position(text, start), "end": position(text, end)})
        );
        assert!(!site["message"].as_str().unwrap().is_empty());
    }
}

#[tokio::test]
async fn lint_omits_stale_related_spans_until_unopened_import_is_reindexed() {
    let directory = tempfile::tempdir().unwrap();
    let root = dunce::canonicalize(directory.path()).unwrap();
    let library_path = root.join("library.fret");
    let library = uri(&library_path);
    let entry = uri(&root.join("entry.fret"));
    let original = "@fret(1)\r\n/* 🦊 */ export style (.trigger:active) { bg: #111111 }\r\n";
    let changed = original.replace('🦊', "abcd");
    let start = original.find("export style").unwrap();
    let end = original.find('}').unwrap() + 1;
    let expected_range = |text| json!({"start": position(text, start), "end": position(text, end)});
    assert_eq!(changed.find("export style"), Some(start));
    assert_ne!(expected_range(original), expected_range(&changed));
    fs::write(&library_path, original).unwrap();

    let source = concat!(
        "@fret(1)\r\nimport \"library.fret\"\r\n",
        "style (.trigger:hover) { bg: #222222 }\r\n",
        "template Main { button { class: \"trigger\" } }\r\n",
    );
    let related = |issues: Vec<Value>| {
        let warning = issues
            .iter()
            .find(|item| item["code"] == "W112_SAME_TIER_STATE_OVERRIDE")
            .unwrap_or_else(|| panic!("missing collision in {issues:?}"));
        warning["relatedInformation"].as_array().unwrap().clone()
    };
    let library_range = |related: &[Value]| {
        related
            .iter()
            .find(|site| site["location"]["uri"] == library.as_str())
            .map(|site| site["location"]["range"].clone())
    };
    let mut lsp = Session::new(&root).await;
    lsp.open(&entry, 1, source).await;
    assert_eq!(
        library_range(&related(lsp.diagnostics(&entry, Some(1)).await)),
        Some(expected_range(original))
    );

    fs::write(&library_path, &changed).unwrap();
    lsp.change(&entry, 2, json!([{"text": format!("{source}\r\n")}]))
        .await;
    let stale = related(lsp.diagnostics(&entry, Some(2)).await);
    assert_eq!(library_range(&stale), None, "{stale:?}");
    assert_eq!(stale.len(), 1);
    assert_eq!(stale[0]["location"]["uri"], entry.as_str());

    lsp.notify(
        "workspace/didChangeWatchedFiles",
        json!({"changes": [{"uri": library, "type": 2}]}),
    )
    .await;
    assert_eq!(
        library_range(&related(lsp.diagnostics(&entry, Some(2)).await)),
        Some(expected_range(&changed))
    );
}

#[tokio::test]
async fn lint_omits_stale_foreign_primary_span_until_unopened_import_is_reindexed() {
    let directory = tempfile::tempdir().unwrap();
    let root = dunce::canonicalize(directory.path()).unwrap();
    let library_path = root.join("library.fret");
    let library = uri(&library_path);
    let entry = uri(&root.join("entry.fret"));
    let original =
        "@fret(1)\r\n/* 🦊 */ export template Library { box { scroll-axis: \"vertical\" } }\r\n";
    let changed = original.replace('🦊', "abcd");
    fs::write(&library_path, original).unwrap();
    let source = "@fret(1)\r\nimport \"library.fret\"\r\ntemplate Main { Library() }\r\n";
    let warning = |issues: Vec<Value>| {
        issues
            .into_iter()
            .find(|item| item["code"] == "W104_INEFFECTIVE_SCROLL_PROP")
            .expect("missing imported W104")
    };
    let location = |issue: &Value| issue["relatedInformation"][0]["location"].clone();
    let mut lsp = Session::new(&root).await;
    lsp.open(&entry, 1, source).await;
    let current = warning(lsp.diagnostics(&entry, Some(1)).await);
    let before = location(&current);
    assert_eq!(before["uri"], library.as_str());
    let start = original.find("\"vertical\"").unwrap();
    assert_eq!(before["range"]["start"], position(original, start));

    fs::write(&library_path, &changed).unwrap();
    lsp.change(&entry, 2, json!([{"text": format!("{source}\r\n")}]))
        .await;
    let stale = warning(lsp.diagnostics(&entry, Some(2)).await);
    assert_eq!(stale["range"], current["range"]);
    assert!(location(&stale).is_null(), "{stale:?}");

    lsp.notify(
        "workspace/didChangeWatchedFiles",
        json!({"changes": [{"uri": library, "type": 2}]}),
    )
    .await;
    let after = location(&warning(lsp.diagnostics(&entry, Some(2)).await));
    assert_eq!(after["uri"], library.as_str());
    assert_eq!(after["range"]["start"], position(&changed, start));
    assert_ne!(after["range"], before["range"]);
}

#[tokio::test]
async fn diagnostics_include_the_shared_skin_contract_lints() {
    let directory = tempfile::tempdir().unwrap();
    let uri = uri(&directory.path().join("skin.fret"));
    let text = r#"@fret(1)
style (.option:focus-visible) { opacity: 0.5 }
style (.number:indeterminate) { opacity: 0.5 }
template Entry {
    box {
        select {
            button @part(trigger) { label: "Choose" }
            box @part(content) { text("One") @part(option) { item-key: "one"; class: "option" } }
        }
        drag_number { text @part(input) { class: "number" } }
    }
}
"#;
    let mut lsp = Session::new(directory.path()).await;
    lsp.open(&uri, 1, text).await;
    let issues = lsp.diagnostics(&uri, Some(1)).await;
    for code in [
        "W101_UNSTYLED_CONTROL_STATE",
        "W103_CONTROL_PART_AFFORDANCE",
    ] {
        let issue = issues
            .iter()
            .find(|issue| issue["code"] == code)
            .unwrap_or_else(|| panic!("missing {code}: {issues:?}"));
        assert_eq!(issue["severity"], 2);
        assert!(issue["message"].as_str().unwrap().contains("Fix: "));
    }
    for (offset, (text, code, hint)) in [
        (
            "@fret(1)\nstyle (::part (option)) { opacity: 0.5 }\n",
            "syntax.invalid-selector",
            "trivia in part endpoint",
        ),
        (
            "@fret(1)\nstyle (::part(option)) { opacity: 0.5 }\n",
            "E000_COMPILER",
            "part selector requires a bound public endpoint",
        ),
        (
            "@fret(1)\ntemplate Entry { text { font-siz: 10px } }\n",
            "descriptor.unknown-property",
            "font-size",
        ),
    ]
    .into_iter()
    .enumerate()
    {
        let version = offset as i32 + 2;
        lsp.change(&uri, version, json!([{"text": text}])).await;
        let issues = lsp.diagnostics(&uri, Some(version)).await;
        assert!(
            issues
                .iter()
                .any(|issue| issue["code"] == code
                    && issue["message"].as_str().unwrap().contains(hint)),
            "{issues:?}"
        );
    }
}

#[tokio::test]
async fn formatting_returns_minimal_utf16_edits_and_preserves_comments() {
    use fret_tooling::{Source, TextEdit, format::format_source};

    let directory = tempfile::tempdir().unwrap();
    let uri = uri(&directory.path().join("format.fret"));
    let input = "@fret(1)\r\n// keep the 🦊\r\ntemplate  Main { /* outer /* nested */ */ text(\"🦊é\") {width:8px} }\r\ntemplate  Other {box}\r\n";
    let mut lsp = Session::new(directory.path()).await;
    lsp.open(&uri, 1, input).await;
    let request =
        json!({"textDocument": {"uri": uri}, "options": {"tabSize": 4, "insertSpaces": true}});
    let formatted = lsp
        .request("textDocument/formatting", request.clone())
        .await;
    let source = Source::new(uri.as_str(), input);
    let byte = |pos: &Value| {
        source
            .byte_offset(fret_tooling::Position {
                line: pos["line"].as_u64().unwrap() as usize,
                character: pos["character"].as_u64().unwrap() as usize,
            })
            .unwrap()
    };
    let edits: Vec<_> = formatted
        .as_array()
        .unwrap()
        .iter()
        .map(|edit| TextEdit {
            start: byte(&edit["range"]["start"]),
            end: byte(&edit["range"]["end"]),
            replacement: edit["newText"].as_str().unwrap().to_owned(),
        })
        .collect();
    assert!(edits.len() > 1);
    assert!(edits.windows(2).all(|pair| pair[0].end <= pair[1].start));
    assert!(
        edits
            .iter()
            .all(|edit| edit.start > 0 && edit.end - edit.start < input.len())
    );
    let expected = format_source(input).unwrap();
    assert_eq!(
        source.apply(source.version(), &edits).unwrap().text(),
        expected
    );
    assert!(expected.contains("/* outer /* nested */ */"));
    lsp.change(&uri, 2, json!([{"text": expected}])).await;
    assert_eq!(
        lsp.request("textDocument/formatting", request).await,
        json!([])
    );
}

#[tokio::test]
async fn hover_reuses_schema_docs_and_reads_live_authored_declarations() {
    let directory = tempfile::tempdir().unwrap();
    let shared = uri(&directory.path().join("shared.fret"));
    let uri = uri(&directory.path().join("main.fret"));
    let library = "@fret(1)\nexport template Card { box }\n";
    let text = r#"@fret(1)
import "shared.fret" as ui
extern host_enabled: Bool = "host.enabled"
state active: Bool = true
computed enabled: Bool = active && host_enabled
template Main {
    select {
        button @part(trigger)
    }
    box { flex-wrap: "nowrap" }
    ui::Card
    text(f"{enabled}")
}
"#;
    let mut lsp = Session::new(directory.path()).await;
    lsp.open(&shared, 1, library).await;
    lsp.open(&uri, 1, text).await;
    let hover = |word: &str, offset: usize| at(&uri, text, text.find(word).unwrap() + offset);
    for (word, offset, expected) in [
        ("select", 1, "select"),
        ("@part(trigger", 7, "trigger"),
        ("flex-wrap", 3, "flex-wrap"),
        ("ui::Card", 5, "Template Card"),
        ("host_enabled", 1, "Extern host_enabled"),
        ("state active", 7, "State active"),
        ("{enabled", 2, "Computed enabled"),
    ] {
        let result = lsp.request("textDocument/hover", hover(word, offset)).await;
        assert!(
            result["contents"]["value"]
                .as_str()
                .is_some_and(|text| text.contains(expected)),
            "{word}: {result}"
        );
    }
    lsp.change(
        &shared,
        2,
        json!([{"text": library.replace("export ", "")}]),
    )
    .await;
    let result = lsp
        .request("textDocument/hover", hover("ui::Card", 5))
        .await;
    assert!(result.is_null(), "{result}");
}

#[tokio::test]
async fn hover_reports_the_linked_type_source_docs_default_and_property_effects() {
    let root = tempfile::tempdir().unwrap();
    let uri = uri(&root.path().join("hover.fret"));
    let source = r#"@fret(1)
/// The maximum exact unsigned counter.
state counter: u64 = 18446744073709551615u64
template Main { row { opacity: 1 } }
"#;
    let mut lsp = Session::new(root.path()).await;
    lsp.open(&uri, 1, source).await;
    assert!(lsp.diagnostics(&uri, Some(1)).await.is_empty());
    for (word, expected) in [
        (
            "counter:",
            &[
                "Resolved type: u64",
                "maximum exact unsigned counter",
                "18446744073709551615u64",
            ][..],
        ),
        ("opacity:", &["Effects: ", "Paint"][..]),
    ] {
        let result = lsp
            .request(
                "textDocument/hover",
                at(&uri, source, source.find(word).unwrap() + 1),
            )
            .await;
        let contents = result["contents"]["value"].as_str().unwrap();
        for needle in expected {
            assert!(contents.contains(needle), "{contents}");
        }
    }
}

#[tokio::test]
async fn engine_manifest_mismatch_is_reported_for_the_open_revision() {
    use fret_data::schema::{DescriptorCatalog, EngineRegistryPins, EngineSchemaManifest};

    let root = tempfile::tempdir().unwrap();
    let uri = uri(&root.path().join("manifest.fret"));
    let pin = "0".repeat(64);
    let manifest = EngineSchemaManifest::from_catalog(
        1,
        &DescriptorCatalog::default(),
        EngineRegistryPins {
            intrinsics: pin.clone(),
            codecs: pin.clone(),
            directives: pin.clone(),
            capabilities: pin.clone(),
            reflection: pin,
        },
    )
    .unwrap();
    let mut lsp = Session::with_options(
        root.path(),
        json!({}),
        json!({"engineSchemaManifest": manifest}),
    )
    .await;
    let source = "@fret(1)\nstate count: u64 = 1u64\ntemplate Main { row }\n";
    lsp.open(&uri, 3, source).await;
    let issues = lsp.diagnostics(&uri, Some(3)).await;
    assert!(
        issues
            .iter()
            .any(|issue| issue["code"] == "schema.manifest-mismatch"),
        "{issues:?}"
    );
    let hover = lsp
        .request(
            "textDocument/hover",
            at(&uri, source, source.find("count").unwrap()),
        )
        .await;
    let contents = hover["contents"]["value"].as_str().unwrap();
    assert!(contents.contains("1u64"));
    assert!(!contents.contains("Resolved type:"));
}

#[tokio::test]
async fn future_revision_gets_token_tree_outline_and_versioned_diagnostics() {
    let root = tempfile::tempdir().unwrap();
    let uri = uri(&root.path().join("future.fret"));
    let source = "\u{feff}@fret(18446744073709551616)\r\n// 🦊\r\nfuture Card(settings) { f\"{value}\" }\r\n";
    let mut lsp = Session::new(root.path()).await;
    lsp.open(&uri, 8, source).await;
    let diagnostics = lsp.diagnostics(&uri, Some(8)).await;
    assert_eq!(diagnostics.len(), 1, "{diagnostics:?}");
    assert_eq!(
        diagnostics[0]["code"],
        "syntax.unsupported-grammar-revision"
    );
    assert_eq!(
        diagnostics[0]["range"]["start"],
        position(source, source.find("1844").unwrap())
    );
    let doc = json!({"textDocument": {"uri": uri}});
    let outline = lsp
        .request("textDocument/documentSymbol", doc.clone())
        .await;
    assert_eq!(outline[0]["name"], "future Card");
    assert_eq!(
        outline[0]["selectionRange"]["start"],
        position(source, source.find("future").unwrap())
    );
    assert!(
        lsp.request(
            "textDocument/formatting",
            json!({"textDocument": {"uri": uri}, "options": {"tabSize": 4, "insertSpaces": true}})
        )
        .await
        .is_null()
    );
    assert!(
        lsp.request(
            "textDocument/completion",
            at(&uri, source, source.find("Card").unwrap())
        )
        .await
        .is_null()
    );
    assert!(
        lsp.request(
            "textDocument/prepareRename",
            at(&uri, source, source.find("Card").unwrap())
        )
        .await
        .is_null()
    );
    let known = "@fret(1)\nexport enum Status { Idle, Failed(String) }\n";
    lsp.change(&uri, 9, json!([{"text": known}])).await;
    assert!(lsp.diagnostics(&uri, Some(9)).await.is_empty());
    let outline = lsp.request("textDocument/documentSymbol", doc).await;
    assert_eq!(outline[0]["name"], "Status");
    assert_eq!(outline[0]["children"][1]["name"], "Failed");
}

#[tokio::test]
async fn completion_keeps_names_in_their_language_context() {
    let root = tempfile::tempdir().unwrap();
    fs::write(
        root.path().join("types.fret"),
        r#"@fret(1)
export enum Outcome { Idle, Failed(String) }
export struct Request { label: String = "Default"; count: u64 }
@tokens { export space.small: Length = 8px; hidden: 5px }
"#,
    )
    .unwrap();
    fs::write(
        root.path().join("barrel.fret"),
        "@fret(1)\nexport import \"types.fret\" as types\n",
    )
    .unwrap();
    let uri = uri(&root.path().join("complete.fret"));
    let declarations = r#"@fret(1)
import "barrel.fret" as ui
@style-facts { editing: Bool }
export template Card {
    param inout label: String = "Label"
    param inout! writer: String
    event activated(String)
    slot footer
    text("Footer") export @part(caption)
}
"#;
    let mut lsp = Session::new(root.path()).await;
    lsp.open(&uri, 1, declarations).await;
    for (version, (input, label, replacement, absent)) in [
        (
            "state status: ui::types::Outcome = ui::types::Outcome::|",
            "ui::types::Outcome::Failed",
            "ui::types::Outcome::Failed()",
            "Card",
        ),
        (
            "state request: ui::types::Request = { co| }",
            "count",
            "count: ",
            "Card",
        ),
        (
            "template App { box { width: $(ui::types::space.|) } }",
            "ui::types::space.small",
            "ui::types::space.small",
            "ui::types::hidden",
        ),
        (
            "template App { box @fact(ed|, true) }",
            "editing",
            "editing",
            "Card",
        ),
        (
            "template App { Card(wr|) }",
            "writer",
            "writer <=> ",
            "width",
        ),
        ("template App { Card(la|) }", "label", "label: ", "layout"),
        (
            "template App { Card { on act| => emit self::activate() } }",
            "activated",
            "activated",
            "action",
        ),
        (
            "template App { Card { slot fo| } }",
            "footer",
            "footer",
            "focus",
        ),
        (
            "style (Card::part(ca|)) { opacity: 1 }",
            "caption",
            "caption",
            "Card",
        ),
        (
            "template App { Card &card; style (&card::part(ca|)) { opacity: 1 } }",
            "caption",
            "caption",
            "Card",
        ),
        ("template App { ro| }", "row", "row", "box"),
    ]
    .into_iter()
    .enumerate()
    {
        let marked = format!("{declarations}{input}\n");
        let byte = marked.find('|').unwrap();
        let source = marked.replacen('|', "", 1);
        let version = version as i32 + 2;
        lsp.change(&uri, version, json!([{"text": source}])).await;
        lsp.diagnostics(&uri, Some(version)).await;
        let result = lsp
            .request("textDocument/completion", at(&uri, &source, byte))
            .await;
        let items = result.as_array().unwrap();
        let selected = items
            .iter()
            .find(|item| item["label"] == label)
            .unwrap_or_else(|| panic!("{input}: {result}"));
        assert_eq!(selected["textEdit"]["newText"], replacement, "{input}");
        assert!(
            !items.iter().any(|item| item["label"] == absent),
            "{input}: {result}"
        );
    }
}

#[tokio::test]
async fn typed_action_hover_shows_exact_wire_envelopes() {
    let root = tempfile::tempdir().unwrap();
    fs::write(
        root.path().join("types.fret"),
        "@fret(1)\nexport type CastId = u64\nexport enum Drag { Drop(src: CastId, ids: Map<CastId?>), Idle, Message(String) }\n",
    )
    .unwrap();
    let file = uri(&root.path().join("actions.fret"));
    let source = r##"@fret(1)
import "types.fret" as types
action pause() = r#"hud.pause"#
action note(Int?) = "editor.note"
action clear(Null) = "editor.clear"
action cast(types::CastId) = "hud.cast"
action resize(col: RowKey, width: Size) = "table.resize_col"
action one(value: Int)
action drag(types::Drag)
action scale(Length?) @codec("length-text")
template Main { button { on click => { emit pause(); emit note(null) } } }
"##;
    let mut lsp = Session::new(root.path()).await;
    lsp.open(&file, 1, source).await;
    assert!(lsp.diagnostics(&file, Some(1)).await.is_empty());

    let unsigned = json!({"$u64": "18446744073709551615"});
    for (site, offset, action, payload, note) in [
        ("action pause", 8, "hud.pause", json!("absent"), "NoPayload"),
        ("emit pause", 6, "hud.pause", json!("absent"), "NoPayload"),
        (
            "action clear",
            8,
            "editor.clear",
            json!({"value": null}),
            "Payload(Null)",
        ),
        (
            "emit note",
            6,
            "editor.note",
            json!({"value": null}),
            "Payload(Null)",
        ),
        (
            "action note",
            8,
            "editor.note",
            json!({"value": null}),
            "9007199254740991",
        ),
        (
            "action cast",
            8,
            "hud.cast",
            json!({"value": unsigned}),
            "\"$u64\"",
        ),
        (
            "action resize",
            8,
            "table.resize_col",
            json!({"fields": {"col": unsigned, "width": "auto"}}),
            "Every declared field is required",
        ),
        (
            "action one",
            8,
            "one",
            json!({"fields": {"value": 0}}),
            "`Fields`",
        ),
        (
            "action drag",
            8,
            "drag",
            json!({"value": {"Drop": {"fields": {"ids": {"$u64": null}, "src": unsigned}}}}),
            "A `$u64` map key names an ordinary entry",
        ),
        (
            "action scale",
            8,
            "scale",
            json!({"value": "180px"}),
            "`@codec(\"length-text\")`",
        ),
    ] {
        let hover = lsp
            .request(
                "textDocument/hover",
                at(&file, source, source.find(site).unwrap() + offset),
            )
            .await;
        let markdown = hover["contents"]["value"].as_str().unwrap();
        assert!(markdown.contains(note), "{site}: {markdown}");
        let example = markdown
            .split_once("```json\n")
            .unwrap()
            .1
            .split_once("\n```")
            .unwrap()
            .0;
        let example: Value = serde_json::from_str(example).unwrap();
        assert_eq!(
            example,
            json!({"action": action, "payload": payload}),
            "{site}"
        );
    }
}

#[tokio::test]
async fn typed_action_completions_recover_named_fields_and_null() {
    let root = tempfile::tempdir().unwrap();
    let file = uri(&root.path().join("complete.fret"));
    let declarations = r#"@fret(1)
type OptionalId = u64?
extern readonly title_text: String = "panel.title"
action pause() = "hud.pause"
action note(OptionalId)
action update(id: u64, label: String) = "panel.update"
"#;
    let mut lsp = Session::new(root.path()).await;
    lsp.open(&file, 1, declarations).await;
    for (index, (input, label, edit, excluded, docs)) in [
        (
            "emit pa|",
            "pause",
            "pause",
            "update",
            "\"payload\":\"absent\"",
        ),
        ("emit up|", "update", "update", "pause", "\"fields\""),
        (
            "emit update(id: 7u64, la|",
            "label",
            "label: ",
            "id",
            "payload.fields",
        ),
        (
            "emit update(/* keep */ |)",
            "id",
            "id: ",
            "update",
            "\"$u64\"",
        ),
        (
            "emit update(la|bel: \"🦊\", id: 7u64)",
            "label",
            "label",
            "id",
            "payload.fields",
        ),
        (
            "emit update(id: 7u64, label: ti|)",
            "title_text",
            "title_text",
            "label",
            "",
        ),
        ("emit note(nu|", "null", "null", "update", "Payload(Null)"),
    ]
    .into_iter()
    .enumerate()
    {
        let draft = format!("{declarations}template Main {{ button {{ on click => {input} }} }}\n");
        let cursor = draft.find('|').unwrap();
        let text = draft.replacen('|', "", 1);
        lsp.change(&file, index as i32 + 2, json!([{"text": text}]))
            .await;
        let completion = lsp
            .request("textDocument/completion", at(&file, &text, cursor))
            .await;
        let items = completion.as_array().unwrap();
        let item = items
            .iter()
            .find(|item| item["label"] == label)
            .unwrap_or_else(|| panic!("{input}: {items:?}"));
        assert_eq!(item["textEdit"]["newText"], edit, "{input}");
        assert!(
            !items.iter().any(|item| item["label"] == excluded),
            "{input}: {items:?}"
        );
        if !docs.is_empty() {
            assert!(
                item["documentation"]["value"]
                    .as_str()
                    .unwrap()
                    .contains(docs),
                "{input}: {item}"
            );
        }
        if input.contains("la|bel") {
            assert_eq!(
                item["textEdit"]["range"],
                json!({
                    "start": position(&text, cursor - 2), "end": position(&text, cursor + 3)
                })
            );
        }
    }
}

#[tokio::test]
async fn typed_action_quick_fixes_repair_the_current_revision() {
    let root = tempfile::tempdir().unwrap();
    let file = uri(&root.path().join("actions.fret"));
    let declarations = concat!(
        "@fret(1)\r\n",
        "type OptionalNote = Int?\r\n",
        "action update(id: u64, label: String)\r\n",
        "action rename(label: String)\r\n",
        "action cast(u64)\r\n",
        "action note(OptionalNote)\r\n",
        "action pause()\r\n",
        "action report(label: String, detail: String?)\r\n",
    );
    let mut lsp = Session::new(root.path()).await;
    lsp.open(&file, 1, declarations).await;
    for (index, (call, code, title, preferred)) in [
        (
            r#"update(label: "🦊", idd: 7u64)"#,
            "action.payload-field",
            "Rename payload field to `id`",
            false,
        ),
        (
            "pause(null)",
            "action.payload-arity",
            "Remove the payload arguments",
            false,
        ),
        (
            "note()",
            "action.payload-arity",
            "Pass explicit null as the payload",
            false,
        ),
        (
            "cast(7u64, 9u64)",
            "action.payload-arity",
            "Keep only the first payload argument",
            false,
        ),
        (
            r#"rename("Panel")"#,
            "action.payload-shape",
            "Use named field `label`",
            true,
        ),
        (
            "cast(id /* keep */ : 7u64)",
            "action.payload-shape",
            "Use a positional payload",
            true,
        ),
        (
            r#"report(label: "Panel",)"#,
            "action.payload-arity",
            "Pass explicit null for the missing fields",
            false,
        ),
    ]
    .into_iter()
    .enumerate()
    {
        let version = index as i32 * 2 + 2;
        let source =
            format!("{declarations}template Main {{ button {{ on click => emit {call} }} }}\r\n");
        lsp.change(&file, version, json!([{"text": source}])).await;
        let diagnostics = lsp.diagnostics(&file, Some(version)).await;
        let issue = diagnostics
            .iter()
            .find(|item| item["code"] == code)
            .unwrap_or_else(|| panic!("{call}: {diagnostics:?}"));
        let request = json!({"textDocument": {"uri": file}, "range": issue["range"],
            "context": {"diagnostics": [issue], "only": ["quickfix"]}});
        let actions = lsp
            .request("textDocument/codeAction", request.clone())
            .await;
        assert_eq!(actions.as_array().unwrap().len(), 1, "{call}: {actions}");
        assert_eq!(actions[0]["title"], title);
        assert_eq!(actions[0]["isPreferred"], preferred);
        assert_eq!(actions[0]["kind"], "quickfix");
        let change = &actions[0]["edit"]["documentChanges"][0];
        assert_eq!(
            change["textDocument"],
            json!({"uri": file, "version": version})
        );
        if index == 0 {
            let start = source.find("idd").unwrap();
            let expected =
                json!({ "start": position(&source, start), "end": position(&source, start + 3) });
            assert_eq!(issue["range"], expected);
            assert_eq!(
                change["edits"],
                json!([{"range": expected, "newText": "id"}])
            );
            let related = &issue["relatedInformation"][0]["location"];
            assert_eq!(related["uri"], file.as_str());
            assert_eq!(
                related["range"]["start"],
                position(&source, source.find("update(id:").unwrap())
            );
        }
        let changes = change["edits"]
            .as_array()
            .unwrap()
            .iter()
            .rev()
            .map(|edit| json!({"range": edit["range"], "text": edit["newText"]}))
            .collect::<Vec<_>>();
        lsp.change(&file, version + 1, json!(changes)).await;
        let after = lsp.diagnostics(&file, Some(version + 1)).await;
        assert!(after.is_empty(), "{call}: {after:?}");
        assert_eq!(
            lsp.request("textDocument/codeAction", request).await,
            json!([])
        );
    }
}

#[tokio::test]
async fn typed_action_diagnostics_preserve_values_and_ambiguous_arguments() {
    let root = tempfile::tempdir().unwrap();
    let file = uri(&root.path().join("actions.fret"));
    let declarations =
        "@fret(1)\naction update(id: u64, label: String)\naction cast(u64)\naction pause()\n";
    let mut lsp = Session::new(root.path()).await;
    lsp.open(&file, 1, declarations).await;
    for (index, (call, code, message)) in [
        (
            "cast(null)",
            "action.payload-type",
            "The positional payload requires `u64`",
        ),
        (
            r#"update(id: -1, label: "ok")"#,
            "action.payload-type",
            "Field `id` requires `u64`",
        ),
        (
            "cast()",
            "action.payload-arity",
            "one positional payload of type `u64`",
        ),
        (
            r#"update(key: 7u64, title: "ok")"#,
            "action.payload-field",
            "Missing fields `id: u64`, `label: String`",
        ),
        (
            r#"update(id: 7u64, id: 8u64, label: "ok")"#,
            "action.payload-field",
            "Duplicate action payload field `id`",
        ),
        (
            "pause(/* keep this */ null)",
            "action.payload-arity",
            "send `NoPayload`",
        ),
    ]
    .into_iter()
    .enumerate()
    {
        let version = index as i32 + 2;
        let source =
            format!("{declarations}template Main {{ button {{ on click => emit {call} }} }}\n");
        lsp.change(&file, version, json!([{"text": source}])).await;
        let diagnostics = lsp.diagnostics(&file, Some(version)).await;
        let issue = diagnostics
            .iter()
            .find(|item| item["code"] == code)
            .unwrap_or_else(|| panic!("{call}: {diagnostics:?}"));
        assert!(
            issue["message"].as_str().unwrap().contains(message),
            "{call}: {issue}"
        );
        assert_eq!(lsp.request("textDocument/codeAction", json!({
            "textDocument": {"uri": file}, "range": issue["range"], "context": {"diagnostics": [issue]}
        })).await, json!([]), "{call}");
    }
}

#[tokio::test]
async fn a_lexical_action_value_shadows_the_host_schema() {
    let root = tempfile::tempdir().unwrap();
    let file = uri(&root.path().join("actions.fret"));
    let source = r#"@fret(1)
action submit(id: u64) = "host.submit"
template Main {
    param alternate: Action<String>
    button { on click => { let submit = alternate; emit submit("Hello") } }
}
"#;
    let mut lsp = Session::new(root.path()).await;
    lsp.open(&file, 1, source).await;
    let diagnostics = lsp.diagnostics(&file, Some(1)).await;
    assert!(
        diagnostics.iter().all(|item| item["severity"] != 1),
        "{diagnostics:?}"
    );
    let hover = lsp
        .request(
            "textDocument/hover",
            at(&file, source, source.find("emit submit").unwrap() + 7),
        )
        .await;
    let detail = hover["contents"]["value"].as_str().unwrap();
    assert!(detail.contains("let submit = alternate"), "{detail}");
    assert!(!detail.contains("ActionWireEnvelope"), "{detail}");
}

#[tokio::test]
async fn ineffective_scroll_warning_tracks_the_live_document() {
    let directory = tempfile::tempdir().unwrap();
    let uri = uri(&directory.path().join("entry.fret"));
    let source = "@fret(1)\ntemplate Main {\n    box { overscroll-behavior: \"contain\"; }\n}\n";
    let mut lsp = Session::new(directory.path()).await;
    lsp.open(&uri, 1, source).await;
    let items = lsp.diagnostics(&uri, Some(1)).await;
    assert_eq!(items.len(), 1, "{items:?}");
    assert_eq!(items[0]["code"], "W104_INEFFECTIVE_SCROLL_PROP");
    assert_eq!(items[0]["severity"], 2);
    assert_eq!(
        items[0]["range"],
        json!({
            "start": {"line": 2, "character": 31},
            "end": {"line": 2, "character": 40},
        })
    );
    assert!(
        items[0]["message"].as_str().unwrap().ends_with(
            "Fix: switch the container to scroll_view or remove the no-op scroll property"
        )
    );

    lsp.change(
        &uri,
        2,
        json!([{"text": source.replace("box", "scroll_view")}]),
    )
    .await;
    assert!(lsp.diagnostics(&uri, Some(2)).await.is_empty());
}
