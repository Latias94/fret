use std::sync::Arc;

use fret_core::{NodeKind, NodeStyle, UiTree, layout::ViewportMetrics, text::TextLayoutCache};
use fret_data::{
    DataStore, UiValue,
    expr::CompiledExpr,
    frame::{SurfaceFrame, SurfaceFrameInput},
    parse_blueprint,
    patch::mount_blueprint,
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
    let mut mounted = mount_blueprint(&mut tree, &mut store, blueprint, "Main", None).unwrap();
    let root = mounted.root();
    let temporary = mounted.host_slot("temporary").unwrap();
    let persistent = mounted.host_slot("persistent").unwrap();
    let mut widgets = Widgets::default();
    let mut text = TextLayoutCache::new();
    let mut list = DrawList::new();
    let widget = widgets
        .spawn(
            &mut tree,
            Some(temporary),
            Primitive::Text("ephemeral".into()),
            NodeStyle::default(),
        )
        .unwrap();
    let box_node = tree
        .spawn_child(persistent, NodeKind::Box, NodeStyle::default())
        .unwrap();
    assert!(tree.apply_property(box_node, "width", &UiValue::from(20_i32)));
    assert!(tree.apply_property(box_node, "height", &UiValue::from(20_i32)));
    store.replace_bindings(
        &tree,
        box_node,
        [(
            "background".into(),
            Arc::new(CompiledExpr::Direct(fill.id())),
            None,
        )],
    );
    let input = SurfaceFrameInput::new(root, ViewportMetrics::new((120.0, 100.0)), 1.0, 0.0);
    let mut step = || {
        let frame = SurfaceFrame {
            tree: &mut tree,
            store: &mut store,
            text: &mut text,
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
