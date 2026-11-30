use fret_core::{
    CursorIcon, NodeId, PseudoState, UiTree,
    input::{PointerId, PointerPhase},
    layout::{Length, Overflow, OverscrollBehavior, ViewportMetrics, layout_tree_with_text},
    text::{FontStyle, LineHeight, TextLayoutCache, TextOverflow},
};
use fret_data::{DataStore, UiValue, blueprint::parse_blueprint, patch::mount_blueprint};
use smol_str::SmolStr;

fn overflow(tree: &UiTree, id: NodeId) -> [Overflow; 2] {
    let style = tree.style(id).unwrap();
    [style.overflow_x, style.overflow_y]
}

#[test]
fn overflow_shorthand_and_longhands_keep_cascade_order_across_binding_updates() {
    let source = parse_blueprint(
        r#"
        style ".panel" { overflow "{mode}"; overflow-y clip; }
        style ".panel:hover" { overflow-x visible; }
        template Main {
            scroll_view overflow-x=hidden
            box class=panel overflow-x="{horizontal}"
            box class=panel overflow-y=hidden overflow="{mode}"
            box class=panel overflow="{mode}" overflow-y=visible
            box class=panel
        }
        "#,
    )
    .unwrap();
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mode = store.key::<SmolStr>("mode");
    let horizontal = store.key::<SmolStr>("horizontal");
    assert!(store.set_typed(mode, "scroll".into()));
    assert!(store.set_typed(horizontal, "hidden".into()));
    let mut mounted = mount_blueprint(&mut tree, &mut store, source, "Main", None).unwrap();
    let [
        scroller,
        axis_override,
        shorthand_wins,
        later_axis,
        hover_axis,
    ]: [NodeId; 5] = tree.children(mounted.root()).try_into().unwrap();
    use Overflow::{Clip, Hidden, Scroll, Visible};
    assert_eq!(overflow(&tree, scroller), [Hidden, Scroll]);
    assert_eq!(overflow(&tree, axis_override), [Hidden, Clip]);
    assert_eq!(overflow(&tree, shorthand_wins), [Scroll, Scroll]);
    assert_eq!(overflow(&tree, later_axis), [Scroll, Visible]);
    assert_eq!(overflow(&tree, hover_axis), [Scroll, Clip]);
    assert_eq!(
        mounted.active_prop(&store, shorthand_wins, "overflow"),
        Some(UiValue::Str("scroll".into()))
    );
    assert_eq!(
        mounted.property_source(shorthand_wins, "overflow-x"),
        mounted.property_source(shorthand_wins, "overflow")
    );

    tree.set_pseudo_state(hover_axis, PseudoState::HOVERED, true);
    assert!(store.set_typed(mode, "hidden".into()));
    mounted.flush(&mut tree, &mut store).unwrap();
    assert_eq!(overflow(&tree, axis_override), [Hidden, Clip]);
    assert_eq!(overflow(&tree, shorthand_wins), [Hidden, Hidden]);
    assert_eq!(overflow(&tree, later_axis), [Hidden, Visible]);
    assert_eq!(overflow(&tree, hover_axis), [Visible, Clip]);

    tree.set_pseudo_state(hover_axis, PseudoState::HOVERED, false);
    mounted.flush(&mut tree, &mut store).unwrap();
    assert_eq!(overflow(&tree, hover_axis), [Hidden, Clip]);

    assert!(store.set_typed(horizontal, "visible".into()));
    assert!(store.set_typed(mode, "scroll".into()));
    store.flush(&mut tree);
    assert_eq!(overflow(&tree, axis_override), [Visible, Clip]);
    assert_eq!(overflow(&tree, shorthand_wins), [Scroll, Scroll]);
    assert_eq!(overflow(&tree, later_axis), [Scroll, Visible]);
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
            text "0123456789" id=content width=80 height=30 max-height="6rem" aspect-ratio="{ratio}" cursor="{cursor}" overscroll-behavior="{overscroll}" line-height="18px" letter-spacing="-0.25px" tabular-nums=#true max-lines="{lines}"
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
    layout_tree_with_text(
        &mut tree,
        ViewportMetrics::new((500.0, 400.0)),
        &mut text,
        1.0,
    );
    let input = PointerPhase::Move([5.0, 5.0]).at(PointerId::Mouse, [5.0, 5.0]);
    assert_eq!(
        tree.dispatch_input(root, input).cursor,
        CursorIcon::EwResize
    );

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
    assert_eq!(tree.cursor_icon(), CursorIcon::Pointer);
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
    layout_tree_with_text(
        &mut tree,
        ViewportMetrics::new((240.0, 120.0)),
        &mut text,
        1.0,
    );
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
