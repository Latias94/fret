use std::{fmt::Write as _, sync::Arc};

use fret_bench::{Report, measure, print_reports, sample, wanted};
use fret_core::{
    InputEvent, NodeId, NodeKind, NodeStyle, PointerId, UiTree,
    layout::{
        AvailableSpace, Display, FlexDirection, Length, Size, ViewportMetrics, fr, layout_tree,
    },
    paint::extract_draw_list,
    text::{Blob, GenericFamily, TextLayoutCache, TextStyle},
};
use fret_data::{
    DataStore, UiValue,
    expr::CompiledExpr,
    parse_blueprint,
    patch::{mount_blueprint, patch_blueprint},
};
use fret_render::{Color, DrawList};

#[path = "../fret/gpu.rs"]
mod gpu;
#[path = "../fret/virtual_scroll.rs"]
mod virtual_scroll;

fn main() {
    let mut reports = Vec::new();
    gpu::run(&mut reports);
    for (id, run) in [
        ("B3", selection as fn() -> Report),
        ("B4", virtual_scroll::run),
        ("B5", resize),
        ("B6", diamonds),
        ("B7", reload),
    ] {
        if wanted(id) {
            reports.push(run());
        }
    }
    print_reports("Fret", &reports);
}

fn spawn_child(tree: &mut UiTree, parent: NodeId, kind: NodeKind, style: NodeStyle) -> NodeId {
    let node = tree.spawn(kind, style);
    tree.append_child(parent, node)
        .expect("valid benchmark parent");
    node
}

fn text_cache() -> TextLayoutCache {
    let mut cache = TextLayoutCache::new();
    let fonts = cache.font_collection_mut();
    let families = fonts.register_fonts(Blob::new(Arc::new(font_test_data::AHEM)), None);
    fonts.set_generic_families(
        GenericFamily::SansSerif,
        families.into_iter().map(|(id, _)| id),
    );
    cache
}

fn layout_with_text(tree: &mut UiTree, text: &mut TextLayoutCache, viewport: (f32, f32)) {
    layout_tree(
        tree,
        ViewportMetrics::new(viewport),
        |id, kind, style, known, available| {
            let Some(content) = kind.text_content() else {
                return Size::ZERO;
            };
            let probe = known
                .width
                .map_or(available.width, AvailableSpace::Definite);
            let (width, height) = text.measure_intrinsic(id, content, style, probe, 1.0);
            Size { width, height }
        },
    );
}

fn selection() -> Report {
    const ROWS: usize = 10_000;
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let selected = store.key::<i64>("selected");
    let root = tree.spawn(
        NodeKind::Box,
        NodeStyle {
            flex_direction: FlexDirection::Column,
            ..NodeStyle::default()
        },
    );
    let rows: Vec<_> = (0..ROWS)
        .map(|index| {
            let node = spawn_child(&mut tree, root, NodeKind::Box, NodeStyle::default());
            let expr =
                CompiledExpr::compile_expr(&format!("selected == {index} ? 1 : 0.5"), |_| {
                    selected.id()
                })
                .expect("row selector expression");
            store.replace_bindings(node, [("opacity".into(), Arc::new(expr), None)]);
            node
        })
        .collect();
    let mut previous = 0;
    store.set_typed(selected, 0);
    assert_eq!(store.flush(&mut tree).bindings_evaluated, ROWS);
    tree.clear_dirty();

    sample(
        "B3",
        "Selection write and selector flush over 10,000 retained rows",
        |_| {
            let next = (previous + 1) % ROWS;
            let mut counts = (0, 0);
            let measurement = measure(|| {
                store.set_typed(selected, next as i64);
                let stats = store.flush(&mut tree);
                counts = (stats.bindings_evaluated, stats.bindings_patched);
                None
            });
            assert_eq!(counts, (2, 2));
            assert_eq!(tree.style(rows[previous]).unwrap().opacity, 0.5);
            assert_eq!(tree.style(rows[next]).unwrap().opacity, 1.0);
            tree.clear_dirty();
            previous = next;
            measurement
        },
    )
}

fn resize() -> Report {
    let mut tree = UiTree::new();
    let root = tree.spawn(
        NodeKind::Box,
        NodeStyle {
            width: Length::Vw(100.0),
            height: Length::Px(768.0),
            flex_direction: FlexDirection::Column,
            ..NodeStyle::default()
        },
    );
    let grid_style = |columns| NodeStyle {
        display: Display::Grid,
        grid_template_columns: vec![fr(1.0); columns],
        gap: Length::Px(2.0),
        ..NodeStyle::default()
    };
    let grid = spawn_child(&mut tree, root, NodeKind::Box, grid_style(5));
    for _ in 0..83 {
        let card = spawn_child(
            &mut tree,
            grid,
            NodeKind::Box,
            NodeStyle {
                flex_direction: FlexDirection::Column,
                ..NodeStyle::default()
            },
        );
        let labels = spawn_child(&mut tree, card, NodeKind::Box, grid_style(2));
        for _ in 0..4 {
            let label = spawn_child(
                &mut tree,
                labels,
                NodeKind::Text("AAAAA AAAAAA".into()),
                NodeStyle {
                    text_color: Color::WHITE,
                    ..NodeStyle::default()
                },
            );
            tree.set_text_style(
                label,
                TextStyle {
                    font_size: Length::Px(8.0),
                    wrap: true,
                    ..TextStyle::default()
                },
            )
            .expect("benchmark label style");
        }
    }
    let first_card = tree.children(grid)[0];
    let first_label = tree.children(tree.children(first_card)[0])[0];
    let mut text = text_cache();
    let mut list = DrawList::new();
    sample(
        "B5",
        "Taffy layout and draw extraction with Parley text wraps across 500 nested Flex/Grid nodes",
        |frame| {
            let (width, lines) = [(960.0, 2), (992.0, 1)][frame % 2];
            let measurement = measure(|| {
                layout_with_text(&mut tree, &mut text, (width, 768.0));
                extract_draw_list(&tree, root, &mut text, 1.0, &mut list);
                tree.clear_dirty();
                None
            });
            assert_eq!(tree.bounds(root).unwrap().width, width);
            assert_eq!(text.semantic_lines(&tree, first_label).count(), lines);
            measurement
        },
    )
}

fn diamonds() -> Report {
    const DIAMONDS: usize = 333;
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let input = store.key::<i64>("input");
    store.set_typed(input, 0);
    let mut computed = Vec::with_capacity(3 * DIAMONDS);
    let mut join = input.id();
    for index in 0..DIAMONDS {
        let upstream = join;
        let left = store.path(&format!("diamond.{index}.left"));
        let right = store.path(&format!("diamond.{index}.right"));
        join = store.path(&format!("diamond.{index}.join"));
        let (left_expr, right_expr) = if index == 0 {
            // Inputs with the same parity stop at the first fork.
            ("input % 2 + 1", "input % 2 + 3")
        } else {
            ("input + 1", "input + 3")
        };
        for (path, source) in [
            (left, left_expr),
            (right, right_expr),
            (join, "(left + right) / 2"),
        ] {
            let expr = CompiledExpr::compile_expr(source, |name| match name {
                "input" => upstream,
                "left" => left,
                "right" => right,
                _ => unreachable!("known diamond operand"),
            })
            .expect("diamond expression");
            computed.push((path, Some(expr)));
        }
    }
    store
        .replace_computed(computed)
        .expect("acyclic diamond graph");
    assert_eq!(store.flush(&mut tree).derived_evaluated, 3 * DIAMONDS);

    sample(
        "B6",
        "Writes alternate full propagation and first-fork equality cutoff in a 1,000-path diamond DAG",
        |frame| {
            let seed = [1, 3, 2, 4][frame % 4];
            let mut evaluated = 0;
            let measurement = measure(|| {
                store.set_typed(input, seed);
                evaluated = store.flush(&mut tree).derived_evaluated;
                None
            });
            assert_eq!(
                evaluated,
                if frame.is_multiple_of(2) {
                    3 * DIAMONDS
                } else {
                    2
                }
            );
            assert_eq!(
                store.get(join),
                Some(&UiValue::F64((seed % 2) as f64 + 2.0 * DIAMONDS as f64))
            );
            assert_eq!(store.revision(join), Some(frame as u64 / 2 + 2));
            measurement
        },
    )
}

fn reload_source(fill: &str) -> String {
    let mut source = format!(
        r#"state field "saved"
style ".changed" {{ background "{fill}"; }}
template Main {{
    scroll_view id=list width=960 height=768 flex-direction=column {{
"#
    );
    for index in 0..499 {
        let class = if index == 0 { " class=changed" } else { "" };
        writeln!(source, r#"text_input id="row{index}"{class} height=24 flex-shrink=0 bind:value="{{field}}" commit="enter""#)
            .expect("write reload source");
    }
    source.push_str("    }\n}\n");
    source
}

fn reload() -> Report {
    let sources = ["#304050", "#405060"].map(reload_source);
    let colors = [
        Color::from_srgb8(48, 64, 80, 255),
        Color::from_srgb8(64, 80, 96, 255),
    ];
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mut mount = mount_blueprint(
        &mut tree,
        &mut store,
        parse_blueprint(&sources[0]).expect("reload source"),
        "Main",
        None,
    )
    .expect("reload fixture mount");
    let root = mount.root();
    let scroller = tree.children(root)[0];
    let children = tree.children(scroller).to_vec();
    let editor = children[20];
    let field = store.find_path("field").expect("bound editor source");

    layout_with_text(&mut tree, &mut text_cache(), (960.0, 768.0));
    tree.dispatch_input(
        root,
        InputEvent::Wheel {
            id: PointerId::Mouse,
            x: 8.0,
            y: 8.0,
            delta: [0.0, 240.0],
        },
    );
    let scroll = tree.scroll_offset(scroller);
    assert_eq!(scroll, [0.0, 240.0]);
    tree.set_focus(Some(editor));
    tree.set_text_editing(editor, true);
    assert!(tree.set_text_selection_utf16(editor, [0, 5]));
    tree.dispatch_input(root, InputEvent::TextCommit("draft".into()));
    mount.take_delta();
    tree.clear_dirty();

    sample(
        "B7",
        "KDL parse and in-place blueprint patch of one color rule across 500 keyed authored nodes",
        |frame| {
            let revision = (frame + 1) % sources.len();
            let measurement = measure(|| {
                let blueprint = parse_blueprint(&sources[revision]).expect("edited reload source");
                patch_blueprint(&mut tree, &mut store, &mut mount, blueprint)
                    .expect("patch live fixture");
                None
            });
            let delta = mount.take_delta();
            assert!(delta.spawned.is_empty() && delta.removed.is_empty());
            assert_eq!(delta.props_changed, [children[0]]);
            assert_eq!(
                tree.style(children[0]).unwrap().background,
                colors[revision]
            );
            assert_eq!(mount.root(), root);
            assert_eq!(tree.children(root), [scroller]);
            assert_eq!(tree.children(scroller), children);
            assert_eq!(tree.focused(), Some(editor));
            assert_eq!(tree.scroll_offset(scroller), scroll);
            let edit = tree.text_edit(editor).expect("live editor");
            assert!(edit.is_editing());
            assert_eq!(edit.draft(), "draft");
            assert_eq!(store.get(field).and_then(UiValue::as_str), Some("saved"));
            tree.clear_dirty();
            measurement
        },
    )
}
