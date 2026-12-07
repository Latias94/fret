use fret_core::{InputEvent, NodeId, UiTree};
use fret_data::patch::{MountOptions, MountedBlueprint, mount_blueprint, patch_blueprint};
use fret_data::{DataStore, PathPrivacy, UiBlueprint, UiValue, parse_blueprint};
use fret_render::Color;

#[test]
fn visual_links_follow_keyed_rows_and_retarget_compatible_nodes_on_reload() {
    let source = r#"
        @fret(1)

        style (&mark[data-visual-open]) {
            opacity: 0.5
        }
        template Main {
            for row in (rows) key (row.self) {
                box {
                    box &source
                    box &alternate
                    box &mark @visual-from(&source, open)
                }
            }
        }
    "#;
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let rows = store.path("rows");
    assert!(store.set(rows, vec![UiValue::I64(1), UiValue::I64(2)].into()));
    let mut mount = mount_blueprint(
        &mut tree,
        &mut store,
        parse_blueprint(source).unwrap(),
        "Main",
        None,
    )
    .unwrap();
    let row = tree.children(mount.root())[0];
    let [first, alternate, mark] = tree.children(row).try_into().unwrap();
    let other_mark = tree.children(tree.children(mount.root())[1])[2];
    tree.set_pseudo_state(first, fret_core::PseudoState::OPEN, true);
    mount.flush(&mut tree, &mut store).unwrap();
    assert_eq!(tree.state_attr(mark, "data-visual-open"), Some("true"));
    assert_eq!(tree.style(mark).unwrap().opacity, 0.5);
    assert_eq!(tree.state_attr(other_mark, "data-visual-open"), None);
    assert!(
        !tree
            .pseudo_state(mark)
            .contains(fret_core::PseudoState::OPEN)
    );
    assert_eq!(tree.focus_mode(mark), fret_core::FocusMode::None);

    patch_blueprint(
        &mut tree,
        &mut store,
        &mut mount,
        parse_blueprint(&source.replace("&source, open", "&alternate, open")).unwrap(),
    )
    .unwrap();
    assert_eq!(tree.children(row)[2], mark);
    assert_eq!(tree.state_attr(mark, "data-visual-open"), None);
    tree.set_pseudo_state(first, fret_core::PseudoState::OPEN, false);
    tree.set_pseudo_state(first, fret_core::PseudoState::OPEN, true);
    assert_eq!(tree.state_attr(mark, "data-visual-open"), None);
    tree.set_pseudo_state(alternate, fret_core::PseudoState::OPEN, true);
    assert_eq!(tree.state_attr(mark, "data-visual-open"), Some("true"));
    assert!(tree.remove_subtree(alternate));
    assert_eq!(tree.state_attr(mark, "data-visual-open"), None);
    mount.unmount(&mut tree, &mut store);
    assert!(tree.kind(mark).is_none());
}

#[test]
fn visual_from_rejects_stylesheets_and_bound_inline_values() {
    let style = r##"
        @fret(1)

        style (box) {
            visual-from: "#source selected"
        }
        template Main {
            box
        }
    "##;
    let error = parse_blueprint(style).unwrap().compile(&[]).unwrap_err();
    assert!(
        error
            .to_string()
            .contains("visual-from is an inline-only property")
    );

    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let source = store.path("source");
    assert!(store.set(source, "#anchor selected".into()));
    for value in ["source", "f\"#anchor selected\""] {
        let authored =
            format!("@fret(1)\ntemplate Main {{ box &anchor; box {{ visual-from: {value} }} }}");
        let error = mount_blueprint(
            &mut tree,
            &mut store,
            parse_blueprint(&authored).unwrap(),
            "Main",
            None,
        )
        .unwrap_err();
        assert!(error.to_string().contains("visual-from expects a literal"));
    }
}

#[test]
fn projection_b3_selection_flush_layout_and_extraction_allocate_nothing_after_warmup() {
    use fret_core::{
        PseudoState,
        layout::{LayoutPass, ViewportMetrics},
        paint::{PaintCache, extract_draw_list},
        text::TextLayoutCache,
    };

    const ROWS: i64 = 10_000;
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let rows = store.path("rows");
    assert!(store.set(rows, (0..ROWS).map(UiValue::I64).collect::<Vec<_>>().into()));
    let source = r#"
        @fret(1)

        style (&fill) {
            bg: #224466
        }
        style (&fill[data-visual-selected]) {
            bg: #446699
        }
        template Main {
            scroll_view {
                width: 960px
                height: 768px
                flex-direction: "column"
                for row in (rows) key (row.self) {
                    box &source {
                        height: 20px
                        flex-shrink: 0
                        flex-direction: "row"
                        box &fill @visual-from(&source, selected) {
                            flex-grow: 1
                        }
                    }
                }
            }
        }
    "#;
    let mut mounted = mount_blueprint(
        &mut tree,
        &mut store,
        parse_blueprint(source).unwrap(),
        "Main",
        None,
    )
    .unwrap();
    let root = mounted.root();
    let scroll = tree.children(root)[0];
    assert_eq!(tree.children(scroll).len(), ROWS as usize);
    let sources = [11, 12].map(|index| tree.children(scroll)[index]);
    let fills = sources.map(|source| tree.children(source)[0]);
    assert!(
        mounted
            .active_prop(&store, fills[0], "visual-from")
            .is_none()
    );
    let mut text = TextLayoutCache::new();
    let mut paint = PaintCache::new();
    let mut list = fret_render::DrawList::new();
    let viewport = ViewportMetrics::new((960.0, 768.0).into());
    let mut previous = 0;
    tree.set_pseudo_state(sources[previous], PseudoState::SELECTED, true);
    for frame in 0..20 {
        let next = previous ^ 1;
        let allocations = allocation_counter::measure(|| {
            tree.set_pseudo_state(sources[previous], PseudoState::SELECTED, false);
            tree.set_pseudo_state(sources[next], PseudoState::SELECTED, true);
            mounted.flush(&mut tree, &mut store).unwrap();
            tree.layout(LayoutPass::new(viewport));
            extract_draw_list(&tree, root, &mut text, &mut paint, 1.0, &mut list);
        });
        assert_eq!(
            tree.style(fills[previous]).unwrap().background,
            Color::from_srgb8(34, 68, 102, 255)
        );
        assert_eq!(
            tree.style(fills[next]).unwrap().background,
            Color::from_srgb8(68, 102, 153, 255)
        );
        assert_eq!(list.commands().len(), 768_usize.div_ceil(20) + 2);
        if frame >= 16 {
            assert_eq!(allocations.count_total, 0);
        }
        tree.clear_dirty();
        previous = next;
    }
}

#[test]
fn sibling_loops_keep_distinct_instances_when_spans_collide_and_sources_move() {
    let draft = r#"@fret(1)
template Draft { state note: Int = 0; text &note { value: note } }"#;
    let left = "for row in (left) key (row.self) { Draft &draft() }";
    let right = "for row in (right) key (row.self) { Draft &draft() }";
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
    let source = parse_blueprint(
        r#"@fret(1)
template Main { @tokens { tint: #112233 } }"#,
    )
    .unwrap();
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mount = mount_blueprint(&mut tree, &mut store, source, "Main", None).unwrap();
    assert!(tree.children(mount.root()).is_empty());
}

#[test]
fn static_nodes_have_no_local_instance_and_projected_nodes_use_the_callers_state() {
    let source = parse_blueprint(
        r#"
        @fret(1)

        template Shell {
            box &shell {
                key: "shell"
                slot default
            }
        }
        template Main {
            state name: String = "Draft"
            Shell() {
                text &label {
                    key: "label"
                    value: name
                }
            }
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
    let source = r#"
        @fret(1)

        style (.draft) {
            background: #4488cc
        }
        template Editor {
            @tokens {
                ink: #ffffff
            }
            state note: String = "start"
            text_input {
                class: "draft"
                color: $(ink)
                value <=> note using enter
            }
        }
        template Main {
            Editor()
        }
    "#;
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
@fret(1)

template Main {{
    state changed: {declaration} = "default"
    state compatible: {declaration} = "default"
    text &label {{
        value: f"{{changed}} {{compatible}}"
    }}
}}
        "#
        ))
        .unwrap()
    };
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mut mount =
        mount_blueprint(&mut tree, &mut store, document("Value"), "Main", None).unwrap();
    let instance = mount.root_instance();
    let old = mount.local_path(instance, "changed").unwrap();
    let kept = mount.local_path(instance, "compatible").unwrap();
    assert!(mount.set_local(&mut store, instance, "changed", 17_i64.into()));
    assert!(mount.set_local(&mut store, instance, "compatible", "keep".into()));
    patch_blueprint(&mut tree, &mut store, &mut mount, document("String")).unwrap();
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

#[test]
fn reload_refreshes_changed_defaults_only_while_they_are_untouched() {
    let source = r#"
        @fret(1)

        extern seed: Int = "seed"
        state heading: Value = seed + 1
        state preserved: Int = 7
        template Item {
            state amount: Int = seed + 2
            text {
                value: amount
            }
        }
        template Main {
            Item &untouched()
            Item &edited()
        }
    "#;
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let seed = store.key::<i64>("seed");
    assert!(store.set_typed(seed, 10));
    let mut mount = mount_blueprint(
        &mut tree,
        &mut store,
        parse_blueprint(source).unwrap(),
        "Main",
        None,
    )
    .unwrap();
    let [first, second]: [NodeId; 2] = tree.children(mount.root()).try_into().unwrap();
    let untouched = mount.instance(first).unwrap();
    let edited = mount.instance(second).unwrap();
    let heading = store
        .find_path(&mount.namespace().qualify("heading"))
        .unwrap();
    let preserved = store
        .find_path(&mount.namespace().qualify("preserved"))
        .unwrap();
    assert_eq!(
        mount.get_local(&store, untouched, "amount"),
        Some(&12_i64.into())
    );
    assert!(mount.set_local(&mut store, edited, "amount", 42_i64.into()));
    assert!(mount.set_local(&mut store, edited, "amount", 12_i64.into()));
    assert!(!store.set(preserved, 7_i64.into()));

    assert!(store.set_typed(seed, 20));
    patch_blueprint(
        &mut tree,
        &mut store,
        &mut mount,
        parse_blueprint(source).unwrap(),
    )
    .unwrap();
    assert_eq!(store.get(heading), Some(&11_i64.into()));
    assert_eq!(
        mount.get_local(&store, untouched, "amount"),
        Some(&12_i64.into())
    );

    let revised = source
        .replace("seed + 1", "seed + 3")
        .replace("seed + 2", "seed + 4")
        .replace("preserved: Int = 7", "preserved: Int = 8");
    patch_blueprint(
        &mut tree,
        &mut store,
        &mut mount,
        parse_blueprint(&revised).unwrap(),
    )
    .unwrap();
    assert_eq!(tree.children(mount.root()), [first, second]);
    assert_eq!(store.get(heading), Some(&23_i64.into()));
    assert_eq!(store.get(preserved), Some(&7_i64.into()));
    assert_eq!(
        mount.get_local(&store, untouched, "amount"),
        Some(&24_i64.into())
    );
    assert_eq!(
        mount.get_local(&store, edited, "amount"),
        Some(&12_i64.into())
    );
}

#[test]
fn reload_keeps_compatible_secret_instance_state_private() {
    let source = r#"
        @fret(1)

        template Main {
            state credential: String = "initial"
            text {
                value: credential ?? "redacted"
            }
        }
    "#;
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mut mount = mount_blueprint(
        &mut tree,
        &mut store,
        parse_blueprint(source).unwrap(),
        "Main",
        None,
    )
    .unwrap();
    let instance = mount.root_instance();
    let path = mount.local_path(instance, "credential").unwrap();
    assert!(store.set_privacy(path, PathPrivacy::Secret));
    let revised = source.replace("initial", "revised");
    patch_blueprint(
        &mut tree,
        &mut store,
        &mut mount,
        parse_blueprint(&revised).unwrap(),
    )
    .unwrap();

    assert_eq!(mount.local_path(instance, "credential"), Some(path));
    assert_eq!(store.get(path), Some(&"initial".into()));
    assert_eq!(store.privacy(path), Some(PathPrivacy::Secret));
    assert_eq!(store.public_value(path), None);
    let label = tree.children(mount.root())[0];
    assert_eq!(
        tree.kind(label),
        Some(&fret_core::NodeKind::Text("redacted".into()))
    );
}

#[test]
fn hard_reset_reinitializes_only_the_selected_mount_and_cancels_its_edit() {
    use fret_core::{ChangeSource, EditMode, EditPhase};

    let source = r#"
        @fret(1)

        extern seed: Int = "seed"
        state count: Value = count ?? 0
        state step: Value = count + seed
        state ordered: Value = later ?? 1
        state later: Int = 2
        template Main {
            state amount: Int = amount ?? step
            state note: String = f"{seed} note"
            text_input &editor {
                value <=> note using enter
            }
        }
    "#;
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let seed = store.key::<i64>("seed");
    assert!(store.set_typed(seed, 3));
    let module = parse_blueprint(source).unwrap().compile(&[]).unwrap();
    let [mut selected, peer] = [(); 2].map(|_| {
        module
            .mount(
                &mut tree,
                &mut store,
                "Main",
                MountOptions {
                    track_changes: true,
                    ..Default::default()
                },
            )
            .unwrap()
    });
    let [count, peer_count] = [&selected, &peer].map(|mount| {
        store
            .find_path(&mount.namespace().qualify("count"))
            .unwrap()
    });
    let step = store
        .find_path(&selected.namespace().qualify("step"))
        .unwrap();
    let ordered = store
        .find_path(&selected.namespace().qualify("ordered"))
        .unwrap();
    assert!(store.set(count, 100_i64.into()));
    assert!(store.set(step, 50_i64.into()));
    assert!(store.set(peer_count, 200_i64.into()));
    let root = selected.root();
    let editor = tree.children(root)[0];
    let instance = selected.root_instance();
    let note = selected.local_path(instance, "note").unwrap();
    let amount = selected.local_path(instance, "amount").unwrap();
    assert!(store.set(amount, 10_i64.into()));
    assert!(peer.set_local(
        &mut store,
        peer.root_instance(),
        "note",
        "peer value".into()
    ));
    assert!(tree.set_focus_in(root, editor));
    assert!(
        tree.dispatch(
            root,
            InputEvent::ImePreedit {
                text: "編集中".into(),
                selection_utf16: None
            },
            Default::default()
        )
        .consumed
    );
    assert!(tree.marked_range_utf16(editor).is_some());
    tree.emit_path_edit(
        editor,
        note,
        EditMode::Absolute("delayed".into()),
        EditPhase::Commit,
        ChangeSource::Keyboard,
    );
    let _ = selected.take_delta(&mut store);
    let _ = peer.take_delta(&mut store);
    assert!(store.set_typed(seed, 7));
    let host_revision = store.revision(seed.id());

    selected.hard_reset_state(&mut tree, &mut store).unwrap();
    assert!(
        store
            .publish_frame(&mut tree, [])
            .unwrap()
            .actions
            .is_empty()
    );
    assert_eq!(tree.children(root), [editor]);
    assert_eq!(tree.marked_range_utf16(editor), None);
    assert_eq!(tree.text_edit(editor).unwrap().draft(), "7 note");
    assert_eq!(selected.take_delta(&mut store).sessions_reset, [editor]);
    assert!(peer.take_delta(&mut store).sessions_reset.is_empty());
    assert_eq!(store.get(note), Some(&"7 note".into()));
    assert_eq!(store.get(count), Some(&0_i64.into()));
    assert_eq!(store.get(step), Some(&7_i64.into()));
    assert_eq!(store.get(ordered), Some(&1_i64.into()));
    assert_eq!(selected.local_path(instance, "amount"), Some(amount));
    assert_eq!(store.get(amount), Some(&7_i64.into()));
    assert_eq!(store.get(peer_count), Some(&200_i64.into()));
    assert_eq!(
        peer.get_local(&store, peer.root_instance(), "note"),
        Some(&"peer value".into())
    );
    assert_eq!(store.revision(seed.id()), host_revision);
    assert_eq!(store.get_typed(seed), Some(7));
}
