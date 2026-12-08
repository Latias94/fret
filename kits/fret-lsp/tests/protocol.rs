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
            .iter()
            .filter(|item| item.severity == Severity::Warning)
            .collect();
        assert_eq!(actual.len(), expected.len());
        for (published, local) in actual.into_iter().zip(expected) {
            assert_eq!(published["code"], local.code.as_str());
            assert_eq!(published["message"], local.message);
            assert_eq!(
                published["range"],
                json!({
                    "start": position(text, local.primary.bytes.start),
                    "end": position(text, local.primary.bytes.end),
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
async fn quoted_motion_and_theme_references_navigate_to_visible_exports() {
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
        from Ready -> Done { &panel { play "ui::skin::pulse" duration: 80ms curve: "linear" } }
    }
    box &panel @theme(apply: "ui::skin::dark") @animation(track: "base", frames: "ui::skin::pulse", duration: 80ms, curve: "linear")
    box @theme(apply: "ui::skin::private")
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
        let offset = entry.find(&format!("::{name}\"")).unwrap() + 2;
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
