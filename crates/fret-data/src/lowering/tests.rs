use super::*;
use fret_core::UiTree;
use fret_syntax::{GreenElement, GreenNode};
use std::fmt::Write;

#[test]
fn mounted_blueprint_releases_all_green_nodes() {
    const NODE_COUNT: usize = 10_000;
    let mut source = String::from("@fret(1)\nexport template Main {\n");
    for index in 1..NODE_COUNT {
        writeln!(source, "    text &item_{index} {{ value: \"item\"; }}").unwrap();
    }
    source.push('}');
    let parse = fret_syntax::parse(&source);
    let root = parse.root();
    let mut pending = vec![root.green()];
    let mut green_handles = Vec::new();
    while let Some(green) = pending.pop() {
        green_handles.push(Arc::<GreenNode>::downgrade(green));
        pending.extend(green.children().iter().filter_map(|element| match element {
            GreenElement::Node(child) => Some(child),
            GreenElement::Token(_) => None,
        }));
    }
    let module = lower_document(&parse, 0).unwrap().compile(&[]).unwrap();
    drop((source, root, parse));
    let mut tree = UiTree::new();
    let mut store = crate::DataStore::new();
    let mounted = module
        .mount(&mut tree, &mut store, "Main", Default::default())
        .unwrap();
    assert_eq!(tree.children(mounted.root()).len(), NODE_COUNT - 1);
    assert!(green_handles.iter().all(|node| node.upgrade().is_none()));
}

#[test]
fn declaration_attachments_are_consumed_once_and_checked_at_their_span() {
    let source = r#"@fret(1)
state count: Int = 1 @anchor("count")
action save(Length) = "host.id" @codec("logical-px") @anchor("save")
"#;
    let parsed = parse_blueprint(source).unwrap();
    let count = parsed.declarations("state").next().unwrap();
    assert_eq!(count.prop("@anchor").unwrap().as_str(), Some("count"));
    let action = parsed.declarations("action").next().unwrap();
    assert_eq!(action.name().unwrap(), "host.id");
    assert_eq!(action.text("@codec"), Some("logical-px"));
    assert_eq!(action.text("@anchor"), Some("save"));
    let duplicate = source.replace(
        "@anchor(\"count\")",
        "@anchor(\"count\") @anchor(\"second\")",
    );
    let error = parse_blueprint(&duplicate).unwrap_err();
    assert!(error.message.contains("duplicate"), "{error:?}");
    for (declaration, attachment) in [
        ("action save()", "@host-action"),
        ("extern path: String", "@host-path"),
    ] {
        let legacy = format!("@fret(1)\n{declaration} {attachment}(\"host.id\")\n");
        let error = parse_blueprint(&legacy).unwrap_err();
        assert!(error.message.contains(attachment), "{error:?}");
        assert_eq!(error.span.start, legacy.find(attachment).unwrap());
    }
}
