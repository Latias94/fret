#![forbid(unsafe_code)]

use fret_data::asset::{AssetUri, PackageRoots};
use fret_tooling::{
    ByteSpan, ProjectSchema, Source,
    semantic::{Location, RenameError, SemanticIndex},
};

fn index(files: &[(&str, &str)]) -> SemanticIndex {
    let roots = PackageRoots::default();
    let mut index = SemanticIndex::new(roots.clone());
    for &(uri, text) in files {
        index.insert(roots.resolve(uri).unwrap(), Source::new(uri, text));
    }
    index
}

fn asset(uri: &str) -> AssetUri {
    PackageRoots::default().resolve(uri).unwrap()
}

fn loc(uri: &AssetUri, start: usize, len: usize) -> Location {
    Location {
        uri: uri.clone(),
        span: ByteSpan {
            start,
            end: start + len,
        },
    }
}

#[test]
fn innermost_binding_prefix_shadows_exact_outer_paths() {
    let text = r#"extern row.name string
template Main {
    text "{row.name}"
    state row.name "Outer"
    for item=row in="{rows}" key=id {
        text "{row.name}"
    }
}
template Other {
    for item=row in="{row.name}" key=id { text "{row.name}"; }
}
"#;
    let uri = asset("main.fret");
    let index = index(&[(uri.as_str(), text)]);
    let declaration = text.find("item=row").unwrap() + "item=".len();
    let usage = text.find("        text").unwrap() + "        text \"{".len();
    assert_eq!(
        index.definitions(&uri, usage + 4),
        [loc(&uri, declaration, 3)]
    );
    let outside = text.rfind("in=\"{row.name}").unwrap() + "in=\"{".len();
    assert_eq!(
        index.definitions(&uri, outside),
        [loc(&uri, "extern ".len(), 8)]
    );
    let inner = text.rfind("{row.name}").unwrap() + 1;
    let other_row = text.rfind("item=row").unwrap() + "item=".len();
    assert_eq!(index.definitions(&uri, inner), [loc(&uri, other_row, 3)]);
    let plan = index.rename(&uri, usage + 4, "entry").unwrap();
    let edits = &plan.edits[&uri];
    assert_eq!(
        edits
            .iter()
            .map(|edit| (edit.start, edit.end))
            .collect::<Vec<_>>(),
        [(declaration, declaration + 3), (usage, usage + 3),]
    );
    let source = index.source(&uri).unwrap();
    assert_eq!(
        source.apply(source.version(), edits).unwrap().text(),
        text.replacen("item=row", "item=entry", 1)
            .replace("        text \"{row.name}", "        text \"{entry.name}")
    );
}

#[test]
fn explicit_theme_selects_projected_tokens_under_a_shared_alias() {
    let text = r#"theme Light { import "light.fret" as=ui; }
theme Dark { import "dark.fret" as=ui; }
template Main {
    box theme=Light { box gap=$ui::size; }
    box theme=Dark gap=$ui::size
}
"#;
    let light = "tokens { size 12; light-only 8; }\nimport \"shared.fret\"\n";
    let dark = "tokens { size 24; dark-only 16; }\nimport \"shared.fret\"\n";
    let uri = asset("main.fret");
    let index = index(&[
        (uri.as_str(), text),
        ("light.fret", light),
        ("dark.fret", dark),
        ("shared.fret", "tokens { shared 4; }\n"),
    ]);
    let light_use = text.find("$ui::size").unwrap();
    let dark_use = text.rfind("$ui::size").unwrap();
    for (usage, expected, value, other, present, absent) in [
        (
            light_use,
            "light.fret",
            12,
            24,
            "$ui::light-only",
            "$ui::dark-only",
        ),
        (
            dark_use,
            "dark.fret",
            24,
            12,
            "$ui::dark-only",
            "$ui::light-only",
        ),
    ] {
        let byte = usage + "$ui::".len();
        assert_eq!(
            index.definitions(&uri, byte),
            [loc(&asset(expected), "tokens { ".len(), 4)]
        );
        let hover = index
            .hover(&uri, byte, &ProjectSchema::new(&[]), &[])
            .unwrap();
        assert!(hover.text.contains(&value.to_string()), "{hover:?}");
        assert!(!hover.text.contains(&other.to_string()), "{hover:?}");
        let items = index.completions(&uri, byte, &[]);
        assert!(items.iter().any(|item| item.label == present));
        assert!(items.iter().any(|item| item.label == "$ui::shared"));
        assert!(!items.iter().any(|item| item.label == absent));
    }
    let plan = index
        .rename(&uri, light_use + "$ui::".len(), "dark-only")
        .unwrap();
    assert_eq!(plan.edits.len(), 2);
    assert_eq!(plan.edits[&uri].len(), 1);
    assert_eq!(plan.edits[&uri][0].start, light_use + "$ui::".len());
    assert_eq!(plan.edits[&asset("light.fret")].len(), 1);
    assert!(matches!(
        index.rename(&uri, light_use + "$ui::".len(), "light-only"),
        Err(RenameError::Conflict)
    ));
}

#[test]
fn slot_predicates_reference_only_the_literal_in_the_enclosing_template() {
    let text = r##"export template Panel {
    if "{has_slot('footer')}" { slot footer; }
    text "prefix has_slot('footer') {has_slot( \"footer\" )}"
    text #"{'has_slot("footer")'}"#
}
template Other { slot footer; }
template Main { use Panel { slot footer { box; }; }; }
"##;
    let uri = asset("main.fret");
    let index = index(&[(uri.as_str(), text)]);
    let slot = text.find("slot footer").unwrap() + "slot ".len();
    let single = text.find("has_slot('footer')").unwrap() + "has_slot('".len();
    let double = text.find("\\\"footer\\\"").unwrap() + "\\\"".len();
    let supplied = text.rfind("slot footer").unwrap() + "slot ".len();
    for usage in [single, double] {
        assert_eq!(index.definitions(&uri, usage), [loc(&uri, slot, 6)]);
        assert_eq!(
            index.references(&uri, usage, true),
            [single, slot, double, supplied].map(|start| loc(&uri, start, 6))
        );
    }
    let edits = index.rename(&uri, double, "actions").unwrap().edits;
    let source = index.source(&uri).unwrap();
    let renamed = source.apply(source.version(), &edits[&uri]).unwrap();
    assert_eq!(
        renamed.text(),
        text.replacen("has_slot('footer')", "has_slot('actions')", 1)
            .replacen("slot footer", "slot actions", 1)
            .replace("\\\"footer\\\"", "\\\"actions\\\"")
            .replace("use Panel { slot footer", "use Panel { slot actions")
    );
}

#[test]
fn reserved_environment_token_names_cannot_be_authored_by_rename() {
    let text = "tokens { gap 12; }\ntemplate Main { box gap=$gap; }\n";
    let uri = asset("main.fret");
    let index = index(&[(uri.as_str(), text)]);
    for reserved in ["env", "env.color-scheme", "env.custom"] {
        assert!(
            matches!(index.rename(&uri, text.find("$gap").unwrap() + 1, reserved), Err(RenameError::InvalidName(name)) if name == reserved)
        );
    }
    assert!(
        index
            .rename(&uri, text.find("$gap").unwrap() + 1, "envoy.gap")
            .is_ok()
    );
}

#[test]
fn slashdashed_entries_hide_only_their_own_tokens() {
    let text = "template Main {\n    /- box clip-children=#true\n    box /- clip-children=(ignored)#false clip-children=#true\n    box /- { text \"hidden\"; } { text \"visible\"; }\n}\n";
    let uri = asset("main.fret");
    let index = index(&[(uri.as_str(), text)]);
    let schema = ProjectSchema::new(&[]);
    let omitted_key = text.find("/- clip-children=").unwrap() + "/- ".len();
    let valid_key = text.rfind("clip-children=").unwrap();
    assert!(index.completions(&uri, omitted_key + 2, &[]).is_empty());
    assert!(index.hover(&uri, omitted_key + 2, &schema, &[]).is_none());
    assert!(
        index
            .completions(&uri, valid_key + 2, &[])
            .iter()
            .any(|item| item.label == "clip-children")
    );
    assert!(index.hover(&uri, valid_key + 2, &schema, &[]).is_some());
    let hidden = text.find("text \"hidden\"").unwrap();
    let visible = text.find("text \"visible\"").unwrap();
    assert!(index.hover(&uri, hidden + 1, &schema, &[]).is_none());
    assert!(index.hover(&uri, visible + 1, &schema, &[]).is_some());
    assert!(
        index
            .hover(&uri, text.find("/- box").unwrap() + 4, &schema, &[])
            .is_none()
    );
}
