use std::time::Duration;

use fret_base::{BaseRuntime, CONTROL_TAGS, TreeRow, TreeViewSkin};
use fret_core::{
    ChangeSource, EditMode, InputEvent, KeyCode, KeyStroke, Modifiers, NodeId, PointerButton,
    PointerId, UiAction, UiTree, UiValue,
    input::{DragKindId, DragPayload, DropZone},
    layout::{LayoutPass, ViewportMetrics},
    text::TextLayoutCache,
};
use fret_data::{DataStore, parse_blueprint, patch::MountOptions};

fn layout(tree: &mut UiTree, text: &mut TextLayoutCache) {
    tree.layout(LayoutPass::new(ViewportMetrics::new([480.0, 320.0])).with_text(text, 1.0));
}

fn center(tree: &UiTree, node: NodeId) -> [f32; 2] {
    let rect = tree.visual_bounds(node).expect("node visual bounds");
    [rect.x + rect.width * 0.5, rect.y + rect.height * 0.5]
}

#[test]
fn drag_number_ctrl_click_edits_directly_wrap_around_and_relative_operators() {
    let source = r#"
@fret(1)
state angle: Number = 350.0
state single: Number = 20.0
template Main {
    col { width: 400px; height: 300px; gap: 8px;
        drag_number &angle_ctrl {
            key: "angle"
            value <=> angle
            min: 0.0
            max: 360.0
            step: 1.0
            wrap-around: true
            box @part(handle) { key: "angle_handle"; width: 120px; height: 32px; }
            text_input @part(input) { key: "angle_input"; width: 120px; height: 32px; }
        }
        drag_number &single_ctrl {
            key: "single"
            value <=> single
            min: -100.0
            max: 100.0
            scrub-input: true
            box @part(handle) { key: "single_handle"; width: 120px; height: 32px; }
            text_input @part(input) { key: "single_input"; width: 120px; height: 32px; }
        }
        drag_number &rel_ctrl {
            key: "rel"
            value <=> host_single
            relative: true
            min: -100.0
            max: 100.0
            box @part(handle) { key: "rel_handle"; width: 120px; height: 32px; }
            text_input @part(input) { key: "rel_input"; width: 120px; height: 32px; }
        }
        drag_number &mixed_ctrl {
            key: "mixed"
            value <=> host_mixed
            relative: true
            box @part(handle) { key: "mixed_handle"; width: 120px; height: 32px; }
            text_input @part(input) { key: "mixed_input"; width: 120px; height: 32px; }
        }
    }
}
"#;
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let rel_path = store.path("host_single");
    assert!(store.set(rel_path, UiValue::F64(20.0)));
    let mixed_path = store.path("host_mixed");
    let _ = store.set(mixed_path, UiValue::Null);
    let mut runtime = BaseRuntime::default();
    let mut text = TextLayoutCache::new();
    let mut mount = runtime
        .mount(
            &mut tree,
            &mut store,
            parse_blueprint(source).unwrap(),
            "Main",
            MountOptions::default(),
        )
        .unwrap();
    let root = mount.root();
    layout(&mut tree, &mut text);
    runtime.sync_layout(&mut tree);

    // 1. Wrap-around angle scrub: 350 + 25 -> 15 (mod 360).
    let handle = tree.find_by_key(root, "angle_handle").unwrap();
    let start = center(&tree, handle);
    runtime.dispatch(
        &mut tree,
        &mut store,
        root,
        InputEvent::PointerDown {
            id: PointerId::Mouse,
            point: start,
            button: PointerButton::Primary,
        },
        Default::default(),
    );
    runtime.dispatch(
        &mut tree,
        &mut store,
        root,
        InputEvent::PointerMove {
            id: PointerId::Mouse,
            point: [start[0] + 25.0, start[1]],
            delta: [25.0, 0.0],
        },
        Default::default(),
    );
    runtime.dispatch(
        &mut tree,
        &mut store,
        root,
        InputEvent::PointerUp {
            id: PointerId::Mouse,
            point: [start[0] + 25.0, start[1]],
            button: PointerButton::Primary,
        },
        Default::default(),
    );
    let _ = store.publish_frame(&mut tree, []).unwrap();
    runtime.flush(&mut tree, &mut store, &mut mount).unwrap();
    let angle_id = runtime
        .control(tree.find_by_key(root, "angle").unwrap())
        .unwrap();
    let angle = runtime
        .state(angle_id)
        .unwrap()
        .accepted_value()
        .as_f64()
        .unwrap();
    assert!(
        (0.0..360.0).contains(&angle) && angle < 350.0,
        "expected wrap-around angle into [0, 360), got {angle}"
    );

    // 2. Ctrl+Click (down + up within slop) on scrub handle enters text editing and selects all.
    let single_handle = tree.find_by_key(root, "single_handle").unwrap();
    let single_input = tree.find_by_key(root, "single_input").unwrap();
    tree.set_input_modifiers(Modifiers {
        ctrl: true,
        ..Default::default()
    });
    let pt = center(&tree, single_handle);
    runtime.dispatch(
        &mut tree,
        &mut store,
        root,
        InputEvent::PointerDown {
            id: PointerId::Mouse,
            point: pt,
            button: PointerButton::Primary,
        },
        Default::default(),
    );
    runtime.dispatch(
        &mut tree,
        &mut store,
        root,
        InputEvent::PointerUp {
            id: PointerId::Mouse,
            point: pt,
            button: PointerButton::Primary,
        },
        Default::default(),
    );
    assert_eq!(tree.focused(), Some(single_input));
    assert!(tree.is_text_editing(single_input));
    assert!(tree.pointer_capture(PointerId::Mouse).is_none());
    tree.set_input_modifiers(Modifiers::default());

    // 3. Typing "-10" into a single-value DragNumber commits absolute -10 (NOT relative -10).
    let _ = store.publish_frame(&mut tree, []).unwrap();
    runtime.dispatch(
        &mut tree,
        &mut store,
        root,
        InputEvent::TextCommit("-10".into()),
        Default::default(),
    );
    runtime.dispatch(
        &mut tree,
        &mut store,
        root,
        InputEvent::KeyDown {
            stroke: KeyStroke::logical(KeyCode::Enter, Modifiers::default()),
            repeat: false,
        },
        Default::default(),
    );
    let _ = store.publish_frame(&mut tree, []).unwrap();
    runtime.flush(&mut tree, &mut store, &mut mount).unwrap();
    let single_id = runtime
        .control(tree.find_by_key(root, "single").unwrap())
        .unwrap();
    assert_eq!(
        runtime.state(single_id).unwrap().accepted_value().as_f64(),
        Some(-10.0)
    );

    // 4. Typing "+=5" into relative host-backed DragNumber emits RelativeDelta(5.0).
    let rel_input = tree.find_by_key(root, "rel_input").unwrap();
    let _ = tree.set_focus_in(root, rel_input);
    tree.set_text_editing(rel_input, true);
    runtime.dispatch(
        &mut tree,
        &mut store,
        root,
        InputEvent::KeyDown {
            stroke: KeyStroke::logical(
                KeyCode::Character("a".into()),
                Modifiers {
                    ctrl: !cfg!(target_os = "macos"),
                    meta: cfg!(target_os = "macos"),
                    ..Default::default()
                },
            ),
            repeat: false,
        },
        Default::default(),
    );
    runtime.dispatch(
        &mut tree,
        &mut store,
        root,
        InputEvent::TextCommit("+=5".into()),
        Default::default(),
    );
    runtime.dispatch(
        &mut tree,
        &mut store,
        root,
        InputEvent::KeyDown {
            stroke: KeyStroke::logical(KeyCode::Enter, Modifiers::default()),
            repeat: false,
        },
        Default::default(),
    );
    let actions: Vec<_> = store
        .publish_frame(&mut tree, [])
        .unwrap()
        .into_actions()
        .collect();
    assert!(
        actions.iter().any(|action| matches!(
            action,
            UiAction::SetPath {
                mode: EditMode::RelativeDelta(delta),
                ..
            } if (*delta - 5.0).abs() < 1e-6
        )),
        "expected RelativeDelta(5.0), got {actions:?}"
    );
    let _ = runtime.state(single_id);

    // 5. Typing "+10" into a Mixed (`null`) relative DragNumber emits RelativeDelta(10.0).
    let mixed_input = tree.find_by_key(root, "mixed_input").unwrap();
    let _ = tree.set_focus_in(root, mixed_input);
    tree.set_text_editing(mixed_input, true);
    runtime.dispatch(
        &mut tree,
        &mut store,
        root,
        InputEvent::TextCommit("+10".into()),
        Default::default(),
    );
    runtime.dispatch(
        &mut tree,
        &mut store,
        root,
        InputEvent::KeyDown {
            stroke: KeyStroke::logical(KeyCode::Enter, Modifiers::default()),
            repeat: false,
        },
        Default::default(),
    );
    let actions: Vec<_> = store
        .publish_frame(&mut tree, [])
        .unwrap()
        .into_actions()
        .collect();
    assert!(
        actions.iter().any(|action| matches!(
            action,
            UiAction::SetPath {
                mode: EditMode::RelativeDelta(delta),
                ..
            } if (*delta - 10.0).abs() < 1e-6
        )),
        "expected RelativeDelta(10.0) on Mixed relative DragNumber, got {actions:?}"
    );
}

#[test]
fn tree_view_visible_span_external_transfer_drop_and_spring_load_expand() {
    const ASSET_KIND: DragKindId = DragKindId(91);
    let source = r#"
@fret(1)
action on_drop(Object) = "tree.drop"
template Main {
    col { width: 320px; height: 240px;
        box &drag_chip { key: "drag_chip"; width: 100px; height: 28px; }
        tree_view &tv {
            key: "tv"
            width: 300px
            height: 72px
            row-height: 24px
            on drop(payload) => emit on_drop(payload)
            scroll_view {
                key: "scroll"
                width: 300px
                height: 72px
                host_slot @part(content) {
                    key: "content"
                    width: 100%
                    flex-direction: "column"
                }
            }
        }
    }
}
"#;
    let row_source = r#"
@fret(1)
template Row {
    state row_key: RowKey = ""
    state label: String = ""
    box @part(item) {
        width: 100%
        height: 24px
        text { value: label }
    }
}
"#;
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mut runtime = BaseRuntime::default();
    let mut text = TextLayoutCache::new();
    let mut mount = runtime
        .mount(
            &mut tree,
            &mut store,
            parse_blueprint(source).unwrap(),
            "Main",
            MountOptions::default(),
        )
        .unwrap();
    let root = mount.root();
    let tv_node = tree.find_by_key(root, "tv").unwrap();
    let tv_id = runtime.control(tv_node).unwrap();

    let row_module = parse_blueprint(row_source)
        .unwrap()
        .compile(CONTROL_TAGS)
        .unwrap();
    let skin = TreeViewSkin::new(row_module, "Row", 5).with_external_drop_kind(ASSET_KIND);
    runtime
        .set_tree_view_skin(&mut tree, &mut store, &mount, tv_id, skin)
        .unwrap();

    let mut rows = vec![TreeRow::new("folder", "Folder")];
    rows.push(TreeRow {
        key: "child".into(),
        label: "Hidden Child".into(),
        parent: Some("folder".into()),
        expanded: false,
        disabled: false,
    });
    for i in 0..10 {
        rows.push(TreeRow::new(format!("item-{i}"), format!("Item {i}")));
    }
    runtime
        .set_tree_view_rows(&mut tree, &mut store, tv_id, rows)
        .unwrap();
    layout(&mut tree, &mut text);
    runtime.sync_layout(&mut tree);
    runtime.flush(&mut tree, &mut store, &mut mount).unwrap();
    layout(&mut tree, &mut text);
    runtime.sync_layout(&mut tree);

    // 1. visible_keys_in_span includes offscreen unmounted virtual rows.
    let view = runtime.tree_view(tv_id).unwrap();
    assert!(
        view.row_node("item-9").is_none(),
        "item-9 must be offscreen"
    );
    let spanned: Vec<&str> = view
        .visible_keys_in_span(0.0, 260.0)
        .into_iter()
        .map(|k| k.as_str())
        .collect();
    assert!(spanned.contains(&"folder"));
    assert!(spanned.contains(&"item-9"));

    // 2. External TransferDrag hovering collapsed folder for 500ms triggers SpringLoad auto-expand.
    let chip = tree.find_by_key(root, "drag_chip").unwrap();
    let mut payload = DragPayload::new(ASSET_KIND, 777);
    payload.text = Some("textures/albedo.png".into());
    tree.set_drag_source(chip, Some(payload));

    let folder_node = runtime
        .tree_view(tv_id)
        .unwrap()
        .row_node("folder")
        .unwrap();
    let chip_pt = center(&tree, chip);
    let folder_pt = center(&tree, folder_node);

    assert!(
        runtime
            .tree_view(tv_id)
            .unwrap()
            .row_info("child")
            .is_none(),
        "folder starts collapsed"
    );
    runtime.dispatch(
        &mut tree,
        &mut store,
        root,
        InputEvent::PointerDown {
            id: PointerId::Mouse,
            point: chip_pt,
            button: PointerButton::Primary,
        },
        Default::default(),
    );
    runtime.dispatch(
        &mut tree,
        &mut store,
        root,
        InputEvent::PointerMove {
            id: PointerId::Mouse,
            point: folder_pt,
            delta: [folder_pt[0] - chip_pt[0], folder_pt[1] - chip_pt[1]],
        },
        Default::default(),
    );
    assert_eq!(tree.drag_over(), Some((folder_node, DropZone::Inside)));

    // Dwell 499ms -> still collapsed.
    let _ = tree.tick_animations(0.499);
    runtime.advance(&mut tree, &mut store, 1, Duration::from_millis(499));
    assert!(
        runtime
            .tree_view(tv_id)
            .unwrap()
            .row_info("child")
            .is_none()
    );

    // Dwell +2ms (501ms total) -> SpringLoad expands the folder automatically!
    let _ = tree.tick_animations(0.002);
    runtime.advance(&mut tree, &mut store, 2, Duration::from_millis(2));
    assert!(
        runtime
            .tree_view(tv_id)
            .unwrap()
            .row_info("child")
            .is_some(),
        "external drag 500ms SpringLoad must expand collapsed folder"
    );

    // 3. Releasing external drag emits `drop` action with `external: true`.
    runtime.dispatch(
        &mut tree,
        &mut store,
        root,
        InputEvent::PointerUp {
            id: PointerId::Mouse,
            point: folder_pt,
            button: PointerButton::Primary,
        },
        Default::default(),
    );
    let actions: Vec<_> = store
        .publish_frame(&mut tree, [])
        .unwrap()
        .into_actions()
        .collect();
    assert!(
        actions.iter().any(|action| matches!(
            action,
            UiAction::Trigger {
                action: id,
                payload: Some(UiValue::Object(fields)),
                source_kind: ChangeSource::Mouse,
                ..
            } if store.action_interner().resolve(*id) == Some("tree.drop")
                && fields.get("external") == Some(&UiValue::Bool(true))
                && fields.get("target") == Some(&UiValue::from("folder"))
                && fields.get("zone") == Some(&UiValue::from("inside"))
                && fields.get("text") == Some(&UiValue::from("textures/albedo.png"))
        )),
        "expected external tree drop trigger, got {actions:?}"
    );
}
