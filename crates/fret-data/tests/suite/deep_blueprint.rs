use fret_data::BlueprintNode;

#[test]
fn deep_blueprint_equality_uses_the_debug_stack_budget() {
    std::thread::Builder::new()
        .stack_size(2 * 1024 * 1024)
        .spawn(|| {
            fn chain(leaf: &str) -> BlueprintNode {
                let node = |tag: &str, children| BlueprintNode {
                    tag: tag.into(),
                    children,
                    entries: Default::default(),
                    span: Default::default(),
                    exported: false,
                    has_block: true,
                };
                (0..8192).fold(node(leaf, Vec::new()), |child, _| node("box", vec![child]))
            }
            let original = chain("text");
            let same = chain("text");
            let changed = chain("button");
            assert!(original == same);
            assert!(original != changed);
            for mut root in [original, same, changed] {
                while let Some(child) = root.children.pop() {
                    root = child;
                }
            }
        })
        .unwrap()
        .join()
        .unwrap();
}

#[cfg(feature = "hot-reload")]
#[test]
fn deep_blocks_compile_expand_and_revalidate_live_parts_on_a_debug_stack() {
    use fret_core::{NodeKind, UiTree};
    use fret_data::{
        DataStore, parse_blueprint,
        patch::{CustomTagSpec, patch_blueprint},
        schema::{PartPlacement, PartSpec},
    };

    const TAGS: &[CustomTagSpec] = &[CustomTagSpec::new("deep_control", &[]).with_parts(&[
        PartSpec::required("track").with_placement(PartPlacement::DirectChild),
        PartSpec::optional("thumb").with_placement(PartPlacement::DescendantOf("track")),
        PartSpec::optional("grip").with_placement(PartPlacement::DescendantOf("track")),
    ])];
    std::thread::Builder::new()
        .stack_size(2 * 1024 * 1024)
        .spawn(|| {
            // A 30th pair exceeds the default CST depth with this leaf.
            let pairs = 29;
            let source = format!(
                "@fret(1)\nextern selected: Bool\ntemplate Main {{ deep_control {{ box @part(track) {{\n{}\ntext {{ key: \"deep\"; part: selected ? \"thumb\" : \"grip\"; value: \"before\"; }}\n{}\n}} }} }}",
                "box {\nif (true) {\n".repeat(pairs),
                "}\n}\n".repeat(pairs),
            );
            let program = parse_blueprint(&source).unwrap().compile(TAGS).unwrap();
            let mut tree = UiTree::new();
            let mut store = DataStore::new();
            let selected = store.path("selected");
            assert!(store.set(selected, false.into()));
            let mut mount = program.mount(&mut tree, &mut store, "Main", Default::default()).unwrap();
            let leaf = tree.find_by_key(mount.root(), "deep").unwrap();
            assert_eq!(mount.part(leaf), Some("grip"));
            assert!(store.set(selected, true.into()));
            mount.flush(&mut tree, &mut store).unwrap();
            assert_eq!(mount.part(leaf), Some("thumb"));
            let edited = source.replace("before", "after");
            patch_blueprint(&mut tree, &mut store, &mut mount, parse_blueprint(&edited).unwrap()).unwrap();
            assert_eq!(tree.kind(leaf), Some(&NodeKind::Text("after".into())));
        })
        .unwrap()
        .join()
        .unwrap();
}
