use fret_data::asset::{
    AssetBytes, AssetUri, LoadOutcome, MemoryAssetProvider, PackageRoots, load_blueprint,
};
use fret_tooling::stories::{StoryCatalog, StoryError, StoryFixture, parse_story_header};

const SOURCE: &str = r#"// fret-story {"schema":1,"id":"app.workspace","title":"Workspace","symbols":["NumberField"],"viewport":[960,720],"fixture":"app.workspace"}
// This is not part of the component.
@fret(1)
@story("app.workspace")

export component Story() {
    text &message("A preview")
}

component Helper() { frame }
"#;

fn uri(file: &str) -> AssetUri {
    let mut roots = PackageRoots::new();
    roots.insert("@fret_ui/stories").unwrap();
    roots
        .resolve(&format!("@fret_ui/stories/src/app/{file}.fret"))
        .unwrap()
}

#[test]
fn discovers_stories_by_id_and_extracts_the_exact_export_span() {
    let other = SOURCE
        .replace("\"id\":\"app.workspace\",", "")
        .replace("@story(\"app.workspace\")", "@story(\"another\")");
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
        "export component Story() {\n    text &message(\"A preview\")\n}"
    );
    assert_eq!(catalog.for_symbol("app::number_field").count(), 2);
    assert_eq!(catalog.for_symbol("number_field").count(), 2);
    assert_eq!(catalog.for_symbol("missing::NumberField").count(), 0);
    assert_eq!(catalog.for_symbol("studio::NumberField").count(), 0);
}

#[test]
fn header_and_component_spans_follow_fret_line_endings_and_utf8_bytes() {
    let header = "// fret-story {\"schema\":1,\"id\":\"sample\",\"title\":\"Café 測試\",\"symbols\":[\"Text\"],\"viewport\":[960,720]}";
    for newline in ["\n", "\r\n"] {
        let prefix = format!(
            "{header}{newline}// 前置き{newline}@fret(1){newline}@story(\"sample\"){newline}"
        );
        let body = format!("export component Story() {{{newline}    text(\"Écran 🎨\"){newline}}}");
        let source = format!("{prefix}{body}{newline}component After() {{ frame }}");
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
fn standalone_snippets_only_search_components_called_from_story() {
    let source = r#"// fret-story {"schema":1,"id":"standalone","title":"Standalone","symbols":["Text","Chip"],"viewport":[320,240]}
@fret(1)
@story("standalone")
component Unused() { Chip() }
component Chip() { frame }
component Helper() { text("Reachable") }
export component Story() { Helper() }
"#;
    let catalog = StoryCatalog::discover([(uri("standalone"), source)]).unwrap();
    let story = catalog.get("standalone").unwrap();
    assert_eq!(story.snippet(), "export component Story() { Helper() }");
    assert_eq!(
        story.snippet_for_symbol("text"),
        Some(r#"component Helper() { text("Reachable") }"#)
    );
    assert!(story.snippet_for_symbol("Chip").is_none());
    assert_eq!(catalog.for_symbol("Chip").count(), 1);
}

#[test]
fn linked_snippets_resolve_the_reachable_same_named_helper_and_its_original_span() {
    let source = r#"// fret-story {"schema":1,"id":"linked","title":"Linked","symbols":["widgets::Chip","Unused"],"viewport":[320,240]}
@fret(1)
@story("linked")
import "./_unused.fret" as spare
import "./_live.fret" as scene
import "./other.fret" as other
export component Story() {
    other::Chip()
    scene::Page()
}
"#;
    let live = concat!(
        "@fret(1)\r\n",
        "import \"./_widgets.fret\" as widgets\r\n",
        "// Préambule 🎨\r\n",
        "export component Page() { Details() }\r\n",
        "component Details() {\r\n    widgets::Chip &live\r\n}",
        "\r\n"
    );
    let unused = r#"@fret(1)
import "./_widgets.fret" as widgets
export component Page() { Details() }
component Details() {
    widgets::Chip &unused
    widgets::Unused()
}
"#;
    let mut roots = PackageRoots::new();
    roots.insert("@fret_ui/stories").unwrap();
    let mut provider = MemoryAssetProvider::new(roots);
    for (asset, text) in [
        ("@fret_ui/stories/src/app/linked.fret", source),
        ("@fret_ui/stories/src/app/_live.fret", live),
        ("@fret_ui/stories/src/app/_unused.fret", unused),
        (
            "@fret_ui/stories/src/app/_widgets.fret",
            "@fret(1)\nexport import \"./_components.fret\"\n",
        ),
        (
            "@fret_ui/stories/src/app/_components.fret",
            "@fret(1)\nexport component Chip() { frame }\nexport component Unused() { frame }\n",
        ),
        (
            "@fret_ui/stories/src/app/other.fret",
            "@fret(1)\nexport component Chip() { frame }\n",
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
        .linked_snippet_for_symbol("widgets::chip", &compiled)
        .unwrap()
        .unwrap();
    let expected = "component Details() {\r\n    widgets::Chip &live\r\n}";
    let start = live.find(expected).unwrap();
    assert_eq!(snippet.uri, uri("_live"));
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
        parse_story_header("@fret(1)\ncomponent Story() { frame }"),
        Err(StoryError::MissingHeader)
    ));
    assert!(matches!(
        parse_story_header(&SOURCE.replace("\"schema\":1", "\"schema\":2")),
        Err(StoryError::UnsupportedSchema(2))
    ));
    assert!(
        matches!(parse_story_header(&SOURCE.replace("\"fixture\":\"app.workspace\"", "\"fixture\":\"unknown\"")), Err(StoryError::UnknownFixture(name)) if name == "unknown")
    );
    assert!(matches!(
        parse_story_header(&SOURCE.replace("@story(\"app.workspace\")", "@story(\"\")")),
        Err(StoryError::InvalidField("@story"))
    ));
    assert!(matches!(
        parse_story_header(&format!("{SOURCE}\n@story(\"app.workspace\")\n")),
        Err(StoryError::DuplicateDirective)
    ));
    let private = SOURCE.replace("export component", "component");
    let error = StoryCatalog::discover([(uri("private"), private.as_str())]).unwrap_err();
    assert!(matches!(error.kind, StoryError::MissingEntry));
    let two_entries = format!("{SOURCE}\nexport component Story() {{ frame }}\n");
    let error = StoryCatalog::discover([(uri("two"), two_entries.as_str())]).unwrap_err();
    assert!(matches!(error.kind, StoryError::DuplicateEntry));
    let error = StoryCatalog::discover([(uri("z"), SOURCE), (uri("a"), SOURCE)]).unwrap_err();
    assert_eq!(error.uri, uri("z"));
    assert!(
        matches!(error.kind, StoryError::DuplicateId { id, first } if id == "app.workspace" && first == uri("a"))
    );
}

#[test]
fn directive_supplies_identity_with_or_without_a_matching_legacy_id() {
    let directive_identity = SOURCE.replace("\"id\":\"app.workspace\",", "");
    for source in [SOURCE, &directive_identity] {
        let catalog =
            StoryCatalog::discover_symbol([(uri("workspace"), source)], "NumberField").unwrap();
        let story = catalog.get("app.workspace").unwrap();
        assert_eq!(story.header, parse_story_header(SOURCE).unwrap());
    }
}

#[test]
fn legacy_id_does_not_replace_a_missing_story_directive() {
    let source = SOURCE.replace("@story(\"app.workspace\")\n", "");
    let error = parse_story_header(&source).unwrap_err();
    assert!(matches!(error, StoryError::MissingDirective));
    let error = StoryCatalog::discover([(uri("header-only"), source.as_str())]).unwrap_err();
    assert!(matches!(error.kind, StoryError::MissingDirective));
    let error =
        StoryCatalog::discover_symbol([(uri("header-only"), source.as_str())], "NumberField")
            .unwrap_err();
    assert!(matches!(error.kind, StoryError::MissingDirective));
}

#[test]
fn story_identity_conflicts_are_reported_during_symbol_discovery() {
    let source = SOURCE.replace("@story(\"app.workspace\")", "@story(\"app.other\")");
    let asset = uri("conflict");
    let error = StoryCatalog::discover_symbol([(asset.clone(), source.as_str())], "NumberField")
        .unwrap_err();
    assert_eq!(error.uri, asset);
    let message = error.kind.to_string();
    assert!(
        message.contains("@story") && message.contains("app.other"),
        "{message}"
    );
    assert!(message.contains("app.workspace"), "{message}");
    assert!(parse_story_header(&source).is_err());
    assert_eq!(
        StoryCatalog::discover_symbol([(uri("unrelated"), source.as_str())], "Switch")
            .unwrap()
            .iter()
            .count(),
        0
    );

    let StoryError::ConflictingId { span, .. } = parse_story_header(&source).unwrap_err() else {
        panic!("expected an identity conflict");
    };
    assert_eq!(&source[span.start..span.start + span.len], "\"app.other\"");
}

#[test]
fn registry_story_excerpts_keep_the_original_uri_and_source() {
    let source = include_str!("../../../../registries/stories/src/app/workspace.fret");
    let uri = uri("workspace");
    let catalog =
        StoryCatalog::discover_symbol([(uri.clone(), source)], "app::number_field").unwrap();
    let story = catalog.get("app.workspace").unwrap();
    assert_eq!(story.uri, uri);
    let snippet = story.snippet_for_symbol("app::number_field").unwrap();
    assert!(snippet.starts_with("export component WorkspacePage("));
    assert!(snippet.contains("app::NumberField"));
    assert!(source.contains(snippet));
}
