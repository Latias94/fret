use fret_data::asset::{AssetUri, PackageRoots};
use fret_tooling::stories::{StoryCatalog, StoryError, StoryFixture, parse_story_header};

const SOURCE: &str = r#"// fret-story {"schema":1,"id":"app.workspace","title":"Workspace","symbols":["NumberField"],"viewport":[960,720],"fixture":"app.workspace"}
// This is not part of the template.
export template Story {
    text "A preview" id=message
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
        "export template Story {\n    text \"A preview\" id=message\n}"
    );
    assert_eq!(catalog.for_symbol("app::number_field").count(), 2);
    assert_eq!(catalog.for_symbol("number_field").count(), 2);
    assert_eq!(catalog.for_symbol("missing::NumberField").count(), 0);
    assert_eq!(catalog.for_symbol("studio::NumberField").count(), 0);
}

#[test]
fn header_and_template_spans_follow_fret_line_endings_and_utf8_bytes() {
    let header = "// fret-story {\"schema\":1,\"id\":\"sample\",\"title\":\"Café 測試\",\"symbols\":[\"Text\"],\"viewport\":[960,720]}";
    for newline in [
        "\n", "\r\n", "\r", "\u{2028}", "\u{2029}", "\u{85}", "\u{b}", "\u{c}",
    ] {
        let prefix = format!("\u{feff}{header}{newline}// 前置き{newline}");
        let body = format!("export template Story {{{newline}    text \"Écran 🎨\"{newline}}}");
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
fn rejects_invalid_story_contracts() {
    assert!(matches!(
        parse_story_header("template Story { box; }"),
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
