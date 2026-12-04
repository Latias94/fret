#![forbid(unsafe_code)]

use fret_tooling::native::{
    catalog::TagScope,
    semantic::{NativeProjection, NativeRenameError},
};
use fret_tooling::{
    Source,
    native::{NativeDocumentIndex, hover_native, plan_native_rename, standard_descriptor_catalog},
};

const URI: &str = "main.fret";

#[test]
fn rename_tracks_lexical_fields_and_ignores_strings_and_comments() {
    let text = r##"@fret(1)
extern rows: List<Any>
state row: String = "outer"
template Main {
    text(row)
    for row in (rows) key (row.id) {
        // row.name refers to a record field.
        text(f"{row.name}")
        text(r#"{row.name}"#)
    }
}
"##;
    let index = NativeDocumentIndex::new(URI, text);
    let projection = NativeProjection {
        index: &index,
        imports: Default::default(),
    };
    let position = index
        .position(text.find("{row.name}").unwrap() + 2)
        .unwrap();
    let plan = plan_native_rename(&[projection], URI, index.revision(), position, "item").unwrap();
    assert_eq!(plan.len(), 1);
    assert_eq!(plan[0].edits.len(), 3);
    let source = Source::new(URI, text);
    assert_eq!(
        source
            .apply(source.version(), &plan[0].edits)
            .unwrap()
            .text(),
        text.replace("for row", "for item")
            .replace("key (row.id)", "key (item.id)")
            .replacen("f\"{row.name}", "f\"{item.name}", 1)
    );
}

#[test]
fn reserved_query_roots_cannot_be_authored_by_rename() {
    let text = "@fret(1)\n@tokens { gap: 12px }\ntemplate Main { box { gap: $(gap) } }\n";
    let index = NativeDocumentIndex::new(URI, text);
    let projection = NativeProjection {
        index: &index,
        imports: Default::default(),
    };
    let position = index.position(text.find("$(gap)").unwrap() + 3).unwrap();
    for reserved in ["env.color-scheme", "input.device", "self.width"] {
        assert!(
            matches!(plan_native_rename(std::slice::from_ref(&projection), URI, index.revision(), position, reserved), Err(NativeRenameError::InvalidName(name)) if name == reserved)
        );
    }
}

#[test]
fn native_hover_treats_nested_comments_as_trivia() {
    let text = "@fret(1)\ntemplate Main { /* outer /* box */ */ box { clip-children: true } }\n";
    let index = NativeDocumentIndex::new(URI, text);
    let catalog = standard_descriptor_catalog();
    let scope = TagScope::default();
    let hover = |byte| hover_native(&index, &catalog, &scope, index.position(byte).unwrap());
    assert!(hover(text.find("box").unwrap() + 1).is_none());
    assert!(hover(text.rfind("box").unwrap() + 1).is_some());
    assert!(hover(text.find("clip-children").unwrap() + 1).is_some());
}
