use fret_data::asset::{
    AssetBytes, AssetUri, LoadOutcome, MemoryAssetProvider, PackageRoots, load_blueprint,
};
use fret_tooling::stories::{StoryCatalog, StoryError, StoryFixture, parse_story_header};

const SOURCE: &str = r#"// fret-story {"schema":1,"id":"app.workspace","title":"Workspace","symbols":["NumberField"],"viewport":[960,720],"fixture":"app.workspace"}
// This is not part of the template.
@fret(1)

export template Story {
    text &message("A preview")
}

template Helper { box; }
"#;

fn uri(file: &str) -> AssetUri {
    let mut roots = PackageRoots::new();
    roots.insert("@fret-ui/stories").unwrap();
    roots
        .resolve(&format!("@fret-ui/stories/app/{file}.fret"))
        .unwrap()
}

#[test]
fn discovers_stories_by_id_and_extracts_the_exact_export_span() {
    let other = SOURCE.replacen("\"id\":\"app.workspace\"", "\"id\":\"another\"", 1);
    let catalog =
        StoryCatalog::discover([(uri("first"), SOURCE), (uri("second"), &*other)]).unwrap();
    assert!(
        catalog
            .iter()
            .map(|story| story.header.id.as_str())
            .eq(["another", "app.workspace"])
    );
    let story = catalog.get("app.workspace").unwrap();
    assert_eq!(story.uri, uri("first"));
    assert_eq!(story.header.viewport, [960, 720]);
    assert_eq!(story.header.fixture, Some(StoryFixture::AppWorkspace));
    assert_eq!(
        story.snippet(),
        "export template Story {\n    text &message(\"A preview\")\n}"
    );
    assert_eq!(catalog.for_symbol("app::number_field").count(), 2);
    assert_eq!(catalog.for_symbol("number_field").count(), 2);
    assert_eq!(catalog.for_symbol("missing::NumberField").count(), 0);
    assert_eq!(catalog.for_symbol("studio::NumberField").count(), 0);
}

#[test]
fn header_and_template_spans_follow_fret_line_endings_and_utf8_bytes() {
    let header = "// fret-story {\"schema\":1,\"id\":\"sample\",\"title\":\"Café 測試\",\"symbols\":[\"Text\"],\"viewport\":[960,720]}";
    for newline in ["\n", "\r\n"] {
        let prefix = format!("{header}{newline}// 前置き{newline}@fret(1){newline}");
        let body = format!("export template Story {{{newline}    text(\"Écran 🎨\"){newline}}}");
        let source = format!("{prefix}{body}{newline}template After {{ box; }}");
        let catalog = StoryCatalog::discover([(uri("line-ending"), source.as_str())]).unwrap();
        let story = catalog.get("sample").unwrap();
        assert_eq!(story.header.title, "Café 測試");
        let snippet = story.snippet();
        assert_eq!(snippet, body);
        let start = snippet.as_ptr() as usize - source.as_ptr() as usize;
        assert_eq!(
            start..start + snippet.len(),
            prefix.len()..prefix.len() + body.len()
        );
    }
}

#[test]
fn standalone_snippets_only_search_templates_called_from_story() {
    let source = r#"// fret-story {"schema":1,"id":"standalone","title":"Standalone","symbols":["Text","Chip"],"viewport":[320,240]}
@fret(1)
template Unused { Chip() }
template Chip { box }
template Helper { text("Reachable") }
export template Story { Helper() }
"#;
    let catalog = StoryCatalog::discover([(uri("standalone"), source)]).unwrap();
    let story = catalog.get("standalone").unwrap();
    assert_eq!(story.snippet(), "export template Story { Helper() }");
    assert_eq!(
        story.snippet_for_symbol("text"),
        Some(r#"template Helper { text("Reachable") }"#)
    );
    assert!(story.snippet_for_symbol("Chip").is_none());
    assert_eq!(catalog.for_symbol("Chip").count(), 1);
}

#[test]
fn linked_snippets_resolve_the_reachable_same_named_helper_and_its_original_span() {
    let source = r#"// fret-story {"schema":1,"id":"linked","title":"Linked","symbols":["Chip","Unused"],"viewport":[320,240]}
@fret(1)
import "_unused.fret" as spare
import "_live.fret" as scene
import "@fret-ui/studio/chip.fret" as other
export template Story {
    other::Chip()
    scene::Page()
}
"#;
    let live = concat!(
        "@fret(1)\r\n",
        "import \"@fret-ui/app/index.fret\" as widgets\r\n",
        "// Préambule 🎨\r\n",
        "export template Page { Details() }\r\n",
        "template Details {\r\n    widgets::Chip &live\r\n}",
        "\r\n"
    );
    let unused = r#"@fret(1)
import "@fret-ui/app/index.fret" as widgets
export template Page { Details() }
template Details {
    widgets::Chip &unused
    widgets::Unused()
}
"#;
    let mut roots = PackageRoots::new();
    for package in ["@fret-ui/stories", "@fret-ui/app", "@fret-ui/studio"] {
        roots.insert(package).unwrap();
    }
    let mut provider = MemoryAssetProvider::new(roots);
    for (asset, text) in [
        ("@fret-ui/stories/app/linked.fret", source),
        ("@fret-ui/stories/app/_live.fret", live),
        ("@fret-ui/stories/app/_unused.fret", unused),
        (
            "@fret-ui/app/index.fret",
            "@fret(1)\nexport import \"components.fret\"\n",
        ),
        (
            "@fret-ui/app/components.fret",
            "@fret(1)\nexport template Chip { box }\nexport template Unused { box }\n",
        ),
        (
            "@fret-ui/studio/chip.fret",
            "@fret(1)\nexport template Chip { box }\n",
        ),
    ] {
        provider
            .insert(asset, AssetBytes::Static(text.as_bytes()))
            .unwrap();
    }
    let entry = uri("linked");
    let catalog = StoryCatalog::discover([(entry.clone(), source)]).unwrap();
    let story = catalog.get("linked").unwrap();
    let LoadOutcome::Ready(blueprint) = load_blueprint(&mut provider, &entry).unwrap() else {
        panic!("memory provider returned pending");
    };
    let compiled = blueprint.compile(&[]).unwrap();
    let snippet = story
        .linked_snippet_for_symbol("app::chip", &compiled)
        .unwrap()
        .unwrap();
    let expected = "template Details {\r\n    widgets::Chip &live\r\n}";
    let start = live.find(expected).unwrap();
    assert_eq!(snippet.uri, &uri("_live"));
    assert_eq!(snippet.span, start..start + expected.len());
    assert_eq!(snippet.text, expected);
    assert!(
        story
            .linked_snippet_for_symbol("Unused", &compiled)
            .unwrap()
            .is_none()
    );
}

#[test]
fn rejects_invalid_story_contracts() {
    assert!(matches!(
        parse_story_header("@fret(1)\ntemplate Story { box; }"),
        Err(StoryError::MissingHeader)
    ));
    assert!(matches!(
        parse_story_header(&SOURCE.replace("\"schema\":1", "\"schema\":2")),
        Err(StoryError::UnsupportedSchema(2))
    ));
    assert!(
        matches!(parse_story_header(&SOURCE.replace("\"fixture\":\"app.workspace\"", "\"fixture\":\"unknown\"")), Err(StoryError::UnknownFixture(name)) if name == "unknown")
    );
    let private = SOURCE.replace("export template", "template");
    let error = StoryCatalog::discover([(uri("private"), private.as_str())]).unwrap_err();
    assert!(matches!(error.kind, StoryError::MissingEntry));
    let two_entries = format!("{SOURCE}\nexport template Story {{ box; }}\n");
    let error = StoryCatalog::discover([(uri("two"), two_entries.as_str())]).unwrap_err();
    assert!(matches!(error.kind, StoryError::DuplicateEntry));
    let error = StoryCatalog::discover([(uri("z"), SOURCE), (uri("a"), SOURCE)]).unwrap_err();
    assert_eq!(error.uri, uri("z"));
    assert!(
        matches!(error.kind, StoryError::DuplicateId { id, first } if id == "app.workspace" && first == uri("a"))
    );
}
