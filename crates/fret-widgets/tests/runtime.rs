use std::sync::Arc;

use fret_core::{
    NodeKind, NodeStyle, UiTree, layout::ViewportMetrics, paint::PaintCache, text::TextLayoutCache,
};
use fret_data::{
    DataStore, UiValue,
    expr::CompiledExpr,
    frame::{SurfaceFrame, SurfaceFrameInput},
    parse_blueprint,
    patch::MountOptions,
};
use fret_render::{Color, DrawCmd, DrawList};
use fret_widgets::{Primitive, UiSurfaceRuntime, Widgets};

#[test]
fn frame_updates_mounts_and_rust_bindings_prunes_widgets_and_reuses_clean_paint() {
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let show = store.key::<bool>("show");
    let fill = store.key::<Color>("fill");
    assert!(store.set_typed(show, true));
    assert!(store.set_typed(fill, Color::WHITE));
    let blueprint = parse_blueprint(
        r#"
        template Main {
            if "{show}" { host_slot id="temporary"; }
            host_slot id="persistent"
        }
    "#,
    )
    .unwrap();
    let mut mounted = blueprint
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
    let root = mounted.root();
    let temporary = mounted.host_slot("temporary").unwrap();
    let persistent = mounted.host_slot("persistent").unwrap();
    let mut widgets = Widgets::default();
    let mut text = TextLayoutCache::new();
    let mut paint_cache = PaintCache::new();
    let mut list = DrawList::new();
    let widget = widgets
        .spawn(
            &mut tree,
            Some(temporary),
            Primitive::Button {
                label: "ephemeral".into(),
                action: None,
            },
            NodeStyle::default(),
        )
        .unwrap();
    let box_node = tree
        .spawn_child(persistent, NodeKind::Box, NodeStyle::default())
        .unwrap();
    assert!(
        tree.node_mut(box_node)
            .is_ok_and(|mut node| node.apply_property("width", &UiValue::from(20_i32)))
    );
    assert!(
        tree.node_mut(box_node)
            .is_ok_and(|mut node| node.apply_property("height", &UiValue::from(20_i32)))
    );
    store.replace_bindings(
        &tree,
        box_node,
        [(
            "background".into(),
            Arc::new(CompiledExpr::Direct(fill.id())),
            None,
        )],
    );
    let input = SurfaceFrameInput::new(root, ViewportMetrics::new([120.0, 100.0]), 1.0, 0.0);
    let mut step = || {
        let frame = SurfaceFrame {
            tree: &mut tree,
            store: &mut store,
            text: &mut text,
            paint_cache: &mut paint_cache,
            draw_list: &mut list,
        };
        UiSurfaceRuntime {
            frame,
            widgets: &mut widgets,
        }
        .step(input, [&mut mounted])
        .unwrap()
    };
    assert!(step().repainted);
    assert!(!step().repainted);
    assert!(store.set_typed(show, false));
    assert!(store.set_typed(fill, Color::BLACK));
    let frame = SurfaceFrame {
        tree: &mut tree,
        store: &mut store,
        text: &mut text,
        paint_cache: &mut paint_cache,
        draw_list: &mut list,
    };
    assert!(
        UiSurfaceRuntime {
            frame,
            widgets: &mut widgets
        }
        .step(input, [&mut mounted])
        .unwrap()
        .repainted
    );
    assert!(tree.kind(widget).is_none());
    assert!(widgets.kind(widget).is_none());
    assert!(mounted.take_delta(&mut store).removed.contains(&temporary));
    assert!(
        list.commands().iter().any(
            |command| matches!(command, DrawCmd::SdfQuad { fill, .. } if *fill == Color::BLACK)
        )
    );
    assert!(!tree.has_dirty_visuals());
}

#[test]
fn frame_paints_the_sliders_post_layout_thumb_and_reuses_the_settled_draw_list() {
    use fret_core::layout::Length;
    use fret_widgets::Slider;

    let mut tree = UiTree::new();
    let mut widgets = Widgets::default();
    let mut store = DataStore::new();
    let mut text = TextLayoutCache::new();
    let mut paint_cache = PaintCache::new();
    let mut list = DrawList::new();
    let mut slider = Slider::new(0.75, 0.0, 1.0);
    slider.thumb_style.background = Color::WHITE;
    let root = widgets
        .spawn(
            &mut tree,
            None,
            Primitive::Slider(Box::new(slider)),
            NodeStyle::default().with(|style| {
                style.width = Length::Px(120.0);
                style.height = Length::Px(24.0);
            }),
        )
        .unwrap();
    let track = tree.children(root)[0];
    let thumb = tree.children(track)[0];
    let input = SurfaceFrameInput::new(root, ViewportMetrics::new([120.0, 24.0]), 1.0, 0.0);
    let mut paint = || {
        let frame = SurfaceFrame {
            tree: &mut tree,
            store: &mut store,
            text: &mut text,
            paint_cache: &mut paint_cache,
            draw_list: &mut list,
        };
        let report = UiSurfaceRuntime {
            frame,
            widgets: &mut widgets,
        }
        .step(input, [])
        .unwrap();
        (
            report.repainted,
            tree.bounds(thumb).unwrap(),
            list.commands().to_vec(),
        )
    };
    let (repainted, bounds, commands) = paint();
    assert!(repainted);
    assert!((bounds.x - 78.0).abs() < 0.001);
    assert!(commands.iter().any(|command| matches!(command, DrawCmd::SdfQuad { bounds: rect, fill, .. } if *rect == bounds && *fill == Color::WHITE)));
    let (repainted, again, _) = paint();
    assert!(!repainted);
    assert_eq!(again, bounds);
}

#[test]
fn widget_store_sync_never_projects_a_private_value_into_text_or_semantics() {
    use fret_core::{CommitPolicy, PseudoState, WriteBinding};
    use fret_data::PathPrivacy;

    let mut tree = UiTree::new();
    let mut widgets = Widgets::default();
    let mut store = DataStore::new();
    let path = store.path("profile.name");
    assert!(store.set(path, "Visible".into()));
    let node = widgets
        .spawn(
            &mut tree,
            None,
            Primitive::TextInput {
                value: "".into(),
                binding: Some(WriteBinding {
                    path,
                    commit: CommitPolicy::Change,
                }),
            },
            NodeStyle::default(),
        )
        .unwrap();
    widgets.sync_store(&mut tree, &store);
    assert_eq!(
        tree.semantic_node(node).unwrap().value.as_deref(),
        Some("Visible")
    );
    assert!(store.set_privacy(path, PathPrivacy::Secret));
    assert!(store.set(path, "Secret".into()));
    widgets.sync_store(&mut tree, &store);
    assert!(tree.pseudo_state(node).contains(PseudoState::INDETERMINATE));
    assert_ne!(
        tree.semantic_node(node).unwrap().value.as_deref(),
        Some("Secret")
    );
    assert!(matches!(tree.kind(node), Some(NodeKind::Text(text)) if text.is_empty()));
    assert_eq!(store.get(path).unwrap().as_str(), Some("Secret"));
    assert!(store.set_privacy(path, PathPrivacy::Public));
    widgets.sync_store(&mut tree, &store);
    assert_eq!(
        tree.semantic_node(node).unwrap().value.as_deref(),
        Some("Secret")
    );
}
