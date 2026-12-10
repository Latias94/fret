use fret_core::layout::{LayoutPass, ViewportMetrics};
use fret_core::{NodeId, UiTree};
use fret_data::{
    DataStore, parse_blueprint,
    patch::{MountedBlueprint, mount_blueprint},
};
use fret_render::Rect;

fn mount(source: &str) -> (UiTree, DataStore, MountedBlueprint) {
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mounted = mount_blueprint(
        &mut tree,
        &mut store,
        parse_blueprint(source).unwrap(),
        "Main",
        None,
    )
    .unwrap();
    (tree, store, mounted)
}

fn bounds(tree: &UiTree, mount: &MountedBlueprint, name: &str) -> Rect {
    tree.bounds(mount.named_node(name).unwrap()).unwrap()
}

#[test]
fn authored_grid_supports_placement_and_implicit_tracks() {
    let (mut tree, _store, mounted) = mount(
        r#"@fret(1)
export component Main() {
    grid(w: 150px, h: 75px, cols: [30px, 40px, 50px], rows: [15px, 20px]) {
        frame &span(grid_col: 2, col_span: 2, grid_row: 2, h: 10px, self_align_x: .stretch)
        frame &range(grid_col: 1, grid_row: 1, row_span: 2, w: 10px, self_align_y: .stretch)
        frame &implicit(grid_col: 4, grid_row: 3, w: 10px, h: 8px)
        frame &automatic(col_span: 2, h: 5px)
    }
}
"#,
    );
    tree.layout(LayoutPass::new(ViewportMetrics::new([300.0, 120.0])));
    assert_eq!(
        bounds(&tree, &mounted, "span"),
        Rect::new(30.0, 15.0, 90.0, 10.0)
    );
    assert_eq!(
        bounds(&tree, &mounted, "range"),
        Rect::new(0.0, 0.0, 10.0, 35.0)
    );
    assert_eq!(
        bounds(&tree, &mounted, "implicit"),
        Rect::new(120.0, 35.0, 10.0, 8.0)
    );
    assert_eq!(bounds(&tree, &mounted, "automatic").y, 0.0);
}

#[test]
fn retained_auto_fit_collapses_empty_tracks_while_auto_fill_keeps_them() {
    use fret_core::layout::{
        Display, GridMax, GridMin, GridTrack, Length, RepetitionCount, TrackSize,
    };

    let (mut tree, _store, mounted) = mount(
        r#"@fret(1)
export component Main() {
    grid &tiles(w: 100px, align_x: .stretch) { frame &tile(h: 10px) }
}
"#,
    );
    let grid = mounted.named_node("tiles").unwrap();
    for (count, expected) in [
        (RepetitionCount::AutoFit, 100.0),
        (RepetitionCount::AutoFill, 25.0),
    ] {
        tree.node_mut(grid)
            .unwrap()
            .edit_style(|style| {
                style.topology = None;
                style.display = Display::Grid;
                style.width = Length::Px(100.0);
                style.grid_template_columns = vec![GridTrack::Repeat {
                    count,
                    tracks: vec![TrackSize {
                        min: GridMin::Length(Length::Px(25.0)),
                        max: GridMax::Fraction(1.0),
                    }],
                    line_names: Vec::new(),
                }];
            })
            .unwrap();
        tree.layout(LayoutPass::new(ViewportMetrics::new([200.0, 100.0])));
        assert_eq!(bounds(&tree, &mounted, "tile").width, expected);
    }
}

#[test]
fn composite_lengths_use_the_parent_basis_and_live_viewport_units() {
    let (mut tree, _store, mounted) = mount(
        r#"@fret(1)
export component Main() {
    stack(w: 200px, h: 120px) {
        row(w: 200px) {
            frame &basis(w: clamp(30px, 25% + 1rem, 75px), h: 10px)
            frame &ratio(w: 64px, aspect_ratio: 16.0 / 9.0)
        }
        frame &insets(w: 100% - 4vw - 2vmin, h: 100% - 4vh, offset_x: 2vw + 1vmin, offset_y: 2vh)
    }
}
"#,
    );
    let mut metrics = ViewportMetrics::new([400.0, 200.0]);
    tree.layout(LayoutPass::new(metrics));
    assert_eq!(bounds(&tree, &mounted, "basis").width, 66.0);
    assert_eq!(bounds(&tree, &mounted, "ratio").height, 36.0);
    assert_eq!(
        bounds(&tree, &mounted, "insets"),
        Rect::new(10.0, 4.0, 180.0, 112.0)
    );

    metrics.root_font_size = 40.0;
    metrics.size = [300.0, 100.0];
    tree.layout(LayoutPass::new(metrics));
    assert_eq!(bounds(&tree, &mounted, "basis").width, 75.0);
    assert_eq!(
        bounds(&tree, &mounted, "insets"),
        Rect::new(7.0, 2.0, 186.0, 116.0)
    );
}

#[test]
fn retained_reveal_preserves_the_unrevealed_content_extent() {
    let (mut tree, _store, mounted) = mount(
        r#"@fret(1)
export component Main() {
    col(w: 200px, h: 200px) {
        col &panel(w: 80px, h: 50px, pad: 2px) {
            frame &content(w: 76px, h: 46px)
        }
        frame &sibling(w: 70px, h: 25px)
    }
}
"#,
    );
    let panel = mounted.named_node("panel").unwrap();
    tree.node_mut(panel)
        .unwrap()
        .edit_style(|style| {
            style.reveal_width = Some(0.5);
            style.reveal_height = Some(0.5);
        })
        .unwrap();
    let pass = || LayoutPass::new(ViewportMetrics::new([200.0, 200.0]));
    tree.layout(pass());
    assert_eq!(tree.layout_metrics(panel), [40.0, 25.0, 76.0, 46.0]);
    assert_eq!(
        bounds(&tree, &mounted, "content"),
        Rect::new(2.0, 2.0, 76.0, 46.0)
    );
    assert_eq!(bounds(&tree, &mounted, "sibling").y, 25.0);
    assert!(!tree.needs_layout(&pass()));
}

#[test]
fn retained_intrinsic_measurement_and_viewport_target_scale_reach_layout() {
    use fret_core::{
        NodeKind,
        layout::{AvailableSpace, Length, ScrollMode, Size},
    };
    use fret_render::{TextureFit, UvRect};

    let (mut tree, _store, mounted) = mount(
        r#"@fret(1)
export component Main() {
    scroll_view &scroller(w: 200px, h: 80px) {
        render_slot &min(h: 12px)
        render_slot &max(h: 12px)
        render_slot &view(w: 100px, h: 50px)
    }
}
"#,
    );
    let [scroller, min, max, viewport] =
        ["scroller", "min", "max", "view"].map(|name| mounted.named_node(name).unwrap());
    for (node, width) in [(min, Length::MinContent), (max, Length::MaxContent)] {
        tree.node_mut(node)
            .unwrap()
            .edit_style(|style| {
                style.w = None;
                style.width = width;
            })
            .unwrap();
    }
    tree.node_mut(scroller)
        .unwrap()
        .edit_style(|style| style.scroll_mode = ScrollMode::Reserve)
        .unwrap();
    let mut view = tree.node_mut(viewport).unwrap();
    view.set_kind(NodeKind::Viewport {
        texture: None,
        uv: UvRect::FULL,
        interactive: false,
        fit: TextureFit::Fill,
    })
    .unwrap();
    assert!(view.set_viewport_stretch_shrink(2.0).unwrap());
    tree.layout(
        LayoutPass::new(ViewportMetrics::new([200.0, 100.0])).with_measure(
            &mut |_, _, _, _, available| Size {
                width: if available.width == AvailableSpace::MinContent {
                    20.0
                } else {
                    60.0
                },
                height: 12.0,
            },
        ),
    );
    assert_eq!(tree.bounds(min).unwrap().width, 20.0);
    assert_eq!(tree.bounds(max).unwrap().width, 60.0);
    assert_eq!(tree.scroll_viewport_rect(scroller).unwrap().width, 188.0);
    assert_eq!(tree.viewport_target_size(viewport), Some([50.0, 25.0]));
}

#[test]
fn inline_container_matches_cold_layout_after_resize_in_both_directions() {
    use fret_core::{paint::PaintCache, text::TextLayoutCache};
    use fret_data::frame::{SurfaceFrame, SurfaceFrameInput};
    use fret_render::DrawList;

    const SOURCE: &str = r#"@fret(1)
export component Main() {
    col(w: 100vw) @container(axis: .inline) {
        text &label("This caption reflows as the container changes width without changing its measurement axis.", w: 100%, h: HEIGHT) {
            QUERY
        }
    }
}
"#;
    let fixture = |height: &str, query| {
        let mut text = TextLayoutCache::new();
        assert_eq!(
            text.register_font_bytes(include_bytes!(
                "../../../../registries/fret-ui-app/fonts/InterVariable.ttf"
            )),
            1
        );
        (
            mount(&SOURCE.replace("HEIGHT", height).replace("QUERY", query)),
            text,
        )
    };
    type Fixture = ((UiTree, DataStore, MountedBlueprint), TextLayoutCache);
    let step = |((tree, store, mounted), text): &mut Fixture, width| {
        let root = mounted.root();
        let label = mounted.named_node("label").unwrap();
        let viewport = ViewportMetrics::new([width, 360.0]);
        let mut paint_cache = PaintCache::default();
        let mut draw_list = DrawList::default();
        SurfaceFrame {
            tree,
            store,
            text,
            paint_cache: &mut paint_cache,
            draw_list: &mut draw_list,
        }
        .step(
            SurfaceFrameInput::new(root, viewport, 1.0, 0.0),
            [&mut *mounted],
            |_| {},
        )
        .unwrap();
        let bounds = tree.bounds(label).unwrap();
        assert_eq!([bounds.width, bounds.height], [width, width]);
        let lines = text.semantic_lines(tree, label).collect::<Vec<_>>();
        let content = tree.text_content(label).unwrap().as_str().to_owned();
        assert_eq!(mounted.flush(tree, store).unwrap().bindings_patched, 0);
        tree.layout(LayoutPass::new(viewport).with_text(text, 1.0));
        assert_eq!(tree.bounds(label), Some(bounds));
        assert_eq!(text.semantic_lines(tree, label).collect::<Vec<_>>(), lines);
        (bounds, content, lines)
    };
    let cold_narrow = step(&mut fixture("128px", ""), 128.0);
    let cold_wide = step(&mut fixture("256px", ""), 256.0);
    assert!(cold_narrow.2.len() > cold_wide.2.len() && cold_wide.2.len() > 1);
    for (first, second) in [(128.0, 256.0), (256.0, 128.0)] {
        let mut live = fixture("128px", "when container.w >= 192px { h: 256px }");
        for width in [first, second, first] {
            let expected = if width == 128.0 {
                &cold_narrow
            } else {
                &cold_wide
            };
            assert_eq!(&step(&mut live, width), expected);
        }
    }
}

#[test]
fn container_correction_matches_cold_layout_across_scroll_gutters_and_dpi() {
    use std::ops::Range;

    use fret_core::{
        layout::{Overflow, RootSizing, ScrollMode},
        paint::PaintCache,
        text::{LineHeight, TextLayoutCache, TextStyle},
    };
    use fret_data::frame::{SurfaceFrame, SurfaceFrameInput};
    use fret_render::DrawList;

    const SOURCE: &str = r#"@fret(1)
export component Main() {
    col &panel(w: 100vw) @container(axis: .inline) {
        scroll_view &scroller(w: 100%, h: HEIGHT) {
            QUERY
            text &caption("A caption wraps across the scroll viewport.", w: 100%, h: 60px)
        }
    }
}
"#;
    const WIDTHS: [f32; 7] = [108.5, 118.5, 119.5, 119.75, 122.25, 123.5, 144.5];

    #[derive(Debug, PartialEq)]
    struct LayoutSample {
        panel: Rect,
        scroller: Rect,
        viewport: Rect,
        scroll_limit: [f32; 2],
        caption: Rect,
        lines: Vec<(Range<usize>, Rect)>,
    }

    let text_cache = || {
        let mut text = TextLayoutCache::new();
        text.font_collection_mut().clear();
        assert_eq!(
            text.register_font_bytes(include_bytes!(
                "../../../../registries/fret-ui-app/fonts/InterVariable.ttf"
            )),
            1
        );
        text
    };
    let sample = |tree: &UiTree, text: &mut TextLayoutCache, mount: &MountedBlueprint| {
        let scroller = mount.named_node("scroller").unwrap();
        let caption = mount.named_node("caption").unwrap();
        LayoutSample {
            panel: bounds(tree, mount, "panel"),
            scroller: tree.bounds(scroller).unwrap(),
            viewport: tree.scroll_viewport_rect(scroller).unwrap(),
            scroll_limit: tree.scroll_limit(scroller),
            caption: tree.bounds(caption).unwrap(),
            lines: text.semantic_lines(tree, caption).collect(),
        }
    };
    let gutter_policy = |tree: &mut UiTree, scroller: NodeId, caption: NodeId, mode| {
        tree.node_mut(scroller)
            .unwrap()
            .edit_style(|style| {
                style.overflow_y = Overflow::Auto;
                style.scroll_mode = mode;
            })
            .unwrap();
        tree.node_mut(caption)
            .unwrap()
            .set_text_style(Some(TextStyle::default().with(|style| {
                style.font_size = fret_core::layout::Length::Px(14.0);
                style.line_height = LineHeight::Absolute(14.0);
            })))
            .unwrap();
    };

    for gutter in [ScrollMode::Auto, ScrollMode::Reserve] {
        for scale in [1.0, 1.25, 1.5] {
            let input = |root, width| {
                SurfaceFrameInput::new(root, ViewportMetrics::new([width, 180.0]), scale, 0.0)
            };
            let cold = WIDTHS.map(|width| {
                let height = if width < 121.0 { "58px" } else { "62px" };
                let source = SOURCE.replace("HEIGHT", height).replace("QUERY", "");
                let (mut tree, _store, mounted) = mount(&source);
                gutter_policy(
                    &mut tree,
                    mounted.named_node("scroller").unwrap(),
                    mounted.named_node("caption").unwrap(),
                    gutter,
                );
                let mut text = text_cache();
                input(mounted.root(), width).layout(&mut tree, &mut text);
                sample(&tree, &mut text, &mounted)
            });
            let overflowing = &cold[3];
            let fitting = &cold[4];
            assert!(overflowing.scroll_limit[1] > 0.0, "{gutter:?} at {scale}x");
            assert_eq!(fitting.scroll_limit[1], 0.0, "{gutter:?} at {scale}x");
            assert!(overflowing.viewport.width < overflowing.scroller.width);
            assert_eq!(
                fitting.viewport.width < fitting.scroller.width,
                gutter == ScrollMode::Reserve
            );
            let (narrow, wide) = (cold.first().unwrap(), cold.last().unwrap());
            assert!(narrow.lines.len() > wide.lines.len() && wide.lines.len() > 1);

            let source = SOURCE
                .replace("HEIGHT", "58px")
                .replace("QUERY", "when container.w >= 121px { h: 62px }");
            let (mut tree, mut store, mut mounted) = mount(&source);
            let scroller = mounted.named_node("scroller").unwrap();
            let caption = mounted.named_node("caption").unwrap();
            let mut text = text_cache();
            let mut paint_cache = PaintCache::new();
            let mut draw_list = DrawList::new();
            let root = mounted.root();
            for index in (0..WIDTHS.len()).chain((0..WIDTHS.len() - 1).rev()) {
                let width = WIDTHS[index];
                let input = input(root, width);
                SurfaceFrame {
                    tree: &mut tree,
                    store: &mut store,
                    text: &mut text,
                    paint_cache: &mut paint_cache,
                    draw_list: &mut draw_list,
                }
                .step(input, [&mut mounted], |tree| {
                    gutter_policy(tree, scroller, caption, gutter)
                })
                .unwrap();
                assert_eq!(
                    sample(&tree, &mut text, &mounted),
                    cold[index],
                    "{gutter:?} at {scale}x, {width}px"
                );
                assert!(
                    !tree.needs_layout(
                        &LayoutPass::new(input.viewport)
                            .for_root(root, RootSizing::Surface)
                            .for_surface(input.render_surface())
                            .with_text(&mut text, scale)
                    )
                );
            }
        }
    }
}
