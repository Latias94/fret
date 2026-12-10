use fret_tooling::{
    Source, {DocumentIndex, hover, plan_rename, standard_descriptor_catalog},
};
use fret_tooling::{
    catalog::TagScope,
    semantic::{Projection, RenameError},
};

const URI: &str = "main.fret";

#[test]
fn rename_tracks_lexical_fields_and_ignores_strings_and_comments() {
    let text = r##"@fret(1)
extern rows: List<Any>
state row: String = "outer"
component Main() {
    text(row)
    for row in rows key row.id {
        // row.name refers to a record field.
        text(f"{row.name}")
        text(r#"{row.name}"#)
    }
}
"##;
    let index = DocumentIndex::new(URI, text);
    let projection = Projection {
        index: &index,
        imports: Default::default(),
    };
    let position = index
        .position(text.find("{row.name}").unwrap() + 2)
        .unwrap();
    let plan = plan_rename(&[projection], URI, index.revision(), position, "item").unwrap();
    assert_eq!(plan.len(), 1);
    assert_eq!(plan[0].edits.len(), 3);
    let source = Source::new(URI, text);
    assert_eq!(
        source
            .apply(source.version(), &plan[0].edits)
            .unwrap()
            .text(),
        text.replace("for row", "for item")
            .replace("key row.id", "key item.id")
            .replacen("f\"{row.name}", "f\"{item.name}", 1)
    );
}

#[test]
fn reserved_query_roots_cannot_be_authored_by_rename() {
    let text = "@fret(1)\ntokens Spacing as spacing { gap: Length = 12px }\ncomponent Main() { row(gap: $spacing.gap) }\n";
    let index = DocumentIndex::new(URI, text);
    let projection = Projection {
        index: &index,
        imports: Default::default(),
    };
    let position = index.position(text.find("$spacing").unwrap() + 1).unwrap();
    for reserved in ["env", "view"] {
        assert!(
            matches!(plan_rename(std::slice::from_ref(&projection), URI, index.revision(), position, reserved), Err(RenameError::InvalidName(name)) if name == reserved)
        );
    }
}

#[test]
fn hover_treats_nested_comments_as_trivia() {
    let text = "@fret(1)\ncomponent Main() { /* outer /* row */ */ row(opacity: 0.5) }\n";
    let index = DocumentIndex::new(URI, text);
    let catalog = standard_descriptor_catalog();
    let scope = TagScope::default();
    let hover = |byte| hover(&index, &catalog, &scope, index.position(byte).unwrap());
    assert!(hover(text.find("row").unwrap() + 1).is_none());
    assert!(hover(text.rfind("row").unwrap() + 1).is_some());
    assert!(hover(text.find("opacity:").unwrap() + 1).is_some());
}
