use fret_core::layout::{
    AvailableSpace, Display, FlexDirection, LayoutPass, Length, Size, ViewportMetrics,
};
use fret_core::paint::{PaintCache, extract_draw_list};
use fret_core::text::{ResolvedTextStyle, TextLayoutCache};
use fret_core::{NodeKind, NodeStyle, UiTree, UiValue};
use fret_render::{Color, DrawCmd, DrawList, Rect};

fn fixed(width: f32, height: f32) -> NodeStyle {
    NodeStyle::default().with(|style| {
        style.width = Length::Px(width);
        style.height = Length::Px(height);
        style.flex_shrink = 0.0;
    })
}

fn pass<'a>() -> LayoutPass<'a> {
    LayoutPass::new(ViewportMetrics::new([400.0, 200.0]))
}

#[test]
fn contents_splices_nested_groups_in_flex_and_grid_without_reparenting() {
    assert!(size_of::<NodeKind>() <= 48);
    for display in [Display::Flex, Display::Grid] {
        let mut tree = UiTree::new();
        let mut style = fixed(125.0, 40.0);
        style.display = display;
        style.gap = Length::Px(5.0);
        assert!(style.apply_property("grid-template-columns", &UiValue::from("20px 20px 20px")));
        let root = tree.spawn(NodeKind::Box, style);
        let before = tree
            .spawn_child(root, NodeKind::Box, fixed(20.0, 20.0))
            .unwrap();
        let mut group_style = fixed(80.0, 30.0);
        assert!(group_style.apply_property("display", &UiValue::from("contents")));
        group_style.background = Color::WHITE;
        group_style.clip_children = true;
        let group = tree
            .spawn_child(root, NodeKind::Box, group_style.clone())
            .unwrap();
        let nested = tree.spawn_child(group, NodeKind::Box, group_style).unwrap();
        let child = tree
            .spawn_child(
                nested,
                NodeKind::Box,
                fixed(20.0, 20.0).with(|style| {
                    style.background = Color::BLACK;
                }),
            )
            .unwrap();
        let after = tree
            .spawn_child(root, NodeKind::Box, fixed(20.0, 20.0))
            .unwrap();

        tree.layout(pass());
        assert_eq!(tree.children(root), &[before, group, after]);
        assert_eq!(tree.parent(child), Some(nested));
        assert_eq!(tree.local_bounds(group), Some(Rect::default()));
        assert_eq!(tree.local_bounds(nested), Some(Rect::default()));
        assert_eq!(tree.box_model(group), None);
        assert_eq!(tree.bounds(child), Some(Rect::new(25.0, 0.0, 20.0, 20.0)));
        assert_eq!(tree.bounds(after), Some(Rect::new(50.0, 0.0, 20.0, 20.0)));
        assert_eq!(tree.hit_test(root, [30.0, 10.0]), Some(child));
        assert_ne!(tree.hit_test(root, [22.0, 10.0]), Some(group));
        let mut list = DrawList::new();
        extract_draw_list(
            &tree,
            root,
            &mut TextLayoutCache::new(),
            &mut PaintCache::new(),
            1.0,
            &mut list,
        );
        assert!(
            matches!(list.commands(), [DrawCmd::SdfQuad { bounds, fill, .. }]
            if *bounds == Rect::new(25.0, 0.0, 20.0, 20.0) && *fill == Color::BLACK)
        );

        tree.reorder_children(root, &[after, before, group])
            .unwrap();
        tree.layout(pass());
        assert_eq!(tree.bounds(child).unwrap().x, 50.0);
        assert_eq!(tree.hit_test(root, [55.0, 10.0]), Some(child));
        assert_eq!(tree.parent(child), Some(nested));

        tree.append_child(group, before).unwrap();
        tree.layout(pass());
        assert_eq!(tree.bounds(child).unwrap().x, 25.0);
        assert_eq!(tree.bounds(before).unwrap().x, 50.0);
        assert_eq!(tree.parent(before), Some(group));
    }
}

#[test]
fn composite_lengths_keep_the_property_basis_and_refresh_viewport_units() {
    let mut tree = UiTree::new();
    let root = tree.spawn(
        NodeKind::Box,
        fixed(200.0, 100.0).with(|style| {
            style.flex_direction = FlexDirection::Column;
        }),
    );
    let mut style = fixed(0.0, 10.0);
    assert!(style.apply_property("width", &UiValue::from("100% - 24px")));
    let wide = tree
        .spawn_child(root, NodeKind::Box, style.clone())
        .unwrap();
    assert!(style.apply_property("width", &UiValue::from("min(100% - 16px, 420px)")));
    let capped = tree
        .spawn_child(root, NodeKind::Box, style.clone())
        .unwrap();
    assert!(style.apply_property(
        "width",
        &UiValue::from("clamp(50px, max(20px, 25% + 1rem + 2vw + 3vh + 1vmin + 1vmax), 120px)"),
    ));
    let mixed = tree.spawn_child(root, NodeKind::Box, style).unwrap();

    tree.layout(pass());
    assert_eq!(tree.bounds(wide).unwrap().width, 176.0);
    assert_eq!(tree.bounds(capped).unwrap().width, 184.0);
    assert_eq!(tree.bounds(mixed).unwrap().width, 86.0);
    let mut metrics = ViewportMetrics::new([300.0, 100.0]);
    metrics.root_font_size = 24.0;
    tree.layout(LayoutPass::new(metrics));
    assert_eq!(tree.bounds(mixed).unwrap().width, 87.0);
}

#[test]
fn inverted_composite_clamp_has_a_finite_fault_fallback() {
    let mut style = fixed(0.0, 10.0);
    assert!(style.apply_property("width", &UiValue::from("clamp(50px, 10px, 20px)")));
    let mut tree = UiTree::new();
    let root = tree.spawn(NodeKind::Box, style);
    tree.layout(pass());
    assert_eq!(tree.bounds(root).unwrap().width, 0.0);
}

#[test]
fn composite_lengths_reject_dimension_changing_operations() {
    let mut style = NodeStyle::default();
    for invalid in [
        "calc(25% + 2)",
        "min(16px, 2)",
        "clamp(0px, 1, 20px)",
        "calc(2rem * 10vw)",
        "calc(2 / 10px)",
    ] {
        assert!(
            !style.apply_property("width", &UiValue::from(invalid)),
            "{invalid}"
        );
    }
    assert!(style.apply_property("width", &UiValue::from("calc(2 * (25% + 1rem) / 4)")));
}

#[test]
fn composite_grid_tracks_use_the_corresponding_axis_for_percentages() {
    let mut tree = UiTree::new();
    let mut style = fixed(200.0, 100.0);
    style.display = Display::Grid;
    assert!(style.apply_property(
        "grid-template-columns",
        &UiValue::from("minmax(min(25% + 1rem, 80px), max(10vw, 40%))"),
    ));
    assert!(style.apply_property(
        "grid-template-rows",
        &UiValue::from("clamp(20px, 50% - 5px, 60px)"),
    ));
    let root = tree.spawn(NodeKind::Box, style);
    let child = tree
        .spawn_child(root, NodeKind::Box, NodeStyle::default())
        .unwrap();
    tree.layout(pass());
    assert_eq!(tree.bounds(child), Some(Rect::new(0.0, 0.0, 80.0, 45.0)));
}

#[test]
fn overflow_auto_converges_across_the_one_pixel_boundary() {
    let mut style = fixed(100.0, 100.0);
    style.flex_direction = FlexDirection::Column;
    assert!(style.apply_property("overflow-y", &UiValue::from("auto")));
    let mut tree = UiTree::new();
    let root = tree.spawn(NodeKind::Box, style);
    let child = tree
        .spawn_child(
            root,
            NodeKind::Box,
            NodeStyle::default().with(|style| {
                style.flex_shrink = 0.0;
            }),
        )
        .unwrap();
    for (iteration, step) in (-4..=4).chain((-4..4).rev()).enumerate() {
        let mut widths = Vec::new();
        let mut measure = |id,
                           _: &NodeKind,
                           _: ResolvedTextStyle<'_>,
                           _: Size<Option<f32>>,
                           available: Size<AvailableSpace>| {
            assert_eq!(id, child);
            let width = available.width.into_option().unwrap_or(100.0);
            if !widths.contains(&width) {
                widths.push(width);
            }
            Size {
                width,
                height: 100.0 + step as f32 * 0.5 - if width < 100.0 { 1.0 } else { 0.0 },
            }
        };
        tree.mark_dirty(child, fret_core::DirtyFlags::LAYOUT);
        tree.layout(pass().with_measure(&mut measure));
        let bounds = tree.content_bounds(root).unwrap();
        assert!(widths.len() <= 2, "{widths:?}");
        if iteration == 5 {
            assert_eq!(widths, [100.0, 88.0]);
            assert_eq!(bounds.width, 88.0);
            assert_eq!(tree.scroll_limit(root)[1], 0.0);
        }
        if step == 4 {
            assert_eq!(bounds.width, 88.0);
            assert_eq!(tree.scroll_limit(root)[1], 1.0);
        }
        if step == -4 {
            assert_eq!(bounds.width, 100.0);
        }
        assert!(!tree.needs_layout(&pass()));
        tree.layout(pass());
        assert_eq!(tree.content_bounds(root), Some(bounds));
    }
}
