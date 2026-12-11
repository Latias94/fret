use crate::common::center;

use std::time::Duration;

use fret_base::{BaseRuntime, TreeRow, TreeViewSkin};
use fret_core::{
    ChangeSource, EditMode, InputEvent, KeyCode, KeyStroke, Modifiers, PointerButton, PointerId,
    UiAction, UiTree, UiValue,
    input::{DragKindId, DragPayload, DropZone},
    layout::{LayoutPass, ViewportMetrics},
    text::TextLayoutCache,
};
use fret_data::{DataStore, parse_blueprint, patch::MountOptions};

fn layout(tree: &mut UiTree, text: &mut TextLayoutCache) {
    tree.layout(LayoutPass::new(ViewportMetrics::new([480.0, 320.0])).with_text(text, 1.0));
}

#[test]
fn drag_number_ctrl_click_edits_directly_wrap_around_and_relative_operators() {
    let source = r#"
@fret(1)
state angle: Number = 350.0
state single: Number = 20.0
extern host_single: Number
extern host_mixed: Number?
export component Main() {
    col(w: 400px, h: 300px, gap: 8px) {
        drag_number &angle_ctrl(
            key: "angle",
            value <=> angle,
            min: 0.0,
            max: 360.0,
            step: 1.0,
            wrap_around: true,
        ) {
            row {
                row(key: "angle_handle", w: 120px, h: 32px, hit: .opaque) as export part handle
                text_input(key: "angle_input", w: 120px, h: 32px) as export part input
            }
        }
        drag_number &single_ctrl(key: "single", value <=> single, min: -100.0, max: 100.0, scrub_input: true) {
            row {
                row(key: "single_handle", w: 120px, h: 32px, hit: .opaque) as export part handle
                text_input(key: "single_input", w: 120px, h: 32px) as export part input
            }
        }
        drag_number &rel_ctrl(key: "rel", value <=> host_single, relative: true, min: -100.0, max: 100.0) {
            row {
                row(key: "rel_handle", w: 120px, h: 32px, hit: .opaque) as export part handle
                text_input(key: "rel_input", w: 120px, h: 32px) as export part input
            }
        }
        drag_number &mixed_ctrl(key: "mixed", value <=> host_mixed, relative: true) {
            row {
                row(key: "mixed_handle", w: 120px, h: 32px, hit: .opaque) as export part handle
                text_input(key: "mixed_input", w: 120px, h: 32px) as export part input
            }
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
    let select_all_modifier = tree.shortcut_platform().primary_modifiers();
    runtime.dispatch(
        &mut tree,
        &mut store,
        root,
        InputEvent::KeyDown {
            stroke: KeyStroke::logical(KeyCode::Character("a".into()), select_all_modifier),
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
action on_drop(external: Bool, kind: u64, handles: List<u64>, text: String?, target: String, zone: String) = "tree.drop"
component AssetTree() wraps headless::TreeView {
    event drop(external: Bool, kind: u64, handles: List<u64>, text: String?, target: String, zone: String)
    col(key: "tv", w: 300px, h: 72px, row_height: 24) {
        scroll_view(key: "scroll", w: 300px, h: 72px, axis: .y) {
            host_slot(key: "content", w: .fill, h: .fit) as part content
        }
    }
}
export component Main() {
    col(w: 320px, h: 240px) {
        row &drag_chip(key: "drag_chip", w: 100px, h: 28px)
        AssetTree {
            on drop(external: external, kind: kind, handles: handles, text: text, target: target, zone: zone) => {
                emit on_drop(external: external, kind: kind, handles: handles, text: text, target: target, zone: zone)
            }
        }
    }
}
export component Row() {
    state row_key: String = ""
    state label: String = ""
    row(w: 100%, h: 24px) as export part item {
        text(label)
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
    let skin = TreeViewSkin::new(mount.module().clone(), "Row", 5)
        .with_external_drop_kind(ASSET_KIND);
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
