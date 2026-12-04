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
