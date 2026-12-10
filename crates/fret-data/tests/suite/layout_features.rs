use fret_core::layout::{LayoutPass, ViewportMetrics};
use fret_core::{NodeId, UiTree};
use fret_data::{
    DataStore,
    blueprint::parse_blueprint,
    patch::{CustomTagSpec, MountedBlueprint, mount_blueprint_with_tags},
};
use fret_render::Rect;

fn mount(source: &str) -> (UiTree, DataStore, MountedBlueprint) {
    mount_with_tags(source, &[])
}

fn mount_with_tags(source: &str, tags: &[CustomTagSpec]) -> (UiTree, DataStore, MountedBlueprint) {
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mounted = mount_blueprint_with_tags(
        &mut tree,
        &mut store,
        parse_blueprint(source).unwrap(),
        "Main",
        None,
        tags,
    )
    .unwrap();
    (tree, store, mounted)
}

fn keyed(tree: &UiTree, root: NodeId, key: &str) -> Rect {
    tree.bounds(tree.find_by_key(root, key).unwrap()).unwrap()
}

#[test]
fn authored_grid_supports_placement_and_implicit_tracks() {
    let (mut tree, _store, mounted) = mount(
        r#"
        @fret(1)

        template Main {
            box {
                display: "grid"
                width: 150px
                height: 75px
                grid-template-columns: "30px 40px 50px"
                grid-template-rows: "15px"
                grid-auto-rows: "20px 25px"
                grid-auto-columns: "10px"
                grid-auto-flow: "row dense"
                justify-items: "end"
                align-content: "start"
                box &span {
                    key: "span";
                    grid-column: "2 / span 2"
                    grid-row: 2
                    height: 10px
                }
                box &range {
                    key: "range";
                    grid-column: "1 / 2"
                    grid-row: "1 / 3"
                    justify-self: "start"
                    width: 10px
                }
                box &implicit {
                    key: "implicit";
                    grid-column: "4"
                    grid-row: "3"
                    width: 10px
                    height: 8px
                }
                box &auto_cell {
                    key: "auto";
                    grid-column: "span 2"
                    grid-row: "auto"
                    height: 5px
                }
            }
        }
        "#,
    );
    tree.layout(LayoutPass::new(ViewportMetrics::new([300.0, 120.0])));
    let root = mounted.root();
    assert_eq!(keyed(&tree, root, "span").y, 15.0);
    assert_eq!(keyed(&tree, root, "range"), Rect::new(0.0, 0.0, 10.0, 35.0));
    assert_eq!(keyed(&tree, root, "implicit").x, 120.0);
    assert_eq!(keyed(&tree, root, "implicit").y, 35.0);
    assert_eq!(keyed(&tree, root, "auto").y, 0.0);
}

#[test]
fn auto_fit_collapses_empty_tracks_while_auto_fill_keeps_them() {
    for (mode, expected) in [("auto-fit", 100.0), ("auto-fill", 25.0)] {
        let (mut tree, _store, mounted) = mount(&format!(
            r#"
@fret(1)

template Main {{
    box {{
        display: "grid"
        width: 100px
        grid-template-columns: "repeat({mode}, minmax(25px, 1fr))"
        box &tile {{
            key: "tile";
            height: 10px
        }}
    }}
}}
"#
        ));
        tree.layout(LayoutPass::new(ViewportMetrics::new([200.0, 100.0])));
        assert_eq!(keyed(&tree, mounted.root(), "tile").width, expected);
    }
}

#[test]
fn composite_lengths_use_the_parent_basis_and_live_viewport_units() {
    let (mut tree, _store, mounted) = mount(
        r#"
        @fret(1)

        template Main {
            box {
                width: 200px
                height: 120px
                box &basis {
                    key: "basis";
                    flex-basis: "clamp(30px, calc((25% + 1rem) * 2 / 2), 75px)"
                    flex-shrink: 0
                    height: 10px
                }
                box &ratio {
                    key: "ratio";
                    width: 64px
                    aspect-ratio: "16 / 9"
                    align-self: "start"
                }
                box &insets {
                    key: "insets";
                    position: "absolute"
                    inset-x: "calc(max(2px, 2vw) + 1vmin)"
                    inset-y: "min(2vh, 1vmax)"
                }
                box &bad {
                    key: "bad";
                    width: "max(10px, calc(1px / 0))"
                    height: 10px
                }
            }
        }
        "#,
    );
    let mut metrics = ViewportMetrics::new([400.0, 200.0]);
    tree.layout(LayoutPass::new(metrics));
    let root = mounted.root();
    let basis = keyed(&tree, root, "basis");
    assert_eq!(basis.width, 66.0);
    assert_eq!(keyed(&tree, root, "ratio").height, 36.0);
    assert_eq!(
        keyed(&tree, root, "insets"),
        Rect::new(10.0, 4.0, 180.0, 112.0)
    );
    assert_eq!(keyed(&tree, root, "bad").width, 0.0);
    metrics.root_font_size = 40.0;
    metrics.size = [300.0, 100.0];
    tree.layout(LayoutPass::new(metrics));
    assert_eq!(keyed(&tree, root, "basis").width, 75.0);
    assert_eq!(
        keyed(&tree, root, "insets"),
        Rect::new(7.0, 2.0, 186.0, 116.0)
    );
}

#[test]
fn self_metrics_are_local_and_react_once_per_independent_layout() {
    let (mut tree, mut store, mut mounted) = mount(
        r#"
        @fret(1)

        template Main {
            box &root {
                width: 200px
                height: 200px
                flex-direction: "column"
                box &cycle {
                    key: "cycle";
                    width: 50px
                    height: (requested ?? 100) - $(self.height)
                    flex-shrink: 0
                }
                box &panel {
                    key: "panel";
                    width: 80px
                    height: 50px
                    reveal-width: 0.5
                    reveal-height: 0.5
                    padding: 2px
                    box &panel_content {
                        key: "panel_content";
                        width: 76px
                        height: 46px
                        flex-shrink: 0
                    }
                }
                text &measured {
                    key: "measured";
                    width: 70px
                    height: 25px
                    value: f"{$(self.width)} x {$(self.content-height)}"
                }
            }
        }
    "#,
    );
    let root = mounted.root();
    let text = tree.find_by_key(root, "measured").unwrap();
    let panel = tree.find_by_key(root, "panel").unwrap();
    let pass = || LayoutPass::new(ViewportMetrics::new([200.0, 200.0]));
    assert!(matches!(tree.kind(text), Some(fret_core::NodeKind::Text(value)) if value == "0 x 0"));
    tree.layout(pass());
    assert_eq!(keyed(&tree, root, "cycle").height, 100.0);
    assert_eq!(tree.layout_metrics(panel), [40.0, 25.0, 76.0, 46.0]);
    assert_eq!(keyed(&tree, root, "panel_content").width, 76.0);
    assert_eq!(
        mounted
            .flush(&mut tree, &mut store)
            .unwrap()
            .bindings_patched,
        2
    );
    assert!(
        matches!(tree.kind(text), Some(fret_core::NodeKind::Text(value)) if value == "70 x 25")
    );
    tree.layout(pass());
    assert_eq!(keyed(&tree, root, "cycle").height, 0.0);
    for _ in 0..3 {
        assert_eq!(
            mounted
                .flush(&mut tree, &mut store)
                .unwrap()
                .bindings_evaluated,
            0
        );
        assert!(!tree.needs_layout(&pass()));
        tree.layout(pass());
    }
    let requested = store.path("requested");
    assert!(store.set(requested, fret_core::UiValue::I64(120)));
    mounted.flush(&mut tree, &mut store).unwrap();
    tree.layout(pass());
    assert_eq!(keyed(&tree, root, "cycle").height, 120.0);
}

#[test]
fn min_content_max_content_and_viewport_settings_are_authored() {
    use fret_core::layout::{AvailableSpace, Size};

    let (mut tree, _store, mounted) = mount(
        r#"
        @fret(1)

        template Main {
            box &scroller {
                key: "scroller";
                width: 200px
                height: 80px
                scroll-axis: "vertical"
                scroll-mode: "reserve"
                overflow-anchor: "none"
                box &min {
                    key: "min";
                    width: "min-content"
                    height: 12px
                }
                box &max {
                    key: "max";
                    width: "max-content"
                    height: 12px
                }
                viewport &view {
                    key: "view";
                    width: 100px
                    height: 50px
                    stretch-shrink: 2
                }
            }
        }
    "#,
    );
    let root = mounted.root();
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
    assert_eq!(keyed(&tree, root, "min").width, 20.0);
    assert_eq!(keyed(&tree, root, "max").width, 60.0);
    let scroller = tree.find_by_key(root, "scroller").unwrap();
    assert_eq!(tree.scroll_viewport_rect(scroller).unwrap().width, 188.0);
    let viewport = tree.find_by_key(root, "view").unwrap();
    assert_eq!(tree.viewport_target_size(viewport), Some([50.0, 25.0]));
}

#[test]
fn layout_feedback_reaches_bindings_that_read_later_metrics() {
    let (mut tree, mut store, mut mounted) = mount(
        r#"
@fret(1)

template Main {
    text &sample {
        key: "sample";
        width: 100px
        height: $(self.width)
        value: $(self.height)
    }
}
"#,
    );
    let node = tree.find_by_key(mounted.root(), "sample").unwrap();
    let pass = || LayoutPass::new(ViewportMetrics::new([200.0, 200.0]));
    for _ in 0..3 {
        tree.layout(pass());
        mounted.flush(&mut tree, &mut store).unwrap();
    }
    assert_eq!(tree.layout_metrics(node)[1], 100.0);
    assert!(matches!(tree.kind(node), Some(fret_core::NodeKind::Text(value)) if value == "100"));
    assert!(!tree.needs_layout(&pass()));
}

#[test]
fn inline_container_matches_cold_layout_after_resize_in_both_directions() {
    use fret_core::{NodeKind, paint::PaintCache, text::TextLayoutCache};
    use fret_data::frame::{SurfaceFrame, SurfaceFrameInput};
    use fret_render::DrawList;

    const SOURCE: &str = r#"
@fret(1)
template Main {
    col { width: 100vw;
        text @container(axis: inline) {
            key: "label"; width: 100%; min-width: 0px; flex-shrink: 0;
            height: $(self.width);
            value: f"{$(self.height)} px: This caption reflows as the container changes width without changing its measurement axis."
        }
    }
}
"#;
    let fixture = || {
        let mut text = TextLayoutCache::new();
        assert_eq!(
            text.register_font_bytes(include_bytes!(
                "../../../../registries/fret-ui-app/fonts/InterVariable.ttf"
            )),
            1
        );
        (mount(SOURCE), text)
    };
    type Fixture = (
        (UiTree, DataStore, fret_data::patch::MountedBlueprint),
        TextLayoutCache,
    );
    let step = |((tree, store, mounted), text): &mut Fixture, width| {
        let root = mounted.root();
        let label = tree.find_by_key(root, "label").unwrap();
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
        let Some(NodeKind::Text(value)) = tree.kind(label) else {
            panic!("expected caption")
        };
        assert!(value.starts_with(&format!("{width} px:")), "{value:?}");
        let sample = (
            bounds,
            value.clone(),
            text.semantic_lines(tree, label).collect::<Vec<_>>(),
        );
        tree.layout(LayoutPass::new(viewport).with_text(text, 1.0));
        assert_eq!(mounted.flush(tree, store).unwrap().bindings_patched, 0);
        assert_eq!(tree.bounds(label), Some(bounds));
        assert_eq!(
            text.semantic_lines(tree, label).collect::<Vec<_>>(),
            sample.2
        );
        sample
    };
    let cold_narrow = step(&mut fixture(), 128.0);
    let cold_wide = step(&mut fixture(), 256.0);
    assert!(cold_narrow.2.len() > cold_wide.2.len() && cold_wide.2.len() > 1);
    for (first, second) in [(128.0, 256.0), (256.0, 128.0)] {
        let mut live = fixture();
        for width in [first, second, first] {
            let expected = if width == 128.0 {
                &cold_narrow
            } else {
                &cold_wide
            };
            assert_eq!(&step(&mut live, width), expected);
        }
    }
    println!(
        "@container cold and bidirectional resize: {} lines at 128 px, {} lines at 256 px",
        cold_narrow.2.len(),
        cold_wide.2.len()
    );
}

#[test]
fn container_correction_matches_cold_layout_across_scroll_gutters_and_dpi() {
    use std::ops::Range;

    use fret_core::{
        layout::{Overflow, RootSizing},
        paint::PaintCache,
        text::TextLayoutCache,
    };
    use fret_data::frame::{SurfaceFrame, SurfaceFrameInput};
    use fret_render::DrawList;

    const SOURCE: &str = r#"
@fret(1)
template Main {
    col @container(axis: inline) {
        key: "panel"; width: 100vw; min-width: 0px; flex-shrink: 0; height: PANEL_HEIGHT;
        scroller {
            key: "scroller"; width: 100%; height: 50%; flex-shrink: 0;
            flex-direction: "column"; scroll-mode: "GUTTER";
            text {
                key: "caption"; width: 100%; height: 60px; min-width: 0px; flex-shrink: 0;
                font-size: 14px; line-height: 14px;
                value: "A caption wraps across the scroll viewport.";
            }
        }
    }
}
"#;
    // The caption fits at 120px. Give the fit samples more than 1px of spare
    // scroller height so the auto gutter can disappear on the way back up.
    const WIDTHS: [f32; 7] = [108.5, 118.5, 119.5, 119.75, 122.25, 123.5, 144.5];
    const TAGS: [CustomTagSpec; 1] = [CustomTagSpec::new("scroller", &[])
        .with_default_overflow(Overflow::Visible, Overflow::Auto)];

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
    let sample = |tree: &UiTree, text: &mut TextLayoutCache, root| {
        let scroller = tree.find_by_key(root, "scroller").unwrap();
        let caption = tree.find_by_key(root, "caption").unwrap();
        LayoutSample {
            panel: keyed(tree, root, "panel"),
            scroller: tree.bounds(scroller).unwrap(),
            viewport: tree.scroll_viewport_rect(scroller).unwrap(),
            scroll_limit: tree.scroll_limit(scroller),
            caption: tree.bounds(caption).unwrap(),
            lines: text.semantic_lines(tree, caption).collect(),
        }
    };

    for gutter in ["auto", "reserve"] {
        let source = SOURCE.replace("GUTTER", gutter);
        for scale in [1.0, 1.25, 1.5] {
            let input = |root, width| {
                SurfaceFrameInput::new(root, ViewportMetrics::new([width, 180.0]), scale, 0.0)
            };
            let cold = WIDTHS.map(|width| {
                // The panel's proved width is 100vw in logical pixels. Author that height
                // directly so the reference uses a fresh solve without layout feedback.
                let (mut tree, _store, mounted) = mount_with_tags(
                    &source.replace("PANEL_HEIGHT", &format!("{width}px")),
                    &TAGS,
                );
                let mut text = text_cache();
                let root = mounted.root();
                input(root, width).layout(&mut tree, &mut text);
                sample(&tree, &mut text, root)
            });
            let narrow = cold.first().unwrap();
            let wide = cold.last().unwrap();
            let overflowing = &cold[3];
            let fitting = &cold[4];
            assert!(overflowing.scroll_limit[1] > 0.0, "{gutter} at {scale}x");
            assert_eq!(fitting.scroll_limit[1], 0.0, "{gutter} at {scale}x");
            assert!(overflowing.viewport.width < overflowing.scroller.width);
            assert_eq!(
                fitting.viewport.width < fitting.scroller.width,
                gutter == "reserve"
            );
            assert!(narrow.lines.len() > wide.lines.len() && wide.lines.len() > 1);

            let (mut tree, mut store, mut mounted) =
                mount_with_tags(&source.replace("PANEL_HEIGHT", "$(self.width)"), &TAGS);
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
                .step(input, [&mut mounted], |_| {})
                .unwrap();
                assert_eq!(
                    sample(&tree, &mut text, root),
                    cold[index],
                    "{gutter} at {scale}x, {width}px"
                );

                let flush = mounted.flush(&mut tree, &mut store).unwrap();
                assert_eq!(
                    flush.bindings_evaluated, 0,
                    "{gutter} at {scale}x, {width}px"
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

#[test]
fn layout_bound_class_uses_settled_metrics_without_rearming_its_cycle() {
    let (mut tree, mut store, mut mounted) = mount(
        r#"
        @fret(1)

        style (.wide) {
            width: 40px
        }
        template Main {
            box {
                width: 100px
                flex-direction: "column"
                box &sample @class(wide, $(self.width) > 50) { key: "sample"; }
            }
        }
        "#,
    );
    let node = tree.find_by_key(mounted.root(), "sample").unwrap();
    let pass = || LayoutPass::new(ViewportMetrics::new([100.0, 100.0]));
    tree.layout(pass());
    assert_eq!(tree.layout_metrics(node)[0], 100.0);
    mounted.flush(&mut tree, &mut store).unwrap();
    tree.layout(pass());
    assert_eq!(tree.layout_metrics(node)[0], 40.0);
    for _ in 0..3 {
        mounted.flush(&mut tree, &mut store).unwrap();
        assert!(!tree.needs_layout(&pass()));
        assert_eq!(tree.layout_metrics(node)[0], 40.0);
    }
}
