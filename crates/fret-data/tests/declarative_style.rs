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
        style ".panel" { scroll-axis "{axes}"; clip-children "{clips}"; }
        style ".panel:hover" { scroll-axis horizontal; }
        template Main {
            scroll_view
            scroll_view class=panel
            scroll_view class=panel scroll-axis=both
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
    let [default, themed, inline]: [NodeId; 3] = tree.children(mounted.root()).try_into().unwrap();
    use Overflow::{Scroll, Visible};
    assert_eq!(overflow(&tree, default), [Visible, Scroll]);
    assert_eq!(overflow(&tree, themed), [Scroll, Visible]);
    assert_eq!(overflow(&tree, inline), [Scroll, Scroll]);
    assert!(!tree.style(themed).unwrap().clip_children);

    tree.set_pseudo_state(inline, PseudoState::HOVERED, true);
    assert!(store.set_typed(axes, "vertical".into()));
    assert!(store.set_typed(clips, true));
    mounted.flush(&mut tree, &mut store).unwrap();
    assert_eq!(overflow(&tree, themed), [Visible, Scroll]);
    assert_eq!(overflow(&tree, inline), [Scroll, Visible]);
    assert!(tree.style(inline).unwrap().clip_children);
    assert_eq!(
        mounted.active_prop(&store, inline, "scroll-axis"),
        Some(UiValue::Str("horizontal".into()))
    );

    tree.set_pseudo_state(inline, PseudoState::HOVERED, false);
    mounted.flush(&mut tree, &mut store).unwrap();
    assert_eq!(overflow(&tree, inline), [Scroll, Scroll]);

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
        template Main {
            scroll_view scroll-axis=horizontal clip-children="{clip}" width=100 height=35 pointer-filter=ignore-self {
                box width=200 height=90 flex-shrink=0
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
        template Main {
            box width=100 height=80 flex-direction=column pointer-filter=ignore-self {
                box height=20 pointer-filter=pass
                box height=20 pointer-filter="{filter}"
                box height=20 pointer-filter=ignore-tree { box width=60 height=20; }
                box height=20 pointer-filter=ignore-self { box width=30 height=20; }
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
        for (y, consumed) in [(5.0, false), (25.0, true), (45.0, false), (65.0, false)] {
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
        r##"
        style ".tiles" {
            display grid
            grid-template-columns "20px 20px"
            grid-template-rows "10px 10px"
            gap 7
            row-gap "{row}"
            column-gap "5px"
        }
        style ".tiles:hover" { gap 3; }
        template Main {
            box direction="{direction}" {
                box class=tiles width=100 height=80 border-color="#ffffff" border-width=2 \
                    border-left-width=11 border-end-width="{end}" border-start-width=4 border-right-width=8 {
                    box; box; box;
                }
            }
        }
        "##,
    )
    .unwrap();
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let direction = store.key::<SmolStr>("direction");
    let row = store.key::<f32>("row");
    let end = store.key::<f32>("end");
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

    tree.set_pseudo_state(grid, PseudoState::HOVERED, true);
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

    tree.set_pseudo_state(grid, PseudoState::HOVERED, false);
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
        tokens { leading (x)1.6; }
        template Main {
            text "Absolute" line-height=20
            text "Annotation" line-height=(x)1.4
            text "Quoted" line-height="1.5x"
            text "Token" line-height=$leading
            text "Binding" line-height="{leading}" font-variant-numeric="{numeric}" vertical-align="{align}"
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
    ] {
        for source in [
            format!("template Main {{ box {property}=#null; }}"),
            format!("style \".unused\" {{ {property} #null; }}\ntemplate Main {{ box; }}"),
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
        r##"
        style "#content" {
            min-width "25%"
            min-height 12
            max-width "30vw"
            font-style italic
            text-overflow ellipsis
        }
        template Main {
            text "0123456789" id=content width=80 height=30 max-height="6rem" aspect-ratio="{ratio}" cursor="{cursor}" overscroll-behavior="{overscroll}" line-height="18px" letter-spacing="-0.25px" font-variant-numeric=tabular max-lines="{lines}"
        }
        "##,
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
    let source = parse_blueprint(r#"
        style "text" { aspect-ratio 2; }
        style "text:invalid" { aspect-ratio auto; }
        template Main {
            text "Content" width=120 min-width="25%" max-width="60vw" min-height="8px" max-height="6rem" line-height="18px" letter-spacing="-1px"
        }
    "#).unwrap();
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
    use fret_render::{BorderStyle, Color, DrawCmd, DrawList};
    let source = parse_blueprint(
        r##"
        style ".field" {
            bg "#202020"
            border-width 1
            border-style dashed
            border-color "#ffffff20"
            rim-color "#ffffff40"
            shadow-offset-y "2px"
            shadow-blur 3
            shadow-spread 1
            shadow-color "#0000ff80"
            gradient-angle 1.5
            gradient-start "#202020"
            gradient-end "#404040"
        }
        style ".field:invalid" { ring-width "2px"; ring-offset 1; ring-color "#ff0000"; }
        template Main { box class=field width=120 height=36; }
    "##,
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
    assert!(
        matches!(list.commands(), [DrawCmd::SdfQuad { paint: Some(id), .. }]
        if list.quad_paint(*id).filter(|paint| paint.shadow_blur == 3.0).and_then(|paint| paint.decoration).and_then(|id| list.decoration(id)).is_some_and(|data| data.border_style == BorderStyle::Dashed
            && data.ring_width == 0.0 && data.shadow_offset == [0.0, 2.0] && data.shadow_spread == 1.0
            && data.rim_color == Color::from_srgb8(255, 255, 255, 64)
            && data.gradient.is_some_and(|g| g.angle == 1.5 && g.end == Color::from_srgb8(64, 64, 64, 255))))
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
