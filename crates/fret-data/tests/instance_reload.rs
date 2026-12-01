use fret_core::{InputEvent, NodeId, UiTree};
use fret_data::patch::{MountOptions, MountedBlueprint, mount_blueprint, patch_blueprint};
use fret_data::{DataStore, UiBlueprint, UiValue, parse_blueprint};
use fret_render::Color;

#[test]
fn sibling_loops_keep_distinct_instances_when_spans_collide_and_sources_move() {
    let draft = r#"template Draft { state note: int = 0; text id=note "{note}"; }"#;
    let left = r#"for item=row in="{left}" key=self { use Draft id=draft; }"#;
    let right = r#"for item=row in="{right}" key=self { use Draft id=draft; }"#;
    let document = |first, second| {
        let mut source =
            parse_blueprint(&format!("{draft}\ntemplate Main {{ {first}; {second}; }}")).unwrap();
        let [first, second] = source.declarations[1].children.as_mut_slice() else {
            panic!("expected two loops");
        };
        second.span = first.span;
        second.children[0].span = first.children[0].span;
        source
    };
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    for name in ["left", "right"] {
        let path = store.path(name);
        assert!(store.set(path, vec![UiValue::I64(7)].into()));
    }
    let mut mount =
        mount_blueprint(&mut tree, &mut store, document(left, right), "Main", None).unwrap();
    let instances = |mount: &MountedBlueprint, tree: &UiTree| {
        let [left, right]: [NodeId; 2] = tree.children(mount.root()).try_into().unwrap();
        [left, right].map(|node| mount.instance(node).unwrap())
    };
    let [first, second] = instances(&mount, &tree);
    assert_ne!(first, second);
    assert!(mount.set_local(&mut store, first, "note", 12_i64.into()));
    assert!(mount.set_local(&mut store, second, "note", 34_i64.into()));

    patch_blueprint(&mut tree, &mut store, &mut mount, document(right, left)).unwrap();
    assert_eq!(instances(&mount, &tree), [second, first]);
    assert_eq!(mount.get_local(&store, first, "note"), Some(&12_i64.into()));
    assert_eq!(
        mount.get_local(&store, second, "note"),
        Some(&34_i64.into())
    );
}

#[test]
fn token_only_root_mounts_without_visual_nodes() {
    let source = parse_blueprint(r##"template Main { tokens { tint "#112233"; }; }"##).unwrap();
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mount = mount_blueprint(&mut tree, &mut store, source, "Main", None).unwrap();
    assert!(tree.children(mount.root()).is_empty());
}

#[test]
fn static_nodes_have_no_local_instance_and_projected_nodes_use_the_callers_state() {
    let source = parse_blueprint(
        r#"
        template Shell { box id=shell { slot default; } }
        template Main {
            state name "Draft"
            use Shell { text id=label "{name}"; }
        }
    "#,
    )
    .unwrap();
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mount = mount_blueprint(&mut tree, &mut store, source, "Main", None).unwrap();
    let shell = tree.find_by_key(mount.root(), "shell").unwrap();
    let label = tree.find_by_key(shell, "label").unwrap();
    assert_eq!(mount.instance(shell), None);
    assert_eq!(mount.instance(label), Some(mount.root_instance()));
}

#[test]
fn reloading_style_in_an_instance_keeps_the_unkeyed_editor_draft_and_ime() {
    let source = r##"
        style ".draft" { background "#4488cc"; }
        template Editor {
            tokens { ink "#ffffff"; }
            state note: string = "start"
            text_input class=draft color=$ink bind:value="{note}" commit=enter
        }
        template Main { use Editor; }
    "##;
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mut mount = parse_blueprint(source)
        .unwrap()
        .compile(&[])
        .unwrap()
        .mount(
            &mut tree,
            &mut store,
            "Main",
            MountOptions {
                track_changes: true,
                ..Default::default()
            },
        )
        .unwrap();
    let root = mount.root();
    let input = tree.children(root)[0];
    let instance = mount.instance(input).unwrap();
    let state = mount.local_path(instance, "note").unwrap();
    assert!(tree.set_focus_in(root, input));
    for event in [
        InputEvent::TextCommit(" draft".into()),
        InputEvent::ImePreedit {
            text: "输入".into(),
            selection_utf16: None,
        },
    ] {
        assert!(tree.dispatch(root, event, Default::default()).consumed);
    }
    let draft = tree.text_edit(input).unwrap().draft().to_owned();
    let marked = tree.marked_range_utf16(input);
    assert!(marked.is_some());
    mount.take_delta(&mut store);

    let changed = source.replace("#4488cc", "#ff0033");
    patch_blueprint(
        &mut tree,
        &mut store,
        &mut mount,
        parse_blueprint(&changed).unwrap(),
    )
    .unwrap();
    assert_eq!(tree.children(root), [input]);
    assert_eq!(tree.focused(), Some(input));
    assert_eq!(tree.text_edit(input).unwrap().draft(), draft);
    assert_eq!(tree.marked_range_utf16(input), marked);
    assert_eq!(mount.instance(input), Some(instance));
    assert_eq!(mount.local_path(instance, "note"), Some(state));
    assert!(mount.take_delta(&mut store).sessions_reset.is_empty());
    let style = tree.style(input).unwrap();
    assert_eq!(style.background, Color::from_srgb8(255, 0, 51, 255));
    assert_eq!(style.text_color, Color::WHITE);
}

#[test]
fn tightening_state_resets_only_the_incompatible_live_value() {
    let document = |declaration: &str| -> UiBlueprint {
        parse_blueprint(&format!(
            r#"
            template Main {{
                state changed{declaration} "default"
                state compatible{declaration} "default"
                text id=label "{{changed}} {{compatible}}"
            }}
        "#
        ))
        .unwrap()
    };
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mut mount = mount_blueprint(&mut tree, &mut store, document(""), "Main", None).unwrap();
    let instance = mount.root_instance();
    let old = mount.local_path(instance, "changed").unwrap();
    let kept = mount.local_path(instance, "compatible").unwrap();
    assert!(mount.set_local(&mut store, instance, "changed", 17_i64.into()));
    assert!(mount.set_local(&mut store, instance, "compatible", "keep".into()));
    patch_blueprint(&mut tree, &mut store, &mut mount, document(": string =")).unwrap();
    assert_ne!(mount.local_path(instance, "changed"), Some(old));
    assert_eq!(store.get(old), None);
    assert_eq!(
        mount.get_local(&store, instance, "changed"),
        Some(&"default".into())
    );
    assert_eq!(mount.local_path(instance, "compatible"), Some(kept));
    assert_eq!(
        mount.get_local(&store, instance, "compatible"),
        Some(&"keep".into())
    );
}
