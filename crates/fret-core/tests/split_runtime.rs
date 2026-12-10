use allocation_counter::measure;
use fret_core::{
    Direction, NodeId, NodeKind, NodeStyle, UiTree,
    layout::{
        Display, EdgeInsets, FlexDirection, GridTrack, LayoutPass, Length, Overflow, ScrollMode,
        ViewportMetrics,
    },
    runtime::{LayoutNodeFlags, SplitScopeConfig},
};

fn scope(ratio: f32) -> SplitScopeConfig {
    SplitScopeConfig {
        ratio,
        min_split: 0.0,
        max_split: f32::INFINITY,
        min_field: 0.0,
        leaf_min: 0.0,
    }
}

fn layout(tree: &mut UiTree) {
    tree.layout(LayoutPass::new(ViewportMetrics::new([400.0, 160.0])));
}

fn child(tree: &mut UiTree, parent: NodeId, edit: impl FnOnce(&mut NodeStyle)) -> NodeId {
    tree.spawn_child(parent, NodeKind::Box, NodeStyle::default().with(edit))
        .unwrap()
}

#[test]
fn fixed_prefix_crosses_contents_and_mirrors_at_logical_inline_start() {
    let mut tree = UiTree::new();
    let root = tree.spawn(
        NodeKind::Box,
        NodeStyle::default().with(|style| {
            style.flex_direction = FlexDirection::Column;
            style.width = Length::Px(300.0);
            style.height = Length::Px(100.0);
            style.padding.start = Length::Px(12.0);
            style.padding.end = Length::Px(8.0);
            style.border_width = 2.0;
            style.overflow_y = Overflow::Scroll;
            style.scroll_mode = ScrollMode::Reserve;
        }),
    );
    let bridge = child(&mut tree, root, |style| style.display = Display::Contents);
    let row = child(&mut tree, bridge, |style| {
        style.margin.start = Length::Px(7.0);
        style.padding.start = Length::Px(5.0);
        style.border_width = 2.0;
        style.gap = Length::Px(8.0);
    });
    let hidden = child(&mut tree, row, |style| style.display = Display::None);
    child(&mut tree, hidden, |style| style.width = Length::Px(150.0));
    let prefix = child(&mut tree, row, |style| style.display = Display::Contents);
    let first = child(&mut tree, prefix, |style| {
        style.width = Length::Px(10.0);
        style.min_width = Length::Px(12.0);
        style.max_width = Length::Px(14.0);
        style.padding = EdgeInsets {
            start: Length::Px(8.0),
            end: Length::Px(8.0),
            ..EdgeInsets::ZERO
        };
        style.border_width = 2.0;
        style.margin.start = Length::Px(3.0);
        style.margin.end = Length::Px(2.0);
        style.flex_shrink = 0.0;
    });
    let second = child(&mut tree, row, |style| {
        style.width = Length::Vw(10.0);
        style.max_width = Length::Px(33.0);
        style.margin.start = Length::Px(4.0);
        style.flex_shrink = 0.0;
    });
    let bridge = child(&mut tree, row, |style| {
        style.display = Display::Contents;
        style.padding.start = Length::Px(50.0);
    });
    let lead = child(&mut tree, bridge, |style| {
        style.margin.start = Length::Px(4.0);
        style.height = Length::Px(20.0);
    });
    tree.set_split_scope(root, Some(scope(0.5))).unwrap();
    tree.set_split_lead(lead, true).unwrap();

    for direction in [Direction::Ltr, Direction::Rtl] {
        tree.set_root_language(direction, None);
        layout(&mut tree);
        let root = tree.bounds(root).unwrap();
        let lead = tree.bounds(lead).unwrap();
        let end = if direction.is_rtl() {
            root.x + root.width - lead.x
        } else {
            lead.x + lead.width - root.x
        };
        assert_eq!(tree.bounds(first).unwrap().width, 20.0);
        assert_eq!(tree.bounds(second).unwrap().width, 33.0);
        // Content width is 264. The row insets, sibling outer widths, gaps, and
        // lead margin consume 14 + 25 + 37 + 16 + 4 of the 132-pixel split.
        assert_eq!(lead.width, 36.0);
        assert_eq!(end, 146.0);
    }
}

#[test]
fn grid_tracks_see_the_split_lead_before_measuring_children() {
    let mut tree = UiTree::new();
    let root = tree.spawn(
        NodeKind::Box,
        NodeStyle::default().with(|style| {
            style.display = Display::Grid;
            style.width = Length::Px(240.0);
            style.height = Length::Px(40.0);
            style.grid_template_columns = vec![GridTrack::length(Length::Auto), GridTrack::fr(1.0)];
        }),
    );
    let bridge = child(&mut tree, root, |style| style.display = Display::Contents);
    let lead = child(&mut tree, bridge, |style| style.width = Length::Px(1.0));
    let field = child(&mut tree, root, |_| {});
    tree.set_split_scope(root, Some(scope(0.5))).unwrap();
    tree.set_split_lead(lead, true).unwrap();
    layout(&mut tree);
    assert_eq!(tree.bounds(lead).unwrap().width, 120.0);
    assert_eq!(tree.bounds(field).unwrap().x, 120.0);
    assert_eq!(tree.bounds(field).unwrap().width, 120.0);
}

#[test]
fn moving_a_contents_bridge_and_removing_a_scope_reset_projected_widths() {
    let mut tree = UiTree::new();
    let scoped = tree.spawn(
        NodeKind::Box,
        NodeStyle::default().with(|style| {
            style.flex_direction = FlexDirection::Column;
            style.width = Length::Px(200.0);
        }),
    );
    let independent = tree.spawn(
        NodeKind::Box,
        NodeStyle::default().with(|style| {
            style.flex_direction = FlexDirection::Column;
            style.width = Length::Px(160.0);
        }),
    );
    let nested = child(&mut tree, scoped, |style| {
        style.flex_direction = FlexDirection::Column;
        style.width = Length::Px(80.0);
    });
    let bridge = child(&mut tree, nested, |style| style.display = Display::Contents);
    let lead = child(&mut tree, bridge, |style| style.width = Length::Px(13.0));
    tree.set_split_scope(scoped, Some(scope(0.5))).unwrap();
    tree.set_split_scope(nested, Some(scope(0.25))).unwrap();
    tree.set_split_lead(lead, true).unwrap();
    layout(&mut tree);
    assert_eq!(tree.bounds(lead).unwrap().width, 20.0);

    tree.append_child(independent, bridge).unwrap();
    layout(&mut tree);
    assert_eq!(tree.bounds(lead).unwrap().width, 13.0);
    tree.append_child(scoped, bridge).unwrap();
    layout(&mut tree);
    assert_eq!(tree.bounds(lead).unwrap().width, 100.0);

    tree.set_split_scope(scoped, None).unwrap();
    layout(&mut tree);
    assert_eq!(tree.bounds(lead).unwrap().width, 13.0);
    tree.set_split_scope(scoped, Some(scope(0.5))).unwrap();
    tree.set_split_lead(lead, false).unwrap();
    layout(&mut tree);
    assert_eq!(tree.bounds(lead).unwrap().width, 13.0);
}

#[test]
fn detached_split_lead_uses_its_declared_width_as_a_layout_root() {
    let mut tree = UiTree::new();
    let root = tree.spawn(
        NodeKind::Box,
        NodeStyle::default().with(|style| style.width = Length::Px(200.0)),
    );
    let lead = child(&mut tree, root, |style| style.width = Length::Px(13.0));
    tree.set_split_scope(root, Some(scope(0.5))).unwrap();
    tree.set_split_lead(lead, true).unwrap();
    layout(&mut tree);
    assert_eq!(tree.bounds(lead).unwrap().width, 100.0);

    tree.detach_subtree(lead).unwrap();
    layout(&mut tree);
    assert_eq!(tree.bounds(lead).unwrap().width, 13.0);

    tree.append_child(root, lead).unwrap();
    layout(&mut tree);
    assert_eq!(tree.bounds(lead).unwrap().width, 100.0);
}

#[test]
fn nested_contents_split_counts_follow_late_leads_and_reparenting() {
    let mut tree = UiTree::new();
    let scoped = tree.spawn(
        NodeKind::Box,
        NodeStyle::default().with(|style| {
            style.flex_direction = FlexDirection::Column;
            style.width = Length::Px(200.0);
        }),
    );
    let independent = tree.spawn(
        NodeKind::Box,
        NodeStyle::default().with(|style| {
            style.flex_direction = FlexDirection::Column;
            style.width = Length::Px(160.0);
        }),
    );
    let first_bridge = child(&mut tree, scoped, |style| style.display = Display::Contents);
    let first_nested = child(&mut tree, first_bridge, |style| {
        style.display = Display::Contents
    });
    tree.set_split_scope(scoped, Some(scope(0.5))).unwrap();
    layout(&mut tree);

    assert!(
        !tree
            .node_layout_flags(scoped)
            .contains(LayoutNodeFlags::SUBTREE_HAS_SPLIT_LEAD)
    );
    let second_bridge = child(&mut tree, scoped, |style| style.display = Display::Contents);
    let second_nested = child(&mut tree, second_bridge, |style| {
        style.display = Display::Contents
    });
    let first_lead = child(&mut tree, first_nested, |style| {
        style.width = Length::Px(13.0)
    });
    let second_lead = child(&mut tree, second_nested, |style| {
        style.width = Length::Px(17.0)
    });
    tree.set_split_lead(first_lead, true).unwrap();
    tree.set_split_lead(second_lead, true).unwrap();
    layout(&mut tree);
    assert_eq!(tree.bounds(first_lead).unwrap().width, 100.0);
    assert_eq!(tree.bounds(second_lead).unwrap().width, 100.0);
    assert!(
        tree.node_layout_flags(scoped)
            .contains(LayoutNodeFlags::HAS_DIRECT_SPLIT_LEAD)
    );
    assert!(
        tree.node_layout_flags(second_bridge)
            .contains(LayoutNodeFlags::SUBTREE_HAS_SPLIT_LEAD)
    );
    assert!(
        tree.node_layout_flags(second_nested)
            .contains(LayoutNodeFlags::SUBTREE_HAS_SPLIT_LEAD)
    );
    assert!(
        tree.node_layout_flags(second_lead)
            .contains(LayoutNodeFlags::IS_SPLIT_LEAD)
    );

    tree.append_child(first_nested, second_lead).unwrap();
    layout(&mut tree);
    assert_eq!(tree.bounds(first_lead).unwrap().width, 100.0);
    assert_eq!(tree.bounds(second_lead).unwrap().width, 100.0);
    assert!(
        !tree
            .node_layout_flags(second_bridge)
            .contains(LayoutNodeFlags::SUBTREE_HAS_SPLIT_LEAD)
    );
    assert!(
        tree.node_layout_flags(first_bridge)
            .contains(LayoutNodeFlags::SUBTREE_HAS_SPLIT_LEAD)
    );
    assert!(tree.remove_subtree(second_bridge));
    layout(&mut tree);
    assert!(
        tree.node_layout_flags(scoped)
            .contains(LayoutNodeFlags::HAS_DIRECT_SPLIT_LEAD)
    );

    tree.append_child(independent, first_bridge).unwrap();
    layout(&mut tree);
    assert_eq!(tree.bounds(first_lead).unwrap().width, 13.0);
    assert_eq!(tree.bounds(second_lead).unwrap().width, 17.0);
    assert!(
        !tree
            .node_layout_flags(scoped)
            .contains(LayoutNodeFlags::HAS_DIRECT_SPLIT_LEAD)
    );
    assert!(
        tree.node_layout_flags(independent)
            .contains(LayoutNodeFlags::HAS_DIRECT_SPLIT_LEAD)
    );

    tree.append_child(scoped, first_bridge).unwrap();
    layout(&mut tree);
    assert_eq!(tree.bounds(first_lead).unwrap().width, 100.0);
    assert_eq!(tree.bounds(second_lead).unwrap().width, 100.0);
    tree.set_split_lead(second_lead, false).unwrap();
    layout(&mut tree);
    assert_eq!(tree.bounds(first_lead).unwrap().width, 100.0);
    assert_eq!(tree.bounds(second_lead).unwrap().width, 17.0);
    assert!(
        tree.node_layout_flags(scoped)
            .contains(LayoutNodeFlags::HAS_DIRECT_SPLIT_LEAD)
    );
    tree.set_split_lead(first_lead, false).unwrap();
    layout(&mut tree);
    assert_eq!(tree.bounds(first_lead).unwrap().width, 13.0);
    assert!(
        !tree
            .node_layout_flags(scoped)
            .contains(LayoutNodeFlags::SUBTREE_HAS_SPLIT_LEAD)
    );
    assert!(
        !tree
            .node_layout_flags(first_bridge)
            .contains(LayoutNodeFlags::SUBTREE_HAS_SPLIT_LEAD)
    );
    assert!(
        !tree
            .node_layout_flags(first_lead)
            .contains(LayoutNodeFlags::IS_SPLIT_LEAD)
    );
}

#[test]
fn unchanged_split_tree_keeps_geometry_and_allocates_nothing() {
    let mut tree = UiTree::new();
    let root = tree.spawn(
        NodeKind::Box,
        NodeStyle::default().with(|style| {
            style.height = Length::Px(30.0);
        }),
    );
    let lead = child(&mut tree, root, |style| style.height = Length::Px(20.0));
    let config = scope(0.5);
    tree.set_split_scope(root, Some(config)).unwrap();
    tree.set_split_lead(lead, true).unwrap();
    layout(&mut tree);
    let expected = tree.bounds(lead).unwrap();
    assert_eq!(expected.width, 200.0);
    let revision = tree.settled_layout_revision();
    let allocations = measure(|| {
        for _ in 0..120 {
            tree.set_split_scope(root, Some(config)).unwrap();
            tree.set_split_lead(lead, true).unwrap();
            layout(&mut tree);
        }
    });
    assert_eq!(allocations.count_total, 0);
    assert_eq!(tree.bounds(lead), Some(expected));
    assert_eq!(tree.settled_layout_revision(), revision);
}
