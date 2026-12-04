#![forbid(unsafe_code)]

mod support;

use fret_tooling::registry_lock::FRET_LOCK_FILE;
use serde_json::{Value, json};
use std::{
    env, fs,
    path::{Path, PathBuf},
    process::Command,
};
use support::{Session, at, position, uri};

#[tokio::test]
async fn unsaved_import_revalidates_every_open_dependent() {
    let directory = tempfile::tempdir().unwrap();
    let root = dunce::canonicalize(directory.path()).unwrap();
    let part = root.join("part.fret");
    let middle = root.join("middle.fret");
    let entry = root.join("entry.fret");
    let exported = "export template Card { box; }\n";
    let middle_text = "import \"part.fret\" as=ui\nexport template Panel { use ui::Card; }\n";
    let entry_text = "import \"middle.fret\" as=kit\ntemplate Main { use kit::Panel; }\n";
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
        json!([{"text": "export template Card { box disabled=true; }\n"}]),
    )
    .await;
    let diagnostics = lsp.diagnostics(&part, Some(4)).await;
    assert!(
        diagnostics
            .iter()
            .any(|item| item["code"] == "E001_KDL_BARE_BOOL")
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
    let original = "template Main {\r\n    text \"🦊é\" disabled=true\r\n}\r\n";
    let mut lsp = Session::new(directory.path()).await;
    lsp.open(&uri, 7, original).await;
    let old = lsp.diagnostics(&uri, Some(7)).await;
    assert_eq!(old[0]["code"], "E001_KDL_BARE_BOOL");
    let bool_range =
        json!({"start": {"line": 1, "character": 24}, "end": {"line": 1, "character": 28}});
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
            "textDocument": {"uri": uri, "version": 7}, "edits": [{"range": bool_range, "newText": "#true"}]
        }])
    );
    assert!(action[0]["edit"].get("changes").is_none());
    let split = json!({"start": {"line": 1, "character": 11}, "end": {"line": 1, "character": 12}});
    assert_eq!(
        lsp.request("textDocument/codeAction", actions(split, &old))
            .await,
        json!([])
    );
    lsp.change(&uri, 9, json!([
        {"range": {"start": {"line": 1, "character": 10}, "end": {"line": 1, "character": 12}}, "rangeLength": 2, "text": "界"},
        {"range": {"start": {"line": 1, "character": 11}, "end": {"line": 1, "character": 12}}, "text": "éé"}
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
    lsp.change(&uri, 8, json!([{"text": "template Main { box; }"}]))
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
    lsp.open(&uri, 1, "template Main {\r\n    text \"🦊é\"\r\n}\r\n")
        .await;
    assert!(lsp.diagnostics(&uri, Some(1)).await.is_empty());
    lsp.change(
        &uri,
        2,
        json!([{
            "range": {"start": {"line": 1, "character": 50}, "end": {"line": 1, "character": 70}},
            "rangeLength": 0, "text": " disabled=true"
        }]),
    )
    .await;
    let diagnostic = &lsp.diagnostics(&uri, Some(2)).await[0];
    assert_eq!(diagnostic["code"], "E001_KDL_BARE_BOOL");
    assert_eq!(
        diagnostic["range"],
        json!({
            "start": {"line": 1, "character": 24}, "end": {"line": 1, "character": 28}
        })
    );
}

#[tokio::test]
async fn split_surrogate_batch_suppresses_edits_until_full_sync() {
    let directory = tempfile::tempdir().unwrap();
    let uri = uri(&directory.path().join("unicode.fret"));
    let text = "template Main {\r\n    text \"🦊é\" disabled=true\r\n}\r\n";
    let mut lsp = Session::new(directory.path()).await;
    lsp.open(&uri, 7, text).await;
    let old = lsp.diagnostics(&uri, Some(7)).await;
    let quickfix = |diagnostics: &[Value]| {
        json!({
            "textDocument": {"uri": uri}, "range": old[0]["range"], "context": {"diagnostics": diagnostics}
        })
    };
    let site = at(&uri, text, "template ".len());
    let mut rename = site.clone();
    rename["newName"] = json!("Renamed");
    assert!(
        !lsp.request("textDocument/prepareRename", site.clone())
            .await
            .is_null()
    );
    lsp.change(&uri, 8, json!([
        {"range": old[0]["range"], "rangeLength": 4, "text": "#true"},
        {"range": {"start": {"line": 1, "character": 11}, "end": {"line": 1, "character": 12}}, "text": "X"}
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
        json!([{ "range": old[0]["range"], "text": "#true" }]),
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
            {"range": old[0]["range"], "text": "false"}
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
    assert_eq!(edit["edits"][0]["newText"], "#false");
    lsp.change(&uri, 11, json!([{"text": text.replace("true", "#false")}]))
        .await;
    assert!(lsp.diagnostics(&uri, Some(11)).await.is_empty());
    let result = lsp.request("textDocument/rename", rename).await;
    assert_eq!(result["documentChanges"][0]["textDocument"]["version"], 11);
}

#[tokio::test]
async fn quick_fixes_use_current_diagnostics_when_clients_omit_data() {
    let directory = tempfile::tempdir().unwrap();
    let uri = uri(&directory.path().join("main.fret"));
    let text = "template Main { box disabled=true; }\n";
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
            "#true"
        );
        let mut wrong_range = params.clone();
        wrong_range["range"] = json!({"start": position(text, 0), "end": position(text, 0)});
        assert_eq!(
            lsp.request("textDocument/codeAction", wrong_range).await,
            json!([])
        );
        lsp.change(&uri, 2, json!([{"text": text.replace("true", "#true")}]))
            .await;
        assert!(lsp.diagnostics(&uri, Some(2)).await.is_empty());
        assert_eq!(
            lsp.request("textDocument/codeAction", params).await,
            json!([])
        );
    }
}

#[tokio::test]
async fn legacy_edit_clients_receive_no_document_changes() {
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
    let text = "template Main { box disabled=true; }\n";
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
    let clean = "template Main { box; }\n";
    lsp.change(&uri, 2, json!([{"text": clean}])).await;
    let mut params = at(&uri, clean, "template ".len());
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
    let text = "export template Panel { box; }\n";
    fs::write(&target, text).unwrap();
    fs::write(
        outside.join("consumer.fret"),
        "import \"panel.fret\"\ntemplate Main { use Panel; }\n",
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
        let mut params = at(&uri, text, "export template ".len());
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
    let disk = "export template Card { box; }\n";
    fs::write(&path, disk).unwrap();
    let card = uri(&path);
    let draft = "\nexport template Card { box; }\n";
    let mut lsp = Session::new(root).await;
    let entries = [
        (
            uri(&root.join("package.fret")),
            "import \"@vendor/ui/card.fret\"\ntemplate Main { use Card; }\n",
        ),
        (
            uri(&root.join("relative.fret")),
            "import \"vendor/card.fret\"\ntemplate Main { use Card; }\n",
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
        assert_eq!(definition[0]["range"]["start"]["line"], 1);
    }
    lsp.change(
        &card,
        3,
        json!([{"text": draft.replace("box;", "box disabled=true;")}]),
    )
    .await;
    for (entry, _) in &entries {
        assert_eq!(
            lsp.diagnostics(entry, Some(1)).await[0]["code"],
            "E001_KDL_BARE_BOOL"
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
    fs::write(&path, "export template Card { box; }\n").unwrap();
    std::os::unix::fs::symlink(&path, &alias).unwrap();
    let mut lsp = Session::new(root).await;
    let entries = [
        (
            uri(&root.join("direct.fret")),
            "import \"card.fret\"\ntemplate Main { use Card; }\n",
        ),
        (
            uri(&root.join("linked.fret")),
            "import \"alternate.fret\"\ntemplate Main { use Card; }\n",
        ),
    ];
    for (entry, text) in &entries {
        lsp.open(entry, 1, text).await;
        assert!(lsp.diagnostics(entry, Some(1)).await.is_empty());
    }
    let direct = uri(&path);
    let direct_draft = "\nexport template Card { box; }\n";
    lsp.open(&direct, 10, direct_draft).await;
    assert!(lsp.diagnostics(&direct, Some(10)).await.is_empty());
    for (entry, _) in &entries {
        assert!(lsp.diagnostics(entry, Some(1)).await.is_empty());
    }
    let linked = uri(&alias);
    lsp.open(&linked, 2, "export template Card { box disabled=true; }\n")
        .await;
    assert_eq!(
        lsp.diagnostics(&linked, Some(2)).await[0]["code"],
        "E001_KDL_BARE_BOOL"
    );
    for (entry, _) in &entries {
        let issue = &lsp.diagnostics(entry, Some(1)).await[0];
        assert_eq!(issue["code"], "E001_KDL_BARE_BOOL");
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
    assert_eq!(definition[0]["range"]["start"]["line"], 1);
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
        r##"
tokens { design.accent "#223344"; }
template Private { box; }
export template Card {
    param caption "Welcome"
    slot footer
}
"##,
    )
    .unwrap();
    let uri = uri(&root.join("main.fret"));
    let start = concat!(
        "import \"shared.fret\" as=ui\n",
        "extern app.title string read-only=#true\n",
        "state ready #true\n",
        "computed chosen \"{ready}\"\n",
        "tokens { design.space 12; }\n",
        "template Main {\n    param title \"Hello\"\n",
    );
    let mut lsp = Session::new(root).await;
    lsp.open(&uri, 1, &format!("{start}    box\n}}\n")).await;
    for (index, (input, expected, excluded)) in [
        ("    se|", "select", "state"),
        ("    text_|", "text_input", "select"),
        ("    select { box part=tr|; }", "trigger", "option"),
        ("    text_input placeh|", "placeholder", "icon-path"),
        (
            "    text_input disabled=#true placeh|",
            "placeholder",
            "icon-path",
        ),
        ("    box { flex-wr|; }", "flex-wrap", "placeholder"),
        ("    box { flex-wrap wr|; }", "wrap", "nowrap"),
        ("    box flex-wrap=|", "nowrap", "wrap-all"),
        ("    box align-items=\"ce|\"", "center", "nowrap"),
        (
            "    box justify-content=space-|",
            "space-between",
            "stretch",
        ),
        ("    box role=bu|", "button", "nowrap"),
        ("    box cursor=po|", "pointer", "nowrap"),
        (
            "    box gap=$design.sp|",
            "$design.space",
            "$ui::design.accent",
        ),
        (
            "    box bg=$ui::design.a|",
            "$ui::design.accent",
            "$design.space",
        ),
        ("    use ui::Ca|", "ui::Card", "ui::Private"),
        ("    use ui::Card cap|", "caption", "placeholder"),
        ("    use ui::Card { slot fo|; }", "footer", "default"),
        ("    text \"{rea|}\"", "ready", "app.title"),
        ("    text \"{cho|}\"", "chosen", "ready"),
        ("    text \"{app.ti|}\"", "app.title", "Private"),
        ("    text \"{ti|}\"", "title", "app.title"),
        ("    text bind:value=\"app.ti|\"", "app.title", "Private"),
        ("    computed local \"1-rea|\"", "ready", "app.title"),
        ("    box flex-wrap=|", "wrap", "trigger"),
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
async fn navigation_and_rename_follow_namespaces_and_lexical_scopes() {
    let directory = tempfile::tempdir().unwrap();
    let root = dunce::canonicalize(directory.path()).unwrap();
    let leaf_path = root.join("shared file.fret");
    let main_path = root.join("main.fret");
    let other_path = root.join("other.fret");
    let leaf = concat!(
        "export style \".pill:hover\" { opacity 0.5; }\n",
        "style \".local-only\" { opacity 0.8; }\n",
        "tokens { brand.gap 12; }\n",
        "state count 1\n",
        "computed doubled \"{count + count}\"\n",
        "export template Card {\n",
        "    param title \"Label\"\n",
        "    slot footer\n",
        "    box class=\"pill local-only\" gap=$brand.gap\n",
        "    text \"{doubled} {title} {{count}}\"\n",
        "}\n",
        "export template Taken { box; }\n",
        "template Local { state count 7; text \"{count}\"; }\n",
    );
    let main = concat!(
        "import \"shared file.fret\" as=ui\n",
        "template Main {\n",
        "    box class=pill gap=$ui::brand.gap\n",
        "    text \"🐈 {ui::doubled}\"\n",
        "    use ui::Card title=\"Call\" { slot footer { text \"End\"; }; }\n",
        "}\n",
    );
    let other = concat!(
        "import \"./shared file.fret\" as=lib\n",
        "template Another { use lib::Card; box gap=$lib::brand.gap class=pill; }\n",
    );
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
        ("ui::brand.gap", 7, "brand.gap"),
        ("ui::doubled", 6, "doubled"),
        ("class=pill", 7, "pill"),
        ("title=\"Call\"", 1, "title"),
        ("slot footer", 6, "footer"),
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
        (from_main("ui::brand.gap", 6), "brand.spacing", 4),
        (from_main("class=pill", 7), "chip", 4),
        (from_main("ui::doubled", 5), "twice", 3),
        (
            at(&leaf_uri, leaf, leaf.find("state count").unwrap() + 7),
            "total",
            3,
        ),
        (from_main("ui::Card", 1), "controls", 4),
        (from_main("title=\"Call\"", 1), "caption", 3),
        (from_main("slot footer", 6), "tail", 2),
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
    let installed = "export template Tile { box; }\n";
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
        "import \"@vendor/tile/index.fret\" as=local\n",
        "import \"@fret-ui/app/components/button.fret\" as=app\n",
        "template Main { use local::Tile; }\n",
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
        "export template Tile { box disabled=false; }\n",
    )
    .await;
    assert_eq!(
        lsp.diagnostics(&library_uri, Some(5)).await[0]["code"],
        "E001_KDL_BARE_BOOL"
    );
    assert_eq!(
        lsp.diagnostics(&main_uri, Some(1)).await[0]["code"],
        "E001_KDL_BARE_BOOL"
    );
    lsp.notify(
        "textDocument/didSave",
        json!({"textDocument": {"uri": library_uri}}),
    )
    .await;
    assert_eq!(
        lsp.diagnostics(&main_uri, Some(1)).await[0]["code"],
        "E001_KDL_BARE_BOOL"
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
        "export template Tile { box disabled=false; }\n",
    )
    .unwrap();
    lsp.notify("workspace/didChangeWatchedFiles", watch(&library_path, 2))
        .await;
    assert_eq!(
        lsp.diagnostics(&main_uri, Some(1)).await[0]["code"],
        "E001_KDL_BARE_BOOL"
    );
}

fn fret_binary() -> PathBuf {
    let workspace = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
    let target = Path::new(env!("CARGO_TARGET_TMPDIR")).join("fret-cli");
    let output = Command::new(env!("CARGO"))
        .current_dir(workspace)
        .args([
            "build",
            "--locked",
            "-p",
            "fret-cli",
            "--bin",
            "fret",
            "--message-format=json-render-diagnostics",
            "--target-dir",
        ])
        .arg(&target)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout)
        .unwrap()
        .lines()
        .filter_map(|line| serde_json::from_str::<Value>(line).ok())
        .find_map(|message| {
            if message["reason"] == "compiler-artifact" && message["target"]["name"] == "fret" {
                message["executable"].as_str().map(PathBuf::from)
            } else {
                None
            }
        })
        .expect("Cargo did not report the fret executable")
}

#[tokio::test]
async fn cli_written_lock_updates_open_imports_through_the_registered_watcher() {
    let fret = fret_binary();
    let directory = tempfile::tempdir().unwrap();
    let registry = directory.path().join("registry");
    let root = directory.path().join("project");
    fs::create_dir(&registry).unwrap();
    fs::create_dir(&root).unwrap();
    let root = dunce::canonicalize(&root).unwrap();
    let installed = "export template Tile { box; }\n";
    fs::write(registry.join("index.fret"), installed).unwrap();
    fs::write(
        registry.join("fret-registry.json"),
        json!({
            "schema_version": 1,
            "recipes": [{"id": "@vendor/tile", "version": "1.0.0", "license": "MIT",
                "entry": "index.fret", "files": [{"path": "index.fret", "uri": "index.fret",
                    "sha256": fret_tooling::sha256(installed.as_bytes())}]}]
        })
        .to_string(),
    )
    .unwrap();
    let install = |dest: &str| {
        let output = Command::new(&fret)
            .current_dir(&root)
            .args(["add", "@vendor/tile", "--mode", "import", "--from"])
            .arg(&registry)
            .args(["--dest", dest])
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
    };

    let main = "import \"@vendor/tile/index.fret\" as=local\ntemplate Main { use local::Tile; }\n";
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
    let logical = "@fret-ui/stories/app/workspace.fret";
    let source = format!("import {logical:?} as=demo\ntemplate Main {{ use demo::Story; }}\n");
    let provider = fret_ui_assets::BuiltinAssetProvider::new();
    let catalog = fret_tooling::stories::StoryCatalog::discover(provider.story_sources()).unwrap();
    let story = catalog.get("app.workspace").unwrap();
    assert_eq!(story.uri.as_str(), logical);
    let mut lsp = Session::new(root.path()).await;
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
    assert!(path.ends_with("stories/app/workspace.fret"), "{path:?}");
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
        source.find("::Story").unwrap() + "::Story".len(),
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

    let invalid = draft.replace("StoryDraft { box; }", "StoryDraft { box disabled=true; }");
    lsp.change(&target, 3, json!([{"text": invalid}])).await;
    assert_eq!(
        lsp.diagnostics(&entry, Some(1)).await[0]["code"],
        "E001_KDL_BARE_BOOL"
    );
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
    assert_eq!(
        lsp.diagnostics(&entry, Some(1)).await[0]["code"],
        "E001_KDL_BARE_BOOL"
    );
    let disk = root.path().join("vendor/ui/app/workspace.fret");
    fs::create_dir_all(disk.parent().unwrap()).unwrap();
    fs::write(&disk, "export template Story { box; }\n").unwrap();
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
        "import \"@fret-ui/app/components/button.fret\" as=app\n",
        "template Main { use app::Button; box bg=$app::accent.primary; }\n",
    );
    let mut lsp = Session::new(directory.path()).await;
    lsp.open(&uri, 1, text).await;
    assert!(
        lsp.diagnostics(&uri, Some(1))
            .await
            .iter()
            .all(|issue| issue["severity"] != 1)
    );
    let template = at(&uri, text, text.find("::Button").unwrap() + 3);
    let definitions = lsp
        .request("textDocument/definition", template.clone())
        .await;
    let target = definitions[0]["uri"]
        .as_str()
        .unwrap()
        .parse::<tower_lsp_server::ls_types::Uri>()
        .unwrap();
    let source = fs::read_to_string(target.to_file_path().unwrap()).unwrap();
    let declaration =
        source.find("export template \"Button\"").unwrap() + "export template \"".len();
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
            .contains("\"name\": \"Button\"")
    );

    let start = text.find("$app::accent.primary").unwrap();
    let completion = at(&uri, text, start + "$app::accent.pr".len());
    let items = lsp.request("textDocument/completion", completion).await;
    assert!(
        items
            .as_array()
            .unwrap()
            .iter()
            .any(|item| item["label"] == "$app::accent.primary")
    );
    let token = at(&uri, text, start + "$app::".len());
    let hover = lsp.request("textDocument/hover", token.clone()).await;
    assert!(
        hover["contents"]["value"]
            .as_str()
            .unwrap()
            .contains("$app::accent.primary")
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
    assert_eq!(paths, ["dark.fret", "light.fret"]);
}

#[tokio::test]
async fn workspace_folder_changes_rebase_imports_and_republish_diagnostics() {
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path();
    let nested = root.join("pages");
    fs::create_dir(&nested).unwrap();
    fs::write(root.join("card.fret"), "export template Card { box; }\n").unwrap();
    let main = uri(&nested.join("main.fret"));
    let text = "import \"../card.fret\"\ntemplate Main { use Card; }\n";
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
async fn diagnostics_include_the_shared_skin_contract_lints() {
    let directory = tempfile::tempdir().unwrap();
    let uri = uri(&directory.path().join("skin.fret"));
    let text = r#"
style "::part(option):focus-visible" { opacity 0.5; }
style ".number:indeterminate" { opacity 0.5; }
template Row { box part=item; }
template Entry {
    box {
        select {
            button part=trigger label="Choose"
            box part=content { text "One" part=option item-key=one; }
        }
        drag_number { text part=input class=number; }
        tree_view row-template=Row on-rename=rename-item {
            scroll_view scroll-axis=vertical { host_slot id=rows part=content; }
        }
    }
}
"#;
    let mut lsp = Session::new(directory.path()).await;
    lsp.open(&uri, 1, text).await;
    let issues = lsp.diagnostics(&uri, Some(1)).await;
    for code in [
        "W101_UNSTYLED_CONTROL_STATE",
        "W102_ACTION_WITHOUT_PART",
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
            "style \"box > text\" { opacity 0.5; }\n",
            "E031_DISALLOWED_CSS_COMBINATOR",
            "provide",
        ),
        (
            "template Entry { text font-siz=10; }\n",
            "E021_UNKNOWN_PROP",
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
async fn formatting_preserves_comments_and_slashdash() {
    let directory = tempfile::tempdir().unwrap();
    let uri = uri(&directory.path().join("format.fret"));
    let input = "// keep the 🦊\r\ntemplate  Main { /- box; /* note */ text \"é\" /- width=8; }";
    let mut lsp = Session::new(directory.path()).await;
    lsp.open(&uri, 1, input).await;
    let request =
        json!({"textDocument": {"uri": uri}, "options": {"tabSize": 4, "insertSpaces": true}});
    let formatted = lsp
        .request("textDocument/formatting", request.clone())
        .await;
    let expected =
        "// keep the 🦊\ntemplate Main {\n    /- box\n    /* note */ text \"é\" /- width=8\n}\n";
    assert_eq!(
        formatted,
        json!([{
            "range": {"start": position(input, 0), "end": position(input, input.len())}, "newText": expected,
        }])
    );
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
    let library = "tokens { brand.accent 12; }\nexport template Card { param title \"Initial\"; slot footer; }\n";
    let text = r#"import "shared.fret" as=ui
extern host.enabled bool read-only=#true
state active #true
computed enabled "{active && host.enabled}"
template Main {
    select {
        button part=trigger
    }
    box flex-wrap=nowrap gap=$ui::brand.accent
    use ui::Card
    text "{enabled}"
}
"#;
    let mut lsp = Session::new(directory.path()).await;
    lsp.open(&shared, 1, library).await;
    lsp.open(&uri, 1, text).await;
    let tags = fret_tooling::standard_tags();
    let schema = fret_tooling::ProjectSchema::new(&tags);
    let hover = |word: &str, offset: usize| at(&uri, text, text.find(word).unwrap() + offset);
    let select = lsp.request("textDocument/hover", hover("select", 1)).await;
    assert_eq!(
        select["contents"]["value"],
        fret_tooling::symbol_docs(&schema, "select", &tags).unwrap()
    );
    for (word, offset, expected) in [
        ("part=trigger", 7, "select part=trigger"),
        ("flex-wrap", 3, "nowrap"),
        ("nowrap", 1, "flex-wrap"),
        ("ui::brand.accent", 6, "$ui::brand.accent"),
        ("ui::Card", 5, "Initial"),
        ("host.enabled", 1, "extern host.enabled: bool (read-only)"),
        ("{active", 2, "state active"),
        ("{enabled", 2, "computed enabled"),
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
        json!([{"text": library.replace("Initial", "Unsaved")}]),
    )
    .await;
    let result = lsp
        .request("textDocument/hover", hover("ui::Card", 5))
        .await;
    assert!(
        result["contents"]["value"]
            .as_str()
            .unwrap()
            .contains("Unsaved")
    );
}
