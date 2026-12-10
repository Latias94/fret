use fret_core::{
    CursorIcon, NodeId, PointerButton, PseudoState, UiTree,
    input::{PointerId, PointerPhase},
    layout::{LayoutPass, Length, Overflow, OverscrollBehavior, ViewportMetrics},
    text::{FontStyle, LineHeight, TextLayoutCache, TextOverflow, TextVerticalAlign},
};
use fret_data::{DataStore, UiValue, blueprint::parse_blueprint, patch::mount_blueprint};
use fret_render::{BorderWidths, DrawCmd, DrawList};
use smol_str::SmolStr;

fn overflow(tree: &UiTree, id: NodeId) -> [Overflow; 2] {
    let style = tree.style(id).unwrap();
    [style.overflow_x, style.overflow_y]
}

#[test]
fn scroll_axis_and_child_clipping_keep_independent_cascade_winners() {
    let source = parse_blueprint(
        r#"
        @fret(1)

        style (.panel) {
            scroll-axis: axes
            clip-children: clips
        }
        template Main {
            box {
                scroll-axis: "vertical"
            }
            box {
                class: "panel"
            }
            box {
                class: "panel"
                scroll-axis: "both"
            }
        }
        "#,
    )
    .unwrap();
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let axes = store.key::<SmolStr>("axes");
    let clips = store.key::<bool>("clips");
    assert!(store.set_typed(axes, "horizontal".into()));
    assert!(store.set_typed(clips, false));
    let mut mounted = mount_blueprint(&mut tree, &mut store, source, "Main", None).unwrap();
    let [vertical, themed, inline]: [NodeId; 3] = tree.children(mounted.root()).try_into().unwrap();
    use Overflow::{Scroll, Visible};
    assert_eq!(overflow(&tree, vertical), [Visible, Scroll]);
    assert_eq!(overflow(&tree, themed), [Scroll, Visible]);
    assert_eq!(overflow(&tree, inline), [Scroll, Scroll]);
    assert!(!tree.style(themed).unwrap().clip_children);

    assert!(store.set_typed(axes, "vertical".into()));
    assert!(store.set_typed(clips, true));
    mounted.flush(&mut tree, &mut store).unwrap();
    assert_eq!(overflow(&tree, themed), [Visible, Scroll]);
    assert_eq!(overflow(&tree, inline), [Scroll, Scroll]);
    assert!(tree.style(inline).unwrap().clip_children);
    assert_eq!(
        mounted.active_prop(&store, inline, "scroll-axis"),
        Some(UiValue::Str("both".into()))
    );

    assert!(store.set_typed(axes, "both".into()));
    assert!(store.set_typed(clips, false));
    store.flush(&mut tree);
    assert_eq!(overflow(&tree, themed), [Scroll, Scroll]);
    assert!(!tree.style(themed).unwrap().clip_children);
}

#[test]
fn authored_horizontal_scroll_keeps_vertical_overflow_open_until_clipped() {
    let source = parse_blueprint(
        r#"
        @fret(1)

        template Main {
            box {
                scroll-axis: "horizontal"
                clip-children: clip
                width: 100px
                height: 35px
                pointer-filter: "ignore-self"
                box {
                    width: 200px
                    height: 90px
                    flex-shrink: 0
                }
            }
        }
        "#,
    )
    .unwrap();
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let clip = store.key::<bool>("clip");
    assert!(store.set_typed(clip, false));
    let mut mounted = mount_blueprint(&mut tree, &mut store, source, "Main", None).unwrap();
    let view = tree.children(mounted.root())[0];
    let child = tree.children(view)[0];
    let layout = |tree: &mut UiTree| {
        tree.layout(LayoutPass::new(ViewportMetrics::new([220.0, 100.0])));
    };
    layout(&mut tree);
    assert_eq!(tree.scroll_limit(view), [100.0, 0.0]);
    assert_eq!(tree.hit_test(view, [10.0, 60.0]), Some(child));
    assert_eq!(tree.hit_test(view, [105.0, 50.0]), None);

    assert!(store.set_typed(clip, true));
    mounted.flush(&mut tree, &mut store).unwrap();
    layout(&mut tree);
    assert_eq!(tree.scroll_limit(view), [100.0, 0.0]);
    assert_eq!(tree.hit_test(view, [10.0, 60.0]), None);
}

#[test]
fn authored_pointer_filters_preserve_passive_hud_passthrough() {
    let source = parse_blueprint(
        r#"
        @fret(1)

        template Main {
            box {
                width: 100px
                height: 80px
                flex-direction: "column"
                pointer-filter: "ignore-self"
                box {
                    height: 20px
                    pointer-filter: "pass"
                }
                box {
                    height: 20px
                    pointer-filter: filter
                }
                box {
                    height: 20px
                    pointer-filter: "ignore-tree"
                    box {
                        width: 60px
                        height: 20px
                    }
                }
                box {
                    height: 20px
                    pointer-filter: "ignore-self"
                    box {
                        width: 30px
                        height: 20px
                    }
                }
            }
        }
        "#,
    )
    .unwrap();
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let filter = store.key::<SmolStr>("filter");
    assert!(store.set_typed(filter, "stop".into()));
    let mut mounted = mount_blueprint(&mut tree, &mut store, source, "Main", None).unwrap();
    let hud = tree.children(mounted.root())[0];
    let [pass, stop, _, ignore_self]: [NodeId; 4] = tree.children(hud).try_into().unwrap();
    let child = tree.children(ignore_self)[0];
    tree.layout(LayoutPass::new(ViewportMetrics::new([100.0, 80.0])));
    assert_eq!(tree.hit_test(hud, [5.0, 5.0]), Some(pass));
    assert_eq!(tree.hit_test(hud, [5.0, 25.0]), Some(stop));
    assert_eq!(tree.hit_test(hud, [5.0, 45.0]), None);
    assert_eq!(tree.hit_test(hud, [5.0, 65.0]), Some(child));
    assert_eq!(tree.hit_test(hud, [35.0, 65.0]), None);

    for phase in [
        PointerPhase::Wheel([0.0, 12.0], Default::default()),
        PointerPhase::Down(PointerButton::Secondary),
        PointerPhase::Up(PointerButton::Secondary),
        PointerPhase::Down(PointerButton::Middle),
        PointerPhase::Up(PointerButton::Middle),
    ] {
        let stop = !matches!(phase, PointerPhase::Wheel(..));
        for (y, consumed) in [(5.0, false), (25.0, stop), (45.0, false), (65.0, false)] {
            let event = phase.at(PointerId::Mouse, [5.0, y]);
            assert_eq!(
                tree.dispatch(hud, event, Default::default()).consumed,
                consumed
            );
        }
    }
    assert!(store.set_typed(filter, "pass".into()));
    mounted.flush(&mut tree, &mut store).unwrap();
    let wheel = PointerPhase::Wheel([0.0, 12.0], Default::default());
    assert!(
        !tree
            .dispatch(
                hud,
                wheel.at(PointerId::Mouse, [5.0, 25.0]),
                Default::default()
            )
            .consumed
    );
}

#[test]
fn authored_logical_borders_and_grid_gaps_follow_direction_and_cascade() {
    let source = parse_blueprint(
        r#"
        @fret(1)

        style (.tiles) {
            display: "grid"
            grid-template-columns: "20px 20px"
            grid-template-rows: "10px 10px"
            gap: 7px
            row-gap: row
            column-gap: 5px
        }
        style (.tiles.tight) {
            gap: 3px
        }
        template Main {
            box {
                direction: direction
                box {
                    class: tight ? "tiles tight" : "tiles"
                    width: 100px
                    height: 80px
                    border-color: #ffffff
                    border-width: 2
                    border-left-width: 11
                    border-end-width: end
                    border-start-width: 4
                    border-right-width: 8
                    box
                    box
                    box
                }
            }
        }
        "#,
    )
    .unwrap();
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let direction = store.key::<SmolStr>("direction");
    let row = store.key::<f32>("row");
    let end = store.key::<f32>("end");
    let tight = store.key::<bool>("tight");
    assert!(store.set_typed(tight, false));
    assert!(store.set_typed(direction, "rtl".into()));
    assert!(store.set_typed(row, 9.0));
    assert!(store.set_typed(end, 7.0));
    let mut mounted = mount_blueprint(&mut tree, &mut store, source, "Main", None).unwrap();
    let grid = tree.children(tree.children(mounted.root())[0])[0];
    let [a, b, c]: [NodeId; 3] = tree.children(grid).try_into().unwrap();
    let layout = |tree: &mut UiTree| {
        tree.layout(LayoutPass::new(ViewportMetrics::new([180.0, 100.0])));
    };
    let steps = |tree: &UiTree| {
        let [a, b, c] = [a, b, c].map(|id| tree.bounds(id).unwrap());
        [(b.x - a.x).abs(), c.y - a.y]
    };
    let left = |tree: &UiTree| {
        let boxes = tree.box_model(grid).unwrap();
        boxes.padding.x - boxes.border.x
    };
    layout(&mut tree);
    assert_eq!(steps(&tree), [25.0, 19.0]);
    assert_eq!(left(&tree), 7.0);
    let mut list = DrawList::new();
    fret_core::paint::extract_draw_list(
        &tree,
        mounted.root(),
        &mut TextLayoutCache::new(),
        &mut fret_core::paint::PaintCache::new(),
        1.0,
        &mut list,
    );
    assert!(list.commands().iter().any(|command| {
        matches!(command, DrawCmd::SdfQuad { border_width, .. } if *border_width == BorderWidths([7.0, 8.0, 2.0, 2.0]))
    }));

    assert!(store.set_typed(tight, true));
    assert!(store.set_typed(end, 6.0));
    assert!(store.set_typed(row, 12.0));
    mounted.flush(&mut tree, &mut store).unwrap();
    layout(&mut tree);
    assert_eq!(steps(&tree), [23.0, 13.0]);
    assert_eq!(left(&tree), 6.0);
    assert_eq!(
        mounted.property_source(grid, "row-gap"),
        mounted.property_source(grid, "gap")
    );

    assert!(store.set_typed(tight, false));
    assert!(store.set_typed(direction, "ltr".into()));
    mounted.flush(&mut tree, &mut store).unwrap();
    layout(&mut tree);
    assert_eq!(steps(&tree), [25.0, 22.0]);
    assert_eq!(left(&tree), 4.0);
}

#[test]
fn line_height_multipliers_work_as_literals_tokens_and_bindings() {
    let source = parse_blueprint(
        r#"
        @fret(1)

        @tokens {
            leading: "1.6x"
        }
        template Main {
            text {
                value: "Absolute"
                line-height: 20px
            }
            text {
                value: "Ratio"
                line-height: "1.4x"
            }
            text {
                value: "Quoted"
                line-height: "1.5x"
            }
            text {
                value: "Token"
                line-height: $(leading)
            }
            text {
                value: "Binding"
                line-height: leading
                font-variant-numeric: numeric
                vertical-align: align
            }
        }
        "#,
    )
    .unwrap();
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let leading = store.key::<SmolStr>("leading");
    let numeric = store.key::<SmolStr>("numeric");
    let align = store.key::<SmolStr>("align");
    assert!(store.set_typed(leading, "1.7x".into()));
    assert!(store.set_typed(numeric, "tabular".into()));
    assert!(store.set_typed(align, "bottom".into()));
    let mut mounted = mount_blueprint(&mut tree, &mut store, source, "Main", None).unwrap();
    let nodes: [NodeId; 5] = tree.children(mounted.root()).try_into().unwrap();
    assert_eq!(
        nodes.map(|id| tree.text_style(id).unwrap().line_height),
        [
            LineHeight::Absolute(20.0),
            LineHeight::FontSizeRelative(1.4),
            LineHeight::FontSizeRelative(1.5),
            LineHeight::FontSizeRelative(1.6),
            LineHeight::FontSizeRelative(1.7),
        ]
    );
    let bound = nodes[4];
    assert!(tree.text_style(bound).unwrap().tabular_nums);
    assert_eq!(tree.text_vertical_align(bound), TextVerticalAlign::Bottom);
    assert!(store.set_typed(leading, "2x".into()));
    assert!(store.set_typed(numeric, "normal".into()));
    assert!(store.set_typed(align, "center".into()));
    mounted.flush(&mut tree, &mut store).unwrap();
    let updated = tree.text_style(bound).unwrap();
    assert_eq!(updated.line_height, LineHeight::FontSizeRelative(2.0));
    assert!(!updated.tabular_nums);
    assert_eq!(tree.text_vertical_align(bound), TextVerticalAlign::Center);
}

#[test]
fn retired_authored_names_report_their_canonical_replacement() {
    for (property, replacement) in [
        ("overflow-y", "clip-children or scroll-axis"),
        ("input-shield", "pointer-filter"),
        ("pointer-events", "pointer-filter"),
        ("object-fit", "fit"),
        ("isolation", "isolate-layer"),
        ("tabular-nums", "font-variant-numeric"),
        ("border-top-left-radius", "radius-top-left"),
        ("border-start-start-radius", "radius-top-start"),
        ("border-start-end-radius", "radius-top-end"),
        ("border-end-end-radius", "radius-bottom-end"),
        ("border-end-start-radius", "radius-bottom-start"),
    ] {
        for source in [
            format!("@fret(1)\ntemplate Main {{ box {{ {property}: null }} }}"),
            format!("@fret(1)\nstyle (.unused) {{ {property}: null }} template Main {{ box; }}"),
        ] {
            let source = parse_blueprint(&source).unwrap();
            let error = mount_blueprint(
                &mut UiTree::new(),
                &mut DataStore::new(),
                source,
                "Main",
                None,
            )
            .unwrap_err();
            assert!(
                error
                    .to_string()
                    .contains(&format!("`{property}` was removed. Use {replacement}"))
            );
        }
    }
}

#[test]
fn layout_cursor_and_typography_properties_reach_the_core_style_paths() {
    let source = parse_blueprint(
        r#"
        @fret(1)

        style (&content) {
            min-width: 25%
            min-height: 12px
            max-width: 30vw
            font-style: "italic"
            text-overflow: "ellipsis"
        }
        template Main {
            text &content {
                value: "0123456789"
                width: 80px
                height: 30px
                max-height: 6rem
                aspect-ratio: ratio
                cursor: cursor
                overscroll-behavior: overscroll
                line-height: 18px
                letter-spacing: -0.25px
                font-variant-numeric: "tabular"
                max-lines: lines
            }
        }
        "#,
    )
    .unwrap();
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let ratio = store.key::<f32>("ratio");
    let cursor = store.key::<SmolStr>("cursor");
    let overscroll = store.key::<SmolStr>("overscroll");
    let lines = store.key::<i32>("lines");
    assert!(store.set_typed(ratio, 2.0));
    assert!(store.set_typed(cursor, "ew-resize".into()));
    assert!(store.set_typed(overscroll, "contain".into()));
    assert!(store.set_typed(lines, 2));
    let mount = mount_blueprint(&mut tree, &mut store, source, "Main", None).unwrap();
    let root = mount.root();
    let node = tree.children(root)[0];
    let style = tree.style(node).unwrap();
    assert_eq!(style.min_width, Length::Percent(25.0));
    assert_eq!(style.min_height, Length::Px(12.0));
    assert_eq!(style.max_width, Length::Vw(30.0));
    assert_eq!(style.max_height, Length::Rem(6.0));
    assert_eq!(style.aspect_ratio, Some(2.0));
    assert_eq!(style.overscroll_behavior, OverscrollBehavior::Contain);
    let typography = tree.text_style(node).unwrap();
    assert_eq!(typography.line_height, LineHeight::Absolute(18.0));
    assert_eq!(typography.letter_spacing, -0.25);
    assert_eq!(typography.font_style, FontStyle::Italic);
    assert!(typography.tabular_nums);
    assert_eq!(typography.text_overflow, TextOverflow::Ellipsis);
    assert_eq!(typography.max_lines.unwrap().get(), 2);

    let mut text = TextLayoutCache::new();
    tree.layout(LayoutPass::new(ViewportMetrics::new([500.0, 400.0])).with_text(&mut text, 1.0));
    let input = PointerPhase::Move([5.0, 5.0]).at(PointerId::Mouse, [5.0, 5.0]);
    let _ = tree.dispatch(root, input, Default::default());
    assert_eq!(tree.cursor_icon(PointerId::Mouse), CursorIcon::EwResize);

    assert!(store.set_typed(ratio, 1.5));
    assert!(store.set_typed(cursor, "pointer".into()));
    assert!(store.set_typed(overscroll, "auto".into()));
    assert!(store.set_typed(lines, 3));
    store.flush(&mut tree);
    assert_eq!(tree.style(node).unwrap().aspect_ratio, Some(1.5));
    assert_eq!(
        tree.style(node).unwrap().overscroll_behavior,
        OverscrollBehavior::Auto
    );
    assert_eq!(tree.text_style(node).unwrap().max_lines.unwrap().get(), 3);
    tree.reconcile_pointer_hover(root);
    assert_eq!(tree.cursor_icon(PointerId::Mouse), CursorIcon::Pointer);
}

#[test]
fn template_lengths_and_live_aspect_ratio_reset_use_the_same_style_contract() {
    let source = parse_blueprint(
        r#"
        @fret(1)

        style (text) {
            aspect-ratio: 2
        }
        style (text:invalid) {
            aspect-ratio: "auto"
        }
        template Main {
            text {
                value: "Content"
                width: 120px
                min-width: 25%
                max-width: 60vw
                min-height: 8px
                max-height: 6rem
                line-height: 18px
                letter-spacing: -1px
            }
        }
    "#,
    )
    .unwrap();
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mut mounted = mount_blueprint(&mut tree, &mut store, source, "Main", None).unwrap();
    let id = tree.children(mounted.root())[0];
    let style = tree.style(id).unwrap();
    assert_eq!(
        [
            style.min_width,
            style.max_width,
            style.min_height,
            style.max_height
        ],
        [
            Length::Percent(25.0),
            Length::Vw(60.0),
            Length::Px(8.0),
            Length::Rem(6.0),
        ]
    );
    assert_eq!(style.aspect_ratio, Some(2.0));
    assert_eq!(
        tree.text_style(id).unwrap().line_height,
        LineHeight::Absolute(18.0)
    );
    assert_eq!(tree.text_style(id).unwrap().letter_spacing, -1.0);
    tree.set_pseudo_state(id, PseudoState::INVALID, true);
    mounted.flush(&mut tree, &mut store).unwrap();
    assert_eq!(tree.style(id).unwrap().aspect_ratio, None);
}

#[test]
fn authored_decorations_update_an_existing_quad_without_changing_layout() {
    use fret_core::paint::{PaintCache, extract_draw_list};
    use fret_render::{BackgroundClip, BorderStyle, Color, DrawCmd, DrawList};
    let source = parse_blueprint(
        r#"
        @fret(1)

        style (.field) {
            bg: #202020
            border-width: 1
            border-style: "dashed"
            border-color: #ffffff20
            background-clip: "padding-box"
            shadow-offset-y: 2px
            shadow-blur: 3
            shadow-spread: 1
            shadow-color: #0000ff80
            inset-shadow-offset-y: 1
            inset-shadow-color: #ffffff40
            gradient-angle: 1.5
            gradient-start: #202020
            gradient-end: #404040
        }
        style (.field:invalid) {
            ring-width: 2px
            ring-offset: 1
            ring-color: #ff0000
        }
        template Main {
            box {
                class: "field"
                width: 120px
                height: 36px
            }
        }
    "#,
    )
    .unwrap();
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mut mount = mount_blueprint(&mut tree, &mut store, source, "Main", None).unwrap();
    let id = tree.children(mount.root())[0];
    let mut text = TextLayoutCache::new();
    tree.layout(LayoutPass::new(ViewportMetrics::new([240.0, 120.0])).with_text(&mut text, 1.0));
    let bounds = tree.bounds(id).unwrap();
    let mut list = DrawList::new();
    extract_draw_list(
        &tree,
        mount.root(),
        &mut text,
        &mut PaintCache::new(),
        1.0,
        &mut list,
    );
    let [
        DrawCmd::SdfQuad {
            paint: Some(paint), ..
        },
    ] = list.commands()
    else {
        panic!("expected one decorated quad: {:?}", list.commands());
    };
    let decoration = list
        .decoration(list.quad_paint(*paint).unwrap().decoration.unwrap())
        .unwrap();
    assert_eq!(decoration.border_style, BorderStyle::Dashed);
    assert_eq!(decoration.background_clip, BackgroundClip::PaddingBox);
    assert_eq!(decoration.ring_width, 0.0);
    let [outer, inset] = decoration.shadows else {
        panic!("expected two shadows")
    };
    assert_eq!(
        (outer.inset, outer.blur, outer.offset, outer.spread),
        (false, 3.0, [0.0, 2.0], 1.0)
    );
    assert_eq!(
        (inset.inset, inset.blur, inset.offset),
        (true, 0.0, [0.0, 1.0])
    );
    assert_eq!(inset.color, Color::from_srgb8(255, 255, 255, 64));
    assert!(
        matches!(&decoration.gradient, Some(fret_render::GradientView::Linear { angle, stops, .. })
        if *angle == 1.5 && stops[1].color == Color::from_srgb8(64, 64, 64, 255))
    );
    tree.set_pseudo_state(id, PseudoState::INVALID, true);
    mount.flush(&mut tree, &mut store).unwrap();
    extract_draw_list(
        &tree,
        mount.root(),
        &mut text,
        &mut PaintCache::new(),
        1.0,
        &mut list,
    );
    assert_eq!(tree.bounds(id), Some(bounds));
    assert!(
        matches!(list.commands(), [DrawCmd::SdfQuad { paint: Some(id), .. }]
        if list.quad_paint(*id).and_then(|paint| paint.decoration).and_then(|id| list.decoration(id)).is_some_and(|data| data.ring_width == 2.0
            && data.ring_offset == 1.0 && data.ring_color == Color::from_srgb8(255, 0, 0, 255)))
    );
}

#[test]
fn shadow_lists_gradient_kinds_and_longhands_cascade_as_quad_paint() {
    use fret_render::{BackgroundClip, Color, Gradient, GradientColorSpace};

    let source = parse_blueprint(r#"
        @fret(1)

        @tokens {
            bevel: #ffffff29
        }
        style (.glass) {
            shadow-blur: 12
            box-shadow: "0 1px 2px -1px #0000000d, inset 0 1px 0 rgb(255, 255, 255, 0.1), inset 0 -1px #fff1"
            inset-shadow-offset-x: 1px
            inset-shadow-color: $(bevel)
            background-clip: "padding-box"
            gradient: "linear-gradient(in linear, 90deg, #f00 20%, rgb(0 255 0), transparent, #00f 80%)"
        }
        style (.glass:invalid) {
            box-shadow: "none"
            gradient: "none"
            background-clip: "border-box"
        }
        template Main {
            box {
                class: "glass"
            }
            box {
                gradient: "radial-gradient(in srgb, at 25% 0.75, #000, rgb(50% 50% 50%), #fff)"
            }
            box {
                gradient: "conic-gradient(in oklab, from 0.25turn at 30% 70%, #f00, #0f0 50%, #00f)"
            }
            box {
                box-shadow: shadow_list
                gradient: sweep
            }
        }
    "#).unwrap();
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let shadows = store.key::<SmolStr>("shadow_list");
    let sweep = store.key::<SmolStr>("sweep");
    assert!(store.set_typed(shadows, "0 3px #0008".into()));
    assert!(store.set_typed(sweep, "linear-gradient(#000, #fff)".into()));
    let mut mount = mount_blueprint(&mut tree, &mut store, source, "Main", None).unwrap();
    let [glass, radial, conic, reactive]: [NodeId; 4] =
        tree.children(mount.root()).try_into().unwrap();
    let style = |tree: &UiTree, id| tree.style(id).unwrap().decoration.unwrap();
    let glass_decoration = style(&tree, glass);
    assert_eq!(glass_decoration.background_clip, BackgroundClip::PaddingBox);
    let [outer, first_inset, last_inset] = glass_decoration.shadows.as_slice() else {
        panic!("expected the authored three-shadow stack");
    };
    assert_eq!((outer.inset, outer.blur, outer.spread), (false, 2.0, -1.0));
    assert_eq!(
        (first_inset.inset, first_inset.blur, first_inset.offset),
        (true, 0.0, [1.0, 1.0])
    );
    assert_eq!(first_inset.color, Color::from_srgb8(255, 255, 255, 41));
    assert_eq!((last_inset.inset, last_inset.offset), (true, [0.0, -1.0]));
    assert!(
        matches!(glass_decoration.gradient, Some(Gradient::Linear { angle, stops, color_space: GradientColorSpace::Linear })
        if angle == std::f32::consts::FRAC_PI_2
        && stops.iter().map(|stop| stop.offset).eq([0.2, 0.4, 0.6, 0.8])
        && stops[2].color == Color::TRANSPARENT)
    );
    assert!(
        matches!(style(&tree, radial).gradient, Some(Gradient::Radial { center, radius, stops, color_space: GradientColorSpace::Srgb })
        if center == [0.25, 0.75] && radius == [0.5; 2] && stops[1].offset == 0.5
        && stops[1].color == Color::from_srgb(0.5, 0.5, 0.5, 1.0))
    );
    assert!(
        matches!(style(&tree, conic).gradient, Some(Gradient::Conic { center, start_angle, color_space: GradientColorSpace::Oklab, .. })
        if center == [0.3, 0.7] && start_angle == std::f32::consts::FRAC_PI_2)
    );
    assert_eq!(style(&tree, reactive).shadows[0].offset, [0.0, 3.0]);
    assert!(style(&tree, reactive).gradient.is_some());

    assert!(store.set_typed(shadows, "none".into()));
    assert!(store.set_typed(sweep, "none".into()));
    tree.set_pseudo_state(glass, PseudoState::INVALID, true);
    mount.flush(&mut tree, &mut store).unwrap();
    assert_eq!(tree.style(glass).unwrap().decoration, None);
    assert_eq!(tree.style(reactive).unwrap().decoration, None);
}

#[test]
fn reactive_quad_shorthands_keep_later_longhand_overrides() {
    use fret_render::{Color, Gradient};

    let source = parse_blueprint(
        r#"
        @fret(1)

        template Main {
            box {
                box-shadow: shadows
                inset-shadow-color: bevel
                gradient: gradient
                gradient-end: #00ffff
            }
            box {
                shadow-offset: offset
                shadow-offset-x: 3
            }
        }
        "#,
    )
    .unwrap();
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let shadows = store.key::<SmolStr>("shadows");
    let bevel = store.key::<SmolStr>("bevel");
    let gradient = store.key::<SmolStr>("gradient");
    let offset = store.key::<[f32; 2]>("offset");
    assert!(store.set_typed(shadows, "0 2px #0008, inset 0 1px #ff0000".into()));
    assert!(store.set_typed(bevel, "#ffffff29".into()));
    assert!(store.set_typed(gradient, "linear-gradient(#000, #f00)".into()));
    assert!(store.set_typed(offset, [2.0, 4.0]));
    let mut mount = mount_blueprint(&mut tree, &mut store, source, "Main", None).unwrap();
    let [node, offset_node] = tree.children(mount.root()).try_into().unwrap();
    let assert_style = |tree: &UiTree, offset, bevel, gradient_start| {
        let decoration = tree.style(node).unwrap().decoration.unwrap();
        assert_eq!(decoration.shadows[0].offset, [0.0, offset]);
        assert_eq!(decoration.shadows[1].color, bevel);
        let Some(Gradient::Linear { stops, .. }) = decoration.gradient else {
            panic!("expected a linear gradient");
        };
        assert_eq!(stops[0].color, gradient_start);
        assert_eq!(stops[1].color, Color::from_srgb8(0, 255, 255, 255));
    };
    assert_style(
        &tree,
        2.0,
        Color::from_srgb8(255, 255, 255, 41),
        Color::BLACK,
    );

    assert!(store.set_typed(shadows, "0 4px #0008, inset 0 -1px #00ff00".into()));
    assert!(store.set_typed(gradient, "linear-gradient(#fff, #00f)".into()));
    assert!(store.set_typed(offset, [5.0, 2.0]));
    store.flush(&mut tree);
    assert_style(
        &tree,
        4.0,
        Color::from_srgb8(255, 255, 255, 41),
        Color::WHITE,
    );
    assert_eq!(
        tree.style(offset_node).unwrap().decoration.unwrap().shadows[0].offset,
        [3.0, 2.0]
    );

    assert!(store.set_typed(bevel, "#00000023".into()));
    assert!(store.set_typed(shadows, "0 5px #0008, inset 0 1px #00ff00".into()));
    mount.flush(&mut tree, &mut store).unwrap();
    assert_style(&tree, 5.0, Color::from_srgb8(0, 0, 0, 35), Color::WHITE);
}
#[test]
fn authored_cursor_keeps_hidden_distinct_from_unset() {
    use fret_core::CursorIcon;

    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let icons = [
        ("none", CursorIcon::None),
        ("wait", CursorIcon::Wait),
        ("progress", CursorIcon::Progress),
        ("help", CursorIcon::Help),
        ("cell", CursorIcon::Cell),
        ("zoom-in", CursorIcon::ZoomIn),
        ("zoom-out", CursorIcon::ZoomOut),
        ("alias", CursorIcon::Alias),
        ("copy", CursorIcon::Copy),
        ("no-drop", CursorIcon::NoDrop),
        ("context-menu", CursorIcon::ContextMenu),
        ("all-scroll", CursorIcon::AllScroll),
        ("nwse-resize", CursorIcon::NwseResize),
        ("nesw-resize", CursorIcon::NeswResize),
        ("nw-resize", CursorIcon::NwResize),
        ("ne-resize", CursorIcon::NeResize),
        ("sw-resize", CursorIcon::SwResize),
        ("se-resize", CursorIcon::SeResize),
        ("n-resize", CursorIcon::NResize),
        ("s-resize", CursorIcon::SResize),
        ("e-resize", CursorIcon::EResize),
        ("w-resize", CursorIcon::WResize),
    ];
    let mut source = String::from("@fret(1)\ntemplate Main {\n box;\n");
    for (name, _) in icons {
        source.push_str(&format!("box {{ cursor: {name:?} }}\n"));
    }
    source.push('}');
    let blueprint = parse_blueprint(&source).unwrap();
    let mounted = mount_blueprint(&mut tree, &mut store, blueprint, "Main", None).unwrap();
    let (unset, authored) = tree.children(mounted.root()).split_first().unwrap();
    assert_eq!(tree.style(*unset).unwrap().cursor, None);
    assert_eq!(authored.len(), icons.len());
    for (&node, (name, icon)) in authored.iter().zip(icons) {
        assert_eq!(tree.style(node).unwrap().cursor, Some(icon), "{name}");
    }
}

#[test]
fn logical_corner_radii_resolve_with_direction_and_cascade_precedence() {
    let source = parse_blueprint(
        r#"
        @fret(1)
        extern dir: String
        template Main {
            box {
                direction: dir
                width: 120px
                height: 160px
                flex-direction: "column"
                box &joined {
                    key: "joined"
                    width: 80px
                    height: 40px
                    bg: #224466
                    radius: 2
                    radius-start: 16
                    radius-top-end: 6
                }
                box &mixed {
                    key: "mixed"
                    width: 80px
                    height: 40px
                    bg: #335577
                    radius-top-start: 20
                    radius-top-left: 5
                    radius-bottom-left: 4
                    radius-bottom-start: 14
                }
                box &cleared {
                    key: "cleared"
                    width: 80px
                    height: 40px
                    bg: #446688
                    radius-start: 18
                    radius: 7
                }
            }
        }
        "#,
    )
    .unwrap();
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let dir = store.key::<SmolStr>("dir");
    assert!(store.set_typed(dir, "ltr".into()));
    let mut mounted = mount_blueprint(&mut tree, &mut store, source, "Main", None).unwrap();
    let joined = tree.find_by_key(mounted.root(), "joined").unwrap();
    let mixed = tree.find_by_key(mounted.root(), "mixed").unwrap();
    let cleared = tree.find_by_key(mounted.root(), "cleared").unwrap();

    let extract_corners = |tree: &mut UiTree, root: NodeId| {
        tree.layout(LayoutPass::new(ViewportMetrics::new([200.0, 200.0])));
        let mut list = DrawList::new();
        fret_core::paint::extract_draw_list(
            tree,
            root,
            &mut TextLayoutCache::new(),
            &mut fret_core::paint::PaintCache::new(),
            1.0,
            &mut list,
        );
        list.commands()
            .iter()
            .filter_map(|command| match command {
                DrawCmd::SdfQuad {
                    paint: Some(paint), ..
                } => Some(list.quad_paint(*paint).unwrap().corners),
                _ => None,
            })
            .collect::<Vec<_>>()
    };

    let ltr = extract_corners(&mut tree, mounted.root());
    assert_eq!(
        ltr,
        vec![
            fret_render::Corners {
                top_left: 16.0,
                top_right: 6.0,
                bottom_right: 2.0,
                bottom_left: 16.0,
            },
            fret_render::Corners {
                top_left: 5.0,
                top_right: 0.0,
                bottom_right: 0.0,
                bottom_left: 14.0,
            },
            fret_render::Corners::all(7.0),
        ]
    );
    let jb = tree.bounds(joined).unwrap();
    assert_ne!(
        tree.hit_test(mounted.root(), [jb.x + 1.0, jb.y + 1.0]),
        Some(joined)
    );
    assert_eq!(
        tree.hit_test(mounted.root(), [jb.x + 1.0, jb.y + 20.0]),
        Some(joined)
    );

    assert!(store.set_typed(dir, "rtl".into()));
    mounted.flush(&mut tree, &mut store).unwrap();
    let rtl = extract_corners(&mut tree, mounted.root());
    assert_eq!(
        rtl,
        vec![
            fret_render::Corners {
                top_left: 6.0,
                top_right: 16.0,
                bottom_right: 16.0,
                bottom_left: 2.0,
            },
            fret_render::Corners {
                top_left: 5.0,
                top_right: 20.0,
                bottom_right: 14.0,
                bottom_left: 4.0,
            },
            fret_render::Corners::all(7.0),
        ]
    );
    let jb = tree.bounds(joined).unwrap();
    assert_eq!(
        tree.hit_test(mounted.root(), [jb.x + 3.0, jb.y + 3.0]),
        Some(joined)
    );
    assert_ne!(
        tree.hit_test(mounted.root(), [jb.x + jb.width - 1.0, jb.y + 1.0]),
        Some(joined)
    );
    assert!(tree.style(mixed).is_some() && tree.style(cleared).is_some());
}

#[test]
fn line_height_rem_error_explains_multiplier_alternative() {
    let module = parse_blueprint(
        r#"
        @fret(1)
        style (.copy) {
            line-height: 1.25rem
        }
        template Main {
            text("Hello") { class: "copy" }
        }
        "#,
    )
    .unwrap()
    .compile(&[])
    .unwrap();
    let errors = module.analyze().errors;
    assert!(
        errors
            .iter()
            .any(|err| err.message.contains("rem") && err.message.contains("1.4x")),
        "expected helpful rem line-height diagnostic, got: {errors:?}"
    );
    let mount_err = module
        .mount(
            &mut UiTree::new(),
            &mut DataStore::new(),
            "Main",
            Default::default(),
        )
        .unwrap_err()
        .to_string();
    assert!(
        mount_err.contains("rem") && mount_err.contains("1.4x"),
        "expected helpful rem line-height mount error, got: {mount_err}"
    );
}

#[test]
fn set_and_list_spread_propagate_expected_nominal_and_consensus_types() {
    let program = parse_blueprint(
        r#"
        @fret(1)

        struct ChatMessage {
            sender: String
            text: String
            pinned: Bool = false
        }

        template Main {
            state messages: List<ChatMessage> = []
            state active: ChatMessage = { sender: "System", text: "Ready" }
            state consensus: Consensus<Int> = Consensus::Mixed
            state count: Int = 2
            state ratio: Number = 2
            computed computed_num: Number = ratio + 1.0
            let preview = [...messages, { sender: "Local", text: "Spread" }]
            box {
                text(f"{len(preview)}:{active.text}")
                button {
                    key: "append"
                    on click => {
                        set messages = [...messages, { sender: "HQ", text: "Roger" }]
                        set messages = [{ sender: "Scout", text: "Ping" }, ...messages]
                        set active = { sender: "HQ", text: "Direct" }
                        set consensus = Consensus::Same(42)
                        set count = count + 1
                        set ratio = computed_num - 1
                    }
                }
            }
        }
        "#,
    )
    .unwrap()
    .compile(&[])
    .unwrap();
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mounted = program
        .mount(&mut tree, &mut store, "Main", Default::default())
        .unwrap();
    assert!(tree.find_by_key(mounted.root(), "append").is_some());
}
