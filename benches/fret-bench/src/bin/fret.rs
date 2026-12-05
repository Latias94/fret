use std::{fmt::Write as _, sync::Arc};

use fret_bench::{
    B5_WIDTHS, B6_DIAMONDS, B6_SEEDS, Measurement, Report, ResizeProbe, measure, print_reports,
    sample, wanted, warmup,
};
use fret_core::{
    InputEvent, NodeId, NodeKind, NodeStyle, PointerId, UiTree,
    layout::{
        Direction, Display, FlexDirection, GridTrack, LayoutPass, Length, Overflow, Size,
        ViewportMetrics,
    },
    paint::{PaintCache, extract_draw_list},
    text::{Blob, GenericFamily, TextLayoutCache, TextStyle},
};
use fret_data::{
    DataStore, UiValue,
    expr::CompiledExpr,
    parse_blueprint,
    patch::{MountOptions, patch_blueprint},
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
    tree.layout(LayoutPass::new(ViewportMetrics::new(viewport.into())).with_text(text, 1.0));
}

fn selection() -> Report {
    const ROWS: usize = 10_000;
    const VIEWPORT: (f32, f32) = (960.0, 768.0);
    const ROW_HEIGHT: usize = 20;
    let fill = Color::from_srgb8(34, 68, 102, 255);
    let highlight = Color::from_srgb8(68, 102, 153, 255);
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let selected = store.key::<i64>("selected");
    let fill_key = store.key::<Color>("fill");
    let highlight_key = store.key::<Color>("highlight");
    let _ = store.set_typed(fill_key, fill);
    let _ = store.set_typed(highlight_key, highlight);
    let root = tree.spawn(
        NodeKind::Box,
        NodeStyle::default().with(|style| {
            style.width = Length::Px(VIEWPORT.0);
            style.height = Length::Px(VIEWPORT.1);
            style.flex_direction = FlexDirection::Column;
            (style.overflow_x, style.overflow_y) = (Overflow::Scroll, Overflow::Scroll);
        }),
    );
    let rows: Vec<_> = (0..ROWS)
        .map(|index| {
            let node = spawn_child(
                &mut tree,
                root,
                NodeKind::Box,
                NodeStyle::default().with(|style| {
                    style.height = Length::Px(ROW_HEIGHT as f32);
                    style.flex_shrink = 0.0;
                }),
            );
            let expr = CompiledExpr::compile_expr(
                &format!("selected == {index} ? highlight : fill"),
                |path| match path {
                    "selected" => selected.id(),
                    "highlight" => highlight_key.id(),
                    "fill" => fill_key.id(),
                    _ => unreachable!("unknown benchmark path {path}"),
                },
            )
            .expect("row selector expression");
            store.replace_bindings(&tree, node, [("bg".into(), Arc::new(expr), None)]);
            node
        })
        .collect();
    let mut previous = 11;
    let _ = store.set_typed(selected, previous as i64);
    assert_eq!(store.flush(&mut tree).bindings_evaluated, ROWS);
    let mut text = TextLayoutCache::new();
    let mut paint_cache = PaintCache::new();
    let mut list = DrawList::new();
    let viewport = ViewportMetrics::new(VIEWPORT.into());
    let layout = |tree: &mut UiTree| tree.layout(LayoutPass::new(viewport));
    layout(&mut tree);
    extract_draw_list(&tree, root, &mut text, &mut paint_cache, 1.0, &mut list);
    tree.clear_dirty();

    let warmup = warmup();
    sample(
        "B3",
        "Two visible fill updates in a 960 × 768 clipped ScrollView with 10,000 fixed-height rows. CPU selector flush, layout and visible DrawList extraction",
        |frame| {
            let next = if previous == 11 { 12 } else { 11 };
            let mut counts = (0, 0);
            let measurement = measure(|| {
                let _ = store.set_typed(selected, next as i64);
                let stats = store.flush(&mut tree);
                counts = (stats.bindings_evaluated, stats.bindings_patched);
                layout(&mut tree);
                extract_draw_list(&tree, root, &mut text, &mut paint_cache, 1.0, &mut list);
                None
            });
            assert_eq!(counts, (2, 2));
            assert_eq!(tree.style(rows[previous]).unwrap().background, fill);
            assert_eq!(tree.style(rows[next]).unwrap().background, highlight);
            assert_eq!(
                list.commands().len(),
                (VIEWPORT.1 as usize).div_ceil(ROW_HEIGHT) + 2
            );
            if frame >= warmup {
                assert_eq!(
                    measurement.allocations, 0,
                    "sampled selection update allocated"
                );
            }
            tree.clear_dirty();
            previous = next;
            measurement
        },
    )
}

fn resize() -> Report {
    const LABEL: &str = "AAAAA AAAAAA";
    let text_style = TextStyle::default().with(|style| {
        style.font_size = Length::Px(8.0);
        style.wrap = true;
    });
    let mut tree = UiTree::new();
    let root = tree.spawn(
        NodeKind::Box,
        NodeStyle::default().with(|style| {
            style.width = Length::Vw(100.0);
            style.height = Length::Px(768.0);
            style.flex_direction = FlexDirection::Column;
        }),
    );
    let grid_style = |columns| {
        NodeStyle::default().with(|style| {
            style.display = Display::Grid;
            style.grid_template_columns = vec![GridTrack::fr(1.0); columns];
            style.gap = Length::Px(2.0);
        })
    };
    let grid = spawn_child(&mut tree, root, NodeKind::Box, grid_style(5));
    let mut text_nodes = Vec::with_capacity(332);
    for _ in 0..83 {
        let card = spawn_child(
            &mut tree,
            grid,
            NodeKind::Box,
            NodeStyle::default().with(|style| {
                style.flex_direction = FlexDirection::Column;
            }),
        );
        let labels = spawn_child(&mut tree, card, NodeKind::Box, grid_style(2));
        for _ in 0..4 {
            let label = spawn_child(
                &mut tree,
                labels,
                NodeKind::Text(LABEL.into()),
                NodeStyle::default().with(|style| {
                    style.text_color = Color::WHITE;
                }),
            );
            tree.node_mut(label)
                .and_then(|mut node| node.set_text_style(Some(text_style.clone())))
                .expect("benchmark label style");
            text_nodes.push(label);
        }
    }
    let first_label = text_nodes[0];
    let mut text = text_cache();
    let mut paint_cache = PaintCache::new();
    let mut list = DrawList::new();
    let mut report = sample(
        "B5",
        "Taffy layout and draw extraction with Parley text wraps across 500 nested Flex/Grid nodes",
        |frame| {
            let width = B5_WIDTHS[frame % 2] as f32;
            let lines = [2, 1][frame % 2];
            let measurement = measure(|| {
                layout_with_text(&mut tree, &mut text, (width, 768.0));
                extract_draw_list(&tree, root, &mut text, &mut paint_cache, 1.0, &mut list);
                tree.clear_dirty();
                None
            });
            assert_eq!(tree.bounds(root).unwrap().width, width);
            assert_eq!(text.semantic_lines(&tree, first_label).count(), lines);
            measurement
        },
    );
    // The probes run after sampling so cache inspection is outside the measured frame.
    let previous_width = tree.bounds(root).unwrap().width;
    let width = if previous_width == 960.0 {
        992.0
    } else {
        960.0
    };
    let metrics = ViewportMetrics::new([width, 768.0]);
    let style = text_style.resolve(Direction::Ltr, None, metrics.root_font_size);
    let tree_id = tree.id();
    report.resize_probes = Some(["changed width", "retained width"].map(|phase| {
        let mut probe = ResizeProbe {
            phase,
            glyph_cache_queries: text_nodes.len(),
            ..Default::default()
        };
        tree.layout(LayoutPass::new(metrics).with_measure(
            &mut |id, kind, style, known, available| {
                let Some(label) = kind.text_content() else {
                    return Size::ZERO;
                };
                if let (Some(width), Some(height)) = (known.width, known.height) {
                    return Size { width, height };
                }
                probe.leaf_measurements += 1;
                let (width, height) =
                    text.measure_intrinsic((tree_id, id), label, style, available.width, 1.0);
                Size {
                    width: known.width.unwrap_or(width),
                    height: known.height.unwrap_or(height),
                }
            },
        ));
        probe.glyph_cache_hits = text_nodes
            .iter()
            .filter(|&&id| {
                let width = tree.bounds(id).unwrap().width;
                text.glyphs((tree_id, id), LABEL, style, Some(width), 1.0)
                    .is_some()
            })
            .count();
        extract_draw_list(&tree, root, &mut text, &mut paint_cache, 1.0, &mut list);
        tree.clear_dirty();
        probe
    }));
    report
}

fn diamonds() -> Report {
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let input = store.key::<i64>("input");
    let _ = store.set_typed(input, 0);
    let mut computed = Vec::with_capacity(3 * B6_DIAMONDS);
    let mut join = input.id();
    for index in 0..B6_DIAMONDS {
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
    assert_eq!(store.flush(&mut tree).derived_evaluated, 3 * B6_DIAMONDS);
    // The seed changes but its parity stays even, so the first two results stay equal.
    assert!(store.set_typed(input, 2));
    assert_eq!(store.flush(&mut tree).derived_evaluated, 2);
    assert_eq!(store.revision(join), Some(1));

    sample(
        "B6",
        "Seed write and eager flush through the 1,000-path DAG with 999 derived evaluations per sample. First-fork equality cutoff checked before warmup",
        |frame| {
            let seed = i64::from(B6_SEEDS[frame % B6_SEEDS.len()]);
            let mut evaluated = 0;
            let measurement = measure(|| {
                let _ = store.set_typed(input, seed);
                evaluated = store.flush(&mut tree).derived_evaluated;
                None
            });
            assert_eq!(evaluated, 3 * B6_DIAMONDS);
            assert_eq!(
                store.get(join),
                Some(&UiValue::F64(seed as f64 + 2.0 * B6_DIAMONDS as f64))
            );
            assert_eq!(store.revision(join), Some(frame as u64 + 2));
            measurement
        },
    )
}

fn reload_source(fill: &str) -> String {
    let mut source = format!(
        r#"@fret(1)

state field: String = "saved"
style (.changed) {{ bg: {fill} }}
template Main {{
    scroll_view {{
        key: "list"
        width: 960px
        height: 768px
        flex-direction: "column"
"#
    );
    for index in 0..499 {
        let class = if index == 0 {
            "class: \"changed\"; "
        } else {
            ""
        };
        writeln!(
            source,
            r#"        text_input {{ key: "row{index}"; {class}height: 24px; flex-shrink: 0; value <=> field using enter }}"#
        )
        .expect("write reload source");
    }
    source.push_str("    }\n}\n");
    source
}

fn reload() -> Report {
    sample(
        "B7",
        "Parse and patch one color rule in place across 500 keyed authored nodes",
        reload_frame(),
    )
}

fn reload_frame() -> impl FnMut(usize) -> Measurement {
    let sources = ["#304050", "#405060"].map(reload_source);
    let colors = [
        Color::from_srgb8(48, 64, 80, 255),
        Color::from_srgb8(64, 80, 96, 255),
    ];
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mut mount = parse_blueprint(&sources[0])
        .expect("reload source")
        .compile(&[])
        .expect("compiled reload source")
        .mount(
            &mut tree,
            &mut store,
            "Main",
            MountOptions {
                track_changes: true,
                ..Default::default()
            },
        )
        .expect("reload fixture mount");
    let root = mount.root();
    let scroller = tree.children(root)[0];
    let children = tree.children(scroller).to_vec();
    let editor = children[20];
    let field = store
        .find_path(&mount.namespace().qualify("field"))
        .expect("bound editor source");

    layout_with_text(&mut tree, &mut text_cache(), (960.0, 768.0));
    let _ = tree.dispatch(
        root,
        InputEvent::Wheel {
            id: PointerId::Mouse,
            delta: [0.0, 240.0],
            modifiers: Default::default(),
            point: [8.0, 8.0],
        },
        Default::default(),
    );
    let scroll = tree.scroll_offset(scroller);
    assert_eq!(scroll, [0.0, 240.0]);
    tree.set_focus(Some(editor));
    tree.set_text_editing(editor, true);
    assert!(tree.set_text_selection_utf16(editor, [0, 5]));
    let _ = tree.dispatch(
        root,
        InputEvent::TextCommit("draft".into()),
        Default::default(),
    );
    mount.take_delta(&mut store);
    tree.clear_dirty();

    move |frame| {
        let revision = (frame + 1) % sources.len();
        let measurement = measure(|| {
            let blueprint = parse_blueprint(&sources[revision]).expect("edited reload source");
            patch_blueprint(&mut tree, &mut store, &mut mount, blueprint)
                .expect("patch live fixture");
            None
        });
        let delta = mount.take_delta(&mut store);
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
    }
}

#[cfg(test)]
mod tests {
    use super::reload_frame;

    #[test]
    fn b7_reload_preserves_mount_local_state() {
        let mut frame = reload_frame();
        frame(0);
        frame(1);
    }
}
