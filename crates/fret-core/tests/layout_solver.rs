use allocation_counter::measure;
use fret_core::behaviors::{
    FallbackStrategy, FloatingSpec, Layer, LayerKind, OpenPresentation, OpeningId,
    PlacementPipeline, PlacementSide, PlacementSize, PlacementStatus, PlacementStep,
    PlacementTarget, PortalClip, PortalModal, PresentationUpdate,
};
use fret_core::input::SeatId;
use fret_core::layout::{
    AlignItems, AnchorPlacement, AnchorPlacementSpec, AvailableSpace, AxisSizing,
    ContainerBreakpoint, ContainerComparison, ContainerPredicate, ContainerQueryLayout,
    ContainerQueryRule, ContainerQueryScope, ContainerTopology, DisplayMode, EdgeInsets, GridTrack,
    LayoutAxis, LayoutDirection, LayoutPass, Length, Overflow, RootSizing, Size, ViewportMetrics,
};
use fret_core::paint::{PaintCache, extract_draw_list};
use fret_core::runtime::{
    AUTO_TRACK_SLICE, CLAMPED_FIT_TRACK_SLICE, MINMAX_ZERO_FR1_TRACK_SLICE, SplitScopeConfig,
    single_cell_track,
};
use fret_core::semantics::{SemanticsFlags, SemanticsNode, SemanticsRole};
use fret_core::text::{ResolvedTextStyle, TextLayoutCache};
use fret_core::{Direction, NodeId, NodeKind, NodeStyle, Transform2d, TreeError, UiTree, UiValue};
use fret_render::{Color, Corners, DrawCmd, DrawList, Rect, SurfaceMapping};

use AxisSizing::{Auto, Fill, Fit, Fixed, Fr, Percent};
use ContainerTopology::{Col, Flow, Frame, Grid, Row, Stack};
use Length::Px;

fn topology(topology: ContainerTopology, w: AxisSizing, h: AxisSizing) -> NodeStyle {
    NodeStyle::default().with(|style| {
        style.topology = Some(topology);
        style.w = Some(w);
        style.h = Some(h);
    })
}

fn fixed(w: f32, h: f32) -> NodeStyle {
    NodeStyle::default().with(|style| {
        style.w = Some(Fixed(Px(w)));
        style.h = Some(Fixed(Px(h)));
    })
}

fn child(tree: &mut UiTree, parent: NodeId, style: NodeStyle) -> NodeId {
    tree.spawn_child(parent, NodeKind::Box, style).unwrap()
}

fn pass<'a>(w: f32, h: f32) -> LayoutPass<'a> {
    LayoutPass::new(ViewportMetrics::new([w, h]))
}

fn geometry(tree: &UiTree, id: NodeId) -> Rect {
    tree.bounds(id).unwrap()
}

fn bottom_start_floating(target: PlacementTarget, steps: &[PlacementStep]) -> FloatingSpec {
    FloatingSpec {
        pipeline: PlacementPipeline::try_from_steps(steps).unwrap(),
        ..FloatingSpec::new(target, AnchorPlacement::BottomStart)
    }
}

fn query(
    comparison: ContainerComparison,
    threshold: f32,
    target: NodeId,
    layout: ContainerQueryLayout,
) -> ContainerQueryScope {
    ContainerQueryScope {
        breakpoints: vec![ContainerBreakpoint {
            predicate: ContainerPredicate {
                axis: LayoutAxis::X,
                comparison,
                threshold,
            },
            and: None,
        }],
        rules: vec![ContainerQueryRule {
            breakpoint: 0,
            priority: 0,
            target,
            layout,
        }],
    }
}

#[test]
fn row_col_and_both_flow_axes_place_children_with_logical_gaps() {
    for (kind, axis, expected) in [
        (Row, LayoutAxis::Y, [[0., 0.], [35., 0.], [70., 0.]]),
        (Col, LayoutAxis::X, [[0., 0.], [0., 35.], [0., 70.]]),
        (Flow, LayoutAxis::X, [[0., 0.], [35., 0.], [0., 35.]]),
        (Flow, LayoutAxis::Y, [[0., 0.], [0., 35.], [35., 0.]]),
    ] {
        let mut tree = UiTree::new();
        let container = tree.spawn(
            NodeKind::Box,
            topology(kind, Fixed(Px(65.)), Fixed(Px(65.))).with(|style| {
                style.flow_axis = axis;
                style.gap = Px(5.);
                style.align_content = Some(fret_core::layout::AlignContent::START);
            }),
        );
        let children = [(); 3].map(|()| child(&mut tree, container, fixed(30., 30.)));
        tree.layout(pass(200., 200.));
        for (node, [x, y]) in children.into_iter().zip(expected) {
            assert_eq!(
                geometry(&tree, node),
                Rect::new(x, y, 30., 30.),
                "{kind:?} {axis:?}"
            );
        }
    }
}

#[test]
fn grid_places_explicit_tracks_and_hoists_contents() {
    let mut tree = UiTree::new();
    let root = tree.spawn(
        NodeKind::Box,
        topology(Grid, Fixed(Px(140.)), Fixed(Px(60.))).with(|style| {
            style.grid_template_columns = vec![GridTrack::length(Px(40.)), GridTrack::fr(1.)];
            style.grid_template_rows = vec![GridTrack::length(Px(60.))];
            style.column_gap = Some(Px(5.));
        }),
    );
    let fragment = child(
        &mut tree,
        root,
        fixed(500., 500.).with(|style| style.display_mode = DisplayMode::Contents),
    );
    let first = child(&mut tree, fragment, fixed(20., 20.));
    let second = child(
        &mut tree,
        fragment,
        NodeStyle::default().with(|style| {
            style.w = Some(Fr(1.));
            style.h = Some(Fill);
            assert!(style.apply_property("grid-column", &UiValue::I64(2)));
            assert!(style.apply_property("grid-row", &UiValue::I64(1)));
        }),
    );
    tree.layout(pass(140., 60.));
    assert_eq!(geometry(&tree, first), Rect::new(0., 0., 20., 20.));
    assert_eq!(geometry(&tree, second), Rect::new(45., 0., 95., 60.));
    assert!(tree.layout_box_model(fragment).is_none());
}

#[test]
fn fractional_grid_tracks_keep_zero_minima_and_supply_automatic_slots() {
    let mut tree = UiTree::new();
    let root = tree.spawn(
        NodeKind::Box,
        topology(Grid, Fixed(Px(120.)), Fixed(Px(40.))).with(|style| {
            style.grid_template_columns = vec![GridTrack::fr(1.); 2];
            style.grid_template_rows = vec![GridTrack::length(Px(40.))];
        }),
    );
    let overflowing = child(&mut tree, root, fixed(130., 20.));
    let slot = child(
        &mut tree,
        root,
        topology(Row, Percent(100.), Fixed(Px(20.))),
    );
    let item = child(&mut tree, slot, fixed(5., 10.));
    tree.set_container_query_scope(
        slot,
        Some(ContainerQueryScope {
            breakpoints: vec![ContainerBreakpoint {
                predicate: ContainerPredicate {
                    axis: LayoutAxis::X,
                    comparison: ContainerComparison::AtLeast,
                    threshold: 60.,
                },
                and: None,
            }],
            rules: vec![ContainerQueryRule {
                breakpoint: 0,
                priority: 0,
                target: item,
                layout: ContainerQueryLayout {
                    w: Some(Fixed(Px(18.))),
                    ..ContainerQueryLayout::default()
                },
            }],
        }),
    )
    .unwrap();
    tree.layout(pass(120., 40.));
    assert_eq!(geometry(&tree, overflowing).width, 130.);
    assert_eq!(geometry(&tree, slot), Rect::new(60., 0., 60., 20.));
    assert_eq!(tree.container_query_matches(slot), Some(1));
    assert_eq!(geometry(&tree, item).width, 18.);
}

#[test]
fn hidden_and_exiting_grid_items_do_not_consume_definite_slots() {
    for exiting in [false, true] {
        let mut tree = UiTree::new();
        let grid = tree.spawn(
            NodeKind::Box,
            topology(Grid, Fixed(Px(100.)), Fixed(Px(40.))).with(|style| {
                style.grid_template_columns = vec![GridTrack::length(Px(100.))];
                style.grid_template_rows = vec![GridTrack::length(Px(40.))];
            }),
        );
        let fragment = child(
            &mut tree,
            grid,
            NodeStyle::default().with(|style| style.display_mode = DisplayMode::Contents),
        );
        let host = child(
            &mut tree,
            fragment,
            topology(Row, Percent(100.), Fixed(Px(20.))),
        );
        let item = child(&mut tree, host, fixed(10., 10.));
        let other = child(
            &mut tree,
            fragment,
            fixed(20., 10.).with(|style| {
                if !exiting {
                    style.display_mode = DisplayMode::None;
                }
                assert!(style.apply_property("grid-column", &UiValue::I64(3)));
                assert!(style.apply_property("grid-row", &UiValue::I64(2)));
            }),
        );
        if exiting {
            tree.layout(pass(100., 40.));
            assert!(tree.reserve_exit_snapshots(1));
            tree.begin_exit_snapshot(other, 1).unwrap();
        }
        tree.set_container_query_scope(
            host,
            Some(query(
                ContainerComparison::AtLeast,
                100.,
                item,
                ContainerQueryLayout {
                    w: Some(Fixed(Px(25.))),
                    ..ContainerQueryLayout::default()
                },
            )),
        )
        .unwrap();
        tree.layout(pass(100., 40.));
        assert_eq!(geometry(&tree, host).width, 100.);
        assert_eq!(
            tree.container_query_matches(host),
            Some(1),
            "exiting={exiting}"
        );
        assert_eq!(geometry(&tree, item).width, 25.);
    }
}

#[test]
fn stack_and_frame_use_the_four_single_cell_tracks() {
    for kind in [Stack, Frame] {
        for (w, track, expected) in [
            (Fit, AUTO_TRACK_SLICE, 40.),
            (
                AxisSizing::BoundedFit {
                    min: Px(0.),
                    max: Some(Px(28.)),
                },
                CLAMPED_FIT_TRACK_SLICE,
                28.,
            ),
            (Fixed(Px(55.)), MINMAX_ZERO_FR1_TRACK_SLICE, 55.),
            (Fill, MINMAX_ZERO_FR1_TRACK_SLICE, 140.),
        ] {
            let mut tree = UiTree::new();
            let root = tree.spawn(NodeKind::Box, topology(kind, w, Fixed(Px(30.))));
            let item = child(
                &mut tree,
                root,
                NodeStyle::default().with(|style| {
                    style.w = Some(Fill);
                    style.h = Some(Fixed(Px(12.)));
                }),
            );
            let mut measure =
                |_, _: &NodeKind, _: ResolvedTextStyle<'_>, _, available: Size<AvailableSpace>| {
                    Size::new(available.width.into_option().unwrap_or(40.).min(40.), 12.)
                };
            tree.layout(pass(140., 60.).with_measure(&mut measure));
            assert_eq!(single_cell_track(w, true, false, false), track);
            assert_eq!(geometry(&tree, root).width, expected, "{kind:?} {w:?}");
            assert_eq!(
                geometry(&tree, item),
                Rect::new(0., 0., expected, 12.),
                "{kind:?} {w:?}"
            );
        }
    }
    let mut tree = UiTree::new();
    let root = tree.spawn(
        NodeKind::Box,
        topology(Stack, Fixed(Px(100.)), Fixed(Px(80.))),
    );
    let bottom = child(&mut tree, root, fixed(30., 25.));
    let top = child(
        &mut tree,
        root,
        fixed(22., 15.).with(|style| {
            style.justify_self = Some(AlignItems::END);
            style.align_self = Some(AlignItems::END);
            assert!(style.apply_property("grid-column", &UiValue::I64(5)));
        }),
    );
    tree.layout(pass(100., 80.));
    assert_eq!(geometry(&tree, bottom), Rect::new(0., 0., 30., 25.));
    assert_eq!(geometry(&tree, top), Rect::new(78., 65., 22., 15.));
}

#[test]
fn fixed_stack_track_aligns_to_the_box_when_another_child_overflows() {
    let mut tree = UiTree::new();
    let stack = tree.spawn(
        NodeKind::Box,
        topology(Stack, Fixed(Px(100.)), Fixed(Px(40.))),
    );
    let overflowing = child(&mut tree, stack, fixed(200., 20.));
    let aligned = child(
        &mut tree,
        stack,
        fixed(20., 20.).with(|style| {
            style.justify_self = Some(AlignItems::END);
        }),
    );
    tree.layout(pass(250., 80.));
    assert_eq!(geometry(&tree, stack).width, 100.);
    assert_eq!(geometry(&tree, overflowing).width, 200.);
    assert_eq!(geometry(&tree, aligned).x, 80.);
}

#[test]
fn display_contents_uses_one_layout_paint_hit_and_semantics_geometry() {
    let mut tree = UiTree::new();
    let root = tree.spawn(NodeKind::Box, topology(Row, Fill, Fill));
    let make = |style: &mut NodeStyle| style.background = Color::WHITE;
    let first = child(&mut tree, root, fixed(20., 20.).with(make));
    let fragment = child(
        &mut tree,
        root,
        fixed(100., 100.).with(|style| {
            style.display_mode = DisplayMode::Contents;
            style.background = Color::BLACK;
            style.padding = EdgeInsets::all(Px(40.));
        }),
    );
    let item = child(&mut tree, fragment, fixed(30., 20.).with(make));
    let hidden = child(
        &mut tree,
        fragment,
        fixed(10., 20.).with(|style| {
            style.display_mode = DisplayMode::None;
            style.background = Color::BLACK;
        }),
    );
    let last = child(&mut tree, root, fixed(25., 20.).with(make));
    for node in [item, hidden] {
        tree.node_mut(node)
            .unwrap()
            .set_semantics(Some(SemanticsNode::new(SemanticsRole::Button)))
            .unwrap();
    }
    tree.layout(pass(150., 80.));
    assert_eq!(geometry(&tree, first).x, 0.);
    assert_eq!(geometry(&tree, item).x, 20.);
    assert_eq!(geometry(&tree, last).x, 50.);
    assert_eq!(tree.hit_test(root, [30., 10.]), Some(item));
    assert!(tree.semantic_flags(hidden).contains(SemanticsFlags::HIDDEN));
    assert!(!tree.semantic_flags(item).contains(SemanticsFlags::HIDDEN));
    assert!(tree.layout_box_model(fragment).is_none());
    let mut list = DrawList::new();
    extract_draw_list(
        &tree,
        root,
        &mut TextLayoutCache::new(),
        &mut PaintCache::new(),
        1.0,
        &mut list,
    );
    assert_eq!(list.commands().len(), 3);
}

#[test]
fn reparenting_reprojects_boxes_hoisted_through_nested_contents() {
    let mut tree = UiTree::new();
    let root = tree.spawn(NodeKind::Box, topology(Col, Fill, Fill));
    let row = child(
        &mut tree,
        root,
        topology(Row, Fixed(Px(100.)), Fixed(Px(40.))),
    );
    let stack = child(
        &mut tree,
        root,
        topology(Stack, Fixed(Px(100.)), Fixed(Px(40.))),
    );
    child(&mut tree, row, fixed(10., 10.));
    child(&mut tree, stack, fixed(10., 10.));
    let contents = || NodeStyle::default().with(|s| s.display_mode = DisplayMode::Contents);
    let fragment = child(&mut tree, row, contents());
    let nested = child(&mut tree, fragment, contents());
    let moved = child(
        &mut tree,
        nested,
        fixed(20., 10.).with(|s| s.offset_x = Some(Px(13.))),
    );
    let direct = child(
        &mut tree,
        row,
        fixed(15., 10.).with(|s| s.offset_x = Some(Px(28.))),
    );

    tree.layout(pass(100., 80.));
    assert_eq!(geometry(&tree, moved), Rect::new(10., 0., 20., 10.));
    assert_eq!(geometry(&tree, direct), Rect::new(30., 0., 15., 10.));
    tree.append_child(stack, fragment).unwrap();
    tree.append_child(stack, direct).unwrap();
    tree.layout(pass(100., 80.));
    assert_eq!(geometry(&tree, moved), Rect::new(13., 40., 20., 10.));
    assert_eq!(geometry(&tree, direct), Rect::new(28., 40., 15., 10.));
    tree.append_child(row, fragment).unwrap();
    tree.append_child(row, direct).unwrap();
    tree.layout(pass(100., 80.));
    assert_eq!(geometry(&tree, moved), Rect::new(10., 0., 20., 10.));
    assert_eq!(geometry(&tree, direct), Rect::new(30., 0., 15., 10.));
}

#[test]
fn atomic_sizes_resolve_percent_calc_clamp_fill_and_weighted_fractions() {
    let mut tree = UiTree::new();
    let root = tree.spawn(NodeKind::Box, topology(Row, Fill, Fixed(Px(40.))));
    let percent = child(
        &mut tree,
        root,
        fixed(0., 20.).with(|style| style.w = Some(Percent(10.))),
    );
    let calc = child(
        &mut tree,
        root,
        fixed(0., 20.).with(|style| {
            style.w = style.calc_length("calc(10% + 12px)").map(AxisSizing::Calc);
        }),
    );
    let inverted = child(
        &mut tree,
        root,
        fixed(0., 20.).with(|style| {
            style.w = Some(AxisSizing::Clamp {
                min: Px(58.),
                value: Px(f32::NAN),
                max: Px(15.),
            });
            style.min_width = Px(300.);
        }),
    );
    let invalid = child(&mut tree, root, fixed(f32::INFINITY, f32::NEG_INFINITY));
    let a = child(
        &mut tree,
        root,
        fixed(0., 20.).with(|style| style.w = Some(Fill)),
    );
    let b = child(
        &mut tree,
        root,
        fixed(0., 20.).with(|style| style.w = Some(Fr(2.))),
    );
    let zero = child(
        &mut tree,
        root,
        fixed(0., 20.).with(|style| style.w = Some(Fr(f32::NAN))),
    );
    tree.layout(pass(300., 40.));
    for (id, expected) in [
        (percent, 30.),
        (calc, 42.),
        (inverted, 58.),
        (invalid, 0.),
        (a, 170. / 3.),
        (b, 340. / 3.),
        (zero, 0.),
    ] {
        assert!(
            (geometry(&tree, id).width - expected).abs() < 0.001,
            "{id:?}: {:?}",
            geometry(&tree, id)
        );
    }
    assert_eq!(geometry(&tree, invalid).height, 0.);
}

#[test]
fn auto_stretches_fit_hugs_and_bounded_intrinsic_probes_respect_the_border_box() {
    let mut tree = UiTree::new();
    let root = tree.spawn(
        NodeKind::Box,
        topology(Col, Fixed(Px(100.)), Fit).with(|style| style.align_items = AlignItems::STRETCH),
    );
    let a = child(
        &mut tree,
        root,
        fixed(0., 8.).with(|style| style.w = Some(Auto)),
    );
    let b = child(
        &mut tree,
        root,
        fixed(0., 8.).with(|style| style.w = Some(Fit)),
    );
    let capped = tree.spawn(
        NodeKind::Box,
        topology(
            Frame,
            AxisSizing::BoundedFit {
                min: Px(50.),
                max: Some(Px(30.)),
            },
            Fit,
        )
        .with(|style| {
            style.padding = EdgeInsets::all(Px(5.));
            style.margin = EdgeInsets::all(Px(7.));
        }),
    );
    let mut measured_fit =
        |id, _: &NodeKind, _: ResolvedTextStyle<'_>, _, available: Size<AvailableSpace>| {
            if id == capped {
                assert_eq!(available.width, AvailableSpace::Definite(40.));
            }
            Size::new(22., 8.)
        };
    tree.layout(pass(180., 100.).with_measure(&mut measured_fit));
    assert_eq!(geometry(&tree, a).width, 100.);
    assert_eq!(geometry(&tree, b).width, 22.);
    assert_eq!(geometry(&tree, capped).width, 50.);
    tree.node_mut(root)
        .unwrap()
        .edit_style(|style| style.align_items = AlignItems::END)
        .unwrap();
    tree.layout(pass(180., 100.).with_measure(&mut measured_fit));
    assert_eq!(geometry(&tree, a).x, 78.);
    assert_eq!(geometry(&tree, b).x, 78.);
    let mut intrinsic =
        |_, _: &NodeKind, _: ResolvedTextStyle<'_>, _, space: Size<AvailableSpace>| {
            assert_eq!(space.width, AvailableSpace::MaxContent);
            Size::new(260., 10.)
        };
    let unbounded = tree.spawn(NodeKind::Box, topology(Frame, Fit, Fit));
    tree.layout(
        pass(180., 100.)
            .for_root(
                unbounded,
                fret_core::layout::RootSizing::Intrinsic { max: None },
            )
            .with_measure(&mut intrinsic),
    );
    assert_eq!(geometry(&tree, unbounded).width, 260.);
}

#[test]
fn revealing_a_node_projects_against_the_current_effective_parent() {
    let mut tree = UiTree::new();
    let root = tree.spawn(
        NodeKind::Box,
        topology(Stack, Fill, Fixed(Px(60.))).with(|style| {
            style.justify_items = Some(AlignItems::STRETCH);
        }),
    );
    let wrapper = child(
        &mut tree,
        root,
        NodeStyle::default().with(|style| style.display_mode = DisplayMode::Contents),
    );
    let item = child(
        &mut tree,
        wrapper,
        topology(Frame, Auto, Fixed(Px(12.))).with(|style| {
            style.display_mode = DisplayMode::None;
        }),
    );
    child(&mut tree, item, fixed(24., 12.));
    tree.layout(pass(120., 60.));
    assert_eq!(geometry(&tree, item).width, 0.);
    tree.node_mut(root)
        .unwrap()
        .edit_style(|style| {
            style.topology = Some(Row);
            style.align_items = AlignItems::END;
        })
        .unwrap();
    tree.layout(pass(120., 60.));
    tree.node_mut(item)
        .unwrap()
        .edit_style(|style| style.display_mode = DisplayMode::Auto)
        .unwrap();
    tree.layout(pass(120., 60.));
    assert_eq!(geometry(&tree, item), Rect::new(0., 48., 24., 12.));
}

#[test]
fn aspect_ratio_padding_floor_never_inflates_the_external_dimension() {
    for parent in [Row, Grid, Stack, Frame] {
        let mut tree = UiTree::new();
        let root = tree.spawn(NodeKind::Box, topology(parent, Fit, Fit));
        let child = child(
            &mut tree,
            root,
            topology(Frame, Fixed(Px(80.)), Auto).with(|style| {
                style.aspect_ratio = Some(2.);
                style.padding = EdgeInsets {
                    top: Px(30.),
                    bottom: Px(30.),
                    ..EdgeInsets::ZERO
                };
            }),
        );
        tree.layout(pass(300., 230.));
        assert_eq!(
            geometry(&tree, child),
            Rect::new(0., 0., 80., 60.),
            "{parent:?}"
        );
        assert_eq!(geometry(&tree, root).width, 80., "{parent:?}");
    }
    let mut tree = UiTree::new();
    let root = tree.spawn(NodeKind::Box, topology(Row, Fill, Fit));
    let preview = child(
        &mut tree,
        root,
        topology(Frame, Fr(1.), Auto).with(|style| style.aspect_ratio = Some(2.)),
    );
    tree.layout(pass(180., 240.));
    assert_eq!(geometry(&tree, preview), Rect::new(0., 0., 180., 90.));

    let root = tree.spawn(NodeKind::Box, topology(Stack, Fixed(Px(160.)), Fit));
    let preview = child(
        &mut tree,
        root,
        topology(
            Frame,
            AxisSizing::Clamp {
                min: Px(20.),
                value: Px(120.),
                max: Px(80.),
            },
            Auto,
        )
        .with(|style| style.aspect_ratio = Some(2.)),
    );
    tree.layout(pass(180., 240.));
    assert_eq!(geometry(&tree, preview), Rect::new(0., 0., 80., 40.));
}

#[test]
fn rtl_inherits_lexically_and_relative_offsets_use_the_parent_inline_axis() {
    let mut tree = UiTree::new();
    let root = tree.spawn(NodeKind::Box, topology(Stack, Fill, Fixed(Px(60.))));
    let wrapper = child(
        &mut tree,
        root,
        NodeStyle::default().with(|s| s.display_mode = DisplayMode::Contents),
    );
    let row = child(
        &mut tree,
        wrapper,
        topology(Row, Fixed(Px(80.)), Fixed(Px(40.))).with(|s| {
            s.direction = LayoutDirection::Ltr;
            s.offset_x = Some(Px(7.));
            s.offset_y = Some(Px(4.));
        }),
    );
    let a = child(&mut tree, row, fixed(20., 15.));
    let b = child(&mut tree, row, fixed(30., 15.));
    tree.layout(pass(160., 80.).with_direction(Direction::Rtl));
    assert_eq!(tree.resolved_layout_direction(wrapper), Direction::Rtl);
    assert_eq!(tree.resolved_layout_direction(a), Direction::Ltr);
    assert_eq!(geometry(&tree, row), Rect::new(73., 4., 80., 40.));
    assert_eq!(geometry(&tree, a).x, 73.);
    assert_eq!(geometry(&tree, b).x, 93.);
    tree.node_mut(row)
        .unwrap()
        .edit_style(|style| style.direction = LayoutDirection::Inherit)
        .unwrap();
    tree.layout(pass(160., 80.).with_direction(Direction::Rtl));
    assert_eq!(tree.resolved_layout_direction(b), Direction::Rtl);
    assert_eq!(geometry(&tree, a).x, 133.);
    assert_eq!(geometry(&tree, b).x, 103.);
    tree.layout(pass(160., 80.).with_direction(Direction::Ltr));
    assert_eq!(geometry(&tree, row).x, 7.);
    assert_eq!(geometry(&tree, a).x, 7.);
}

#[test]
fn scoped_and_full_layout_restore_the_requested_direction_on_shared_nodes() {
    let mut tree = UiTree::new();
    let surface = tree.spawn(NodeKind::Box, topology(Row, Fill, Fill));
    let first = child(&mut tree, surface, fixed(20., 10.));
    let second = child(&mut tree, surface, fixed(30., 10.));
    let scoped = || {
        pass(100., 60.)
            .for_root(surface, RootSizing::Surface)
            .with_direction(Direction::Ltr)
    };
    let full = || pass(100., 60.).with_direction(Direction::Rtl);
    tree.layout(scoped());
    assert_eq!([first, second].map(|id| geometry(&tree, id).x), [0., 20.]);
    tree.layout(full());
    assert_eq!([first, second].map(|id| geometry(&tree, id).x), [80., 50.]);
    assert!(tree.needs_layout(&scoped()));
    tree.layout(scoped());
    assert_eq!([first, second].map(|id| geometry(&tree, id).x), [0., 20.]);
    assert!(!tree.needs_layout(&scoped()));
    assert!(tree.needs_layout(&full()));
    tree.layout(full());
    assert_eq!([first, second].map(|id| geometry(&tree, id).x), [80., 50.]);
    assert_eq!(tree.resolved_layout_direction(first), Direction::Rtl);
    #[cfg(feature = "test-support")]
    {
        let mut text = TextLayoutCache::new();
        let live = [first, second].map(|node| (node, tree.local_bounds(node).unwrap()));
        let clean = tree.clean_layout_rects(
            Some(surface),
            ViewportMetrics::new([100., 60.]),
            &mut text,
            1.,
        );
        assert!(live.into_iter().all(|entry| clean.contains(&entry)));
    }
}

#[cfg(feature = "test-support")]
#[test]
fn clean_layout_uses_current_root_language_unless_the_surface_overrode_it() {
    for override_direction in [false, true] {
        let mut tree = UiTree::new();
        let surface = tree.spawn(NodeKind::Box, topology(Row, Fill, Fill));
        let first = child(&mut tree, surface, fixed(20., 10.));
        let _second = child(&mut tree, surface, fixed(30., 10.));
        let layout_pass = || {
            let pass = pass(100., 60.).for_root(surface, RootSizing::Surface);
            if override_direction {
                pass.with_direction(Direction::Ltr)
            } else {
                pass
            }
        };
        tree.layout(layout_pass());
        assert_eq!(geometry(&tree, first).x, 0.);

        tree.set_root_language(Direction::Rtl, None);
        let clean = tree.clean_layout_rects(
            Some(surface),
            ViewportMetrics::new([100., 60.]),
            &mut TextLayoutCache::new(),
            1.,
        );
        let (_, clean_first) = clean.into_iter().find(|(node, _)| *node == first).unwrap();
        assert_eq!(clean_first.x, if override_direction { 0. } else { 80. });
        assert_eq!(geometry(&tree, first).x, 0.);
        tree.layout(layout_pass());
        assert_eq!(tree.local_bounds(first), Some(clean_first));
    }
}

fn directional_surface_pass(surface: NodeId, direction: Direction) -> LayoutPass<'static> {
    pass(160., 100.)
        .for_root(surface, RootSizing::Surface)
        .with_direction(direction)
}

fn cross_surface_direction_fixture() -> (UiTree, NodeId, NodeId, NodeId, NodeId) {
    let mut tree = UiTree::new();
    let lexical_surface = tree.spawn(NodeKind::Box, topology(Stack, Fill, Fill));
    let presenting_surface = tree.spawn(NodeKind::Box, topology(Stack, Fill, Fill));
    let ancestor = child(&mut tree, lexical_surface, fixed(80., 40.));
    let popup = child(
        &mut tree,
        ancestor,
        topology(Row, Fixed(Px(60.)), Fixed(Px(20.))),
    );
    let first = child(&mut tree, popup, fixed(10., 10.));
    child(&mut tree, popup, fixed(20., 10.));
    let mut request =
        OpenPresentation::surface(presenting_surface, Layer::new(popup, LayerKind::Persistent));
    request.floating = Some(bottom_start_floating(
        PlacementTarget::Point([80., 30.]),
        &[],
    ));
    tree.open_presentation(request).unwrap();
    tree.layout(directional_surface_pass(lexical_surface, Direction::Ltr));
    tree.layout(directional_surface_pass(presenting_surface, Direction::Rtl));
    (tree, lexical_surface, presenting_surface, ancestor, first)
}

#[test]
fn an_explicit_direction_equal_to_the_lexical_default_reaches_the_presented_layer() {
    let (mut tree, lexical_surface, presenting_surface, ancestor, first) =
        cross_surface_direction_fixture();
    let presenting_pass = || directional_surface_pass(presenting_surface, Direction::Rtl);
    assert_eq!(tree.resolved_layout_direction(ancestor), Direction::Ltr);
    assert_eq!(tree.resolved_layout_direction(first), Direction::Rtl);
    assert_eq!(tree.local_bounds(first).map(|bounds| bounds.x), Some(50.));
    assert!(!tree.needs_layout(&presenting_pass()));

    tree.node_mut(ancestor)
        .unwrap()
        .edit_style(|style| style.direction = LayoutDirection::Ltr)
        .unwrap();
    assert!(tree.needs_layout(&presenting_pass()));
    tree.layout(directional_surface_pass(lexical_surface, Direction::Ltr));
    assert_eq!(tree.resolved_layout_direction(ancestor), Direction::Ltr);
    assert!(tree.needs_layout(&presenting_pass()));

    tree.layout(presenting_pass());
    assert_eq!(tree.resolved_layout_direction(first), Direction::Ltr);
    assert_eq!(tree.local_bounds(first).map(|bounds| bounds.x), Some(0.));
}

#[test]
fn a_surface_default_change_does_not_dirty_a_layer_on_another_surface() {
    let (mut tree, lexical_surface, presenting_surface, ancestor, first) =
        cross_surface_direction_fixture();
    let presenting_pass = || directional_surface_pass(presenting_surface, Direction::Rtl);
    assert!(!tree.needs_layout(&presenting_pass()));
    let before = tree.local_bounds(first);

    tree.layout(directional_surface_pass(lexical_surface, Direction::Rtl));
    assert_eq!(tree.resolved_layout_direction(ancestor), Direction::Rtl);
    assert_eq!(tree.resolved_layout_direction(first), Direction::Rtl);
    assert!(!tree.needs_layout(&presenting_pass()));

    tree.track_layout_solves(true);
    tree.layout(presenting_pass());
    assert_eq!(tree.layout_solve_count(), 0);
    assert_eq!(tree.local_bounds(first), before);
}

#[test]
fn lexical_reparenting_restores_the_presenting_surfaces_direction_fallback() {
    let (mut tree, lexical_surface, presenting_surface, explicit_parent, first) =
        cross_surface_direction_fixture();
    let popup = tree.parent(first).unwrap();
    let wrapper = child(&mut tree, explicit_parent, fixed(75., 30.));
    let inheriting_parent = child(&mut tree, lexical_surface, fixed(80., 40.));
    tree.append_child(wrapper, popup).unwrap();
    tree.node_mut(explicit_parent)
        .unwrap()
        .edit_style(|style| style.direction = LayoutDirection::Ltr)
        .unwrap();
    let lexical = || directional_surface_pass(lexical_surface, Direction::Ltr);
    let presenting = || directional_surface_pass(presenting_surface, Direction::Rtl);
    tree.layout(lexical());
    tree.layout(presenting());
    let opening = tree.opening_id(popup).unwrap();
    assert_eq!(tree.resolved_layout_direction(wrapper), Direction::Ltr);
    assert_eq!(tree.resolved_layout_direction(first), Direction::Ltr);
    assert_eq!(tree.local_bounds(first).unwrap().x, 0.);

    tree.append_child(inheriting_parent, wrapper).unwrap();
    tree.layout(lexical());
    assert_eq!(tree.resolved_layout_direction(wrapper), Direction::Ltr);
    assert!(tree.needs_layout(&presenting()));
    tree.layout(presenting());
    assert_eq!(tree.opening_id(popup), Some(opening));
    assert_eq!(tree.resolved_layout_direction(first), Direction::Rtl);
    assert_eq!(tree.local_bounds(first).unwrap().x, 50.);
}

#[test]
fn split_prepass_updates_flex_and_grid_before_child_width_is_read() {
    for kind in [Row, Col, Flow, Grid, Stack, Frame] {
        let mut tree = UiTree::new();
        let root = tree.spawn(
            NodeKind::Box,
            topology(kind, Fill, Fixed(Px(60.))).with(|style| {
                style.padding = EdgeInsets::all(Px(10.));
                style.gap = Px(5.);
                if kind == Grid {
                    style.grid_template_columns = vec![GridTrack::length(Length::MaxContent)];
                }
            }),
        );
        let wrapper = child(
            &mut tree,
            root,
            NodeStyle::default().with(|style| style.display_mode = DisplayMode::Contents),
        );
        let has_prefix = matches!(kind, Row | Flow);
        if has_prefix {
            child(&mut tree, wrapper, fixed(20., 10.));
        }
        let lead = child(
            &mut tree,
            wrapper,
            fixed(0., 25.).with(|style| {
                style.w = Some(AxisSizing::SplitLead);
                style.margin.start = Px(5.);
            }),
        );
        tree.set_split_scope(
            root,
            Some(SplitScopeConfig {
                ratio: 0.5,
                min_split: 20.,
                max_split: 300.,
                min_field: 50.,
                leaf_min: 12.,
            }),
        )
        .unwrap();
        for width in [
            320., 460., 260., 280., 300., 340., 360., 380., 400., 420., 440., 480., 460., 320.,
        ] {
            tree.layout(pass(width, 90.));
            let expected = (width - 20.) * 0.5 - 5. - if has_prefix { 25. } else { 0. };
            assert_eq!(geometry(&tree, lead).width, expected, "{kind:?} {width}");
            assert_eq!(geometry(&tree, lead).x + expected, width * 0.5);
        }
        tree.node_mut(lead)
            .unwrap()
            .edit_style(|style| style.display_mode = DisplayMode::None)
            .unwrap();
        tree.layout(pass(460., 90.));
        assert_eq!(geometry(&tree, lead).width, 0.);
        tree.node_mut(lead)
            .unwrap()
            .edit_style(|style| style.display_mode = DisplayMode::Auto)
            .unwrap();
        tree.layout(pass(460., 90.));
        assert_eq!(geometry(&tree, lead).x + geometry(&tree, lead).width, 230.);
    }
}

#[test]
fn query_activates_a_hoisted_split_lead_in_the_current_probe() {
    let mut tree = UiTree::new();
    let scope = tree.spawn(NodeKind::Box, topology(Stack, Fill, Fixed(Px(60.))));
    let host = child(
        &mut tree,
        scope,
        topology(Stack, Percent(100.), Fixed(Px(40.))),
    );
    let fragment = child(
        &mut tree,
        host,
        NodeStyle::default().with(|style| style.display_mode = DisplayMode::Contents),
    );
    let lead = child(&mut tree, fragment, fixed(15., 20.));
    tree.set_split_scope(
        scope,
        Some(SplitScopeConfig {
            ratio: 0.5,
            min_split: 20.,
            max_split: 200.,
            min_field: 30.,
            leaf_min: 12.,
        }),
    )
    .unwrap();
    tree.set_container_query_scope(
        host,
        Some(query(
            ContainerComparison::AtLeast,
            200.,
            lead,
            ContainerQueryLayout {
                w: Some(AxisSizing::SplitLead),
                ..ContainerQueryLayout::default()
            },
        )),
    )
    .unwrap();
    for (width, active, lead_width) in [
        (160., 0, 15.),
        (200., 1, 100.),
        (160., 0, 15.),
        (240., 1, 120.),
    ] {
        tree.layout(pass(width, 60.));
        assert_eq!(tree.container_query_matches(host), Some(active));
        assert_eq!(
            geometry(&tree, lead).width,
            lead_width,
            "viewport width {width}"
        );
    }
}

fn portal_fixture() -> (UiTree, NodeId, NodeId, NodeId, NodeId) {
    let mut tree = UiTree::new();
    let surface = tree.spawn(NodeKind::Box, topology(Stack, Fill, Fill));
    let panel = child(
        &mut tree,
        surface,
        topology(Stack, Fixed(Px(150.)), Fixed(Px(108.))).with(|s| {
            s.offset_x = Some(Px(20.));
            s.offset_y = Some(Px(10.));
        }),
    );
    let anchor = child(
        &mut tree,
        panel,
        fixed(30., 20.).with(|s| {
            s.offset_x = Some(Px(70.));
            s.offset_y = Some(Px(50.));
        }),
    );
    let overlay = child(
        &mut tree,
        panel,
        fixed(20., 12.).with(|s| s.background = Color::WHITE),
    );
    (tree, surface, panel, anchor, overlay)
}

#[test]
fn anchored_portal_uses_all_eight_viewport_placements_and_hit_order() {
    use AnchorPlacement::*;
    let (mut tree, surface, panel, anchor, overlay) = portal_fixture();
    let host = tree
        .capture_portal_host(surface, panel, PortalClip::Surface, PortalModal::Local)
        .unwrap();
    tree.open_portal_overlay(host, Layer::new(overlay, LayerKind::Persistent), None)
        .unwrap();
    for (placement, [x, y]) in [
        (TopStart, [90., 48.]),
        (Top, [95., 48.]),
        (TopEnd, [100., 48.]),
        (BottomStart, [90., 80.]),
        (Bottom, [95., 80.]),
        (BottomEnd, [100., 80.]),
        (Start, [70., 64.]),
        (End, [120., 64.]),
    ] {
        tree.set_anchor_placement(
            overlay,
            Some(AnchorPlacementSpec {
                target: anchor,
                placement,
                offset: [0.; 2],
                flip: false,
                clamp_to_viewport: false,
            }),
        )
        .unwrap();
        tree.layout(pass(200., 160.));
        assert_eq!(
            tree.visual_bounds(overlay),
            Some(Rect::new(x, y, 20., 12.)),
            "{placement:?}"
        );
        assert_eq!(tree.hit_test(surface, [x + 2., y + 2.]), Some(overlay));
        assert_eq!(geometry(&tree, anchor), Rect::new(90., 60., 30., 20.));
        assert_eq!(geometry(&tree, panel).height, 108.);
    }
}

#[test]
fn anchored_portal_has_twelve_logical_placements_in_both_direction_islands() {
    use AnchorPlacement::*;
    use PlacementSide::{Above, Below, Left, Right};
    use fret_core::behaviors::PlacementAlign::{Center, End as AlignEnd, Start as AlignStart};

    let cases = [
        (
            TopStart,
            [87., 52.],
            [103., 52.],
            [Above, Above],
            AlignStart,
            "start",
        ),
        (
            Top,
            [92., 52.],
            [98., 52.],
            [Above, Above],
            Center,
            "center",
        ),
        (
            TopEnd,
            [97., 52.],
            [93., 52.],
            [Above, Above],
            AlignEnd,
            "end",
        ),
        (
            BottomStart,
            [87., 84.],
            [103., 84.],
            [Below, Below],
            AlignStart,
            "start",
        ),
        (
            Bottom,
            [92., 84.],
            [98., 84.],
            [Below, Below],
            Center,
            "center",
        ),
        (
            BottomEnd,
            [97., 84.],
            [93., 84.],
            [Below, Below],
            AlignEnd,
            "end",
        ),
        (
            StartStart,
            [67., 64.],
            [123., 64.],
            [Left, Right],
            AlignStart,
            "start",
        ),
        (
            Start,
            [67., 68.],
            [123., 68.],
            [Left, Right],
            Center,
            "center",
        ),
        (
            StartEnd,
            [67., 72.],
            [123., 72.],
            [Left, Right],
            AlignEnd,
            "end",
        ),
        (
            EndStart,
            [117., 64.],
            [73., 64.],
            [Right, Left],
            AlignStart,
            "start",
        ),
        (
            End,
            [117., 68.],
            [73., 68.],
            [Right, Left],
            Center,
            "center",
        ),
        (
            EndEnd,
            [117., 72.],
            [73., 72.],
            [Right, Left],
            AlignEnd,
            "end",
        ),
    ];
    for (rtl, direction, popup_direction) in [
        (false, LayoutDirection::Ltr, LayoutDirection::Rtl),
        (true, LayoutDirection::Rtl, LayoutDirection::Ltr),
    ] {
        let (mut tree, surface, panel, anchor, overlay) = portal_fixture();
        for (node, direction) in [(anchor, direction), (overlay, popup_direction)] {
            tree.node_mut(node)
                .unwrap()
                .edit_style(|style| style.direction = direction)
                .unwrap();
        }
        let host = tree
            .capture_portal_host(surface, panel, PortalClip::Surface, PortalModal::Local)
            .unwrap();
        tree.open_portal_overlay(host, Layer::new(overlay, LayerKind::Persistent), None)
            .unwrap();
        for (logical, ltr, rtl_origin, sides, align, align_attr) in cases {
            let [x, y] = if rtl { rtl_origin } else { ltr };
            let side = sides[usize::from(rtl)];
            let (physical_side, physical_align) = logical.resolve_side_align(rtl);
            let expected_align = match (rtl, side, align) {
                (true, Above | Below, AlignStart) => AlignEnd,
                (true, Above | Below, AlignEnd) => AlignStart,
                _ => align,
            };
            assert_eq!((physical_side, physical_align), (side, expected_align));
            assert_eq!(
                AnchorPlacement::from_side_align(side, expected_align, rtl),
                logical
            );
            tree.set_anchor_placement(
                overlay,
                Some(AnchorPlacementSpec {
                    target: anchor,
                    placement: logical,
                    offset: [-3., 4.],
                    flip: false,
                    clamp_to_viewport: false,
                }),
            )
            .unwrap();
            tree.layout(pass(200., 160.));
            assert_eq!(
                tree.visual_bounds(anchor),
                Some(Rect::new(90., 60., 30., 20.))
            );
            let placed = tree.layer_placement(overlay).unwrap();
            let surface_bounds = Rect::new(x, y, 20., 12.);
            assert_eq!(placed.bounds, surface_bounds, "{logical:?} rtl={rtl}");
            assert_eq!(placed.surface_bounds(), surface_bounds);
            assert_eq!(placed.local_bounds(), Rect::new(x - 20., y - 10., 20., 12.));
            assert_eq!(tree.visual_bounds(overlay), Some(surface_bounds));
            assert_eq!((placed.side, placed.align), (side, align));
            assert_eq!(
                tree.state_attr(overlay, "data-side"),
                Some(match side {
                    Above => "top",
                    Below => "bottom",
                    Left => "left",
                    Right => "right",
                })
            );
            assert_eq!(tree.state_attr(overlay, "data-align"), Some(align_attr));
            assert_eq!(tree.hit_test(surface, [x + 2., y + 2.]), Some(overlay));
        }
    }
}

#[test]
fn virtual_caret_layers_use_popup_direction_without_a_live_anchor() {
    use fret_core::behaviors::{Placement, PlacementAlign, PlacementTarget};
    let mut tree = UiTree::new();
    let surface = tree.spawn(NodeKind::Box, topology(Stack, Fill, Fill));
    let caret = Rect::new(110., 52., 0., 12.);
    let popup = tree.spawn(
        NodeKind::Box,
        fixed(20., 12.).with(|style| style.direction = LayoutDirection::Rtl),
    );
    tree.open_layer(
        surface,
        Layer::new(popup, LayerKind::Popover).with(|layer| {
            layer.placement_target = Some(PlacementTarget::Rect(caret));
            layer.placement = Some(Placement::default());
        }),
    )
    .unwrap();
    tree.layout(pass(200., 160.));
    let placed = tree.layer_placement(popup).unwrap();
    assert_eq!(placed.target, PlacementTarget::Rect(caret));
    assert_eq!(placed.bounds, Rect::new(90., 64., 20., 12.));
    assert_eq!(placed.anchor_point, [110., 64.]);
    assert_eq!(placed.arrow.unwrap().offset, 20.);
    assert_eq!(
        (placed.side, placed.align),
        (PlacementSide::Below, PlacementAlign::Start)
    );
    assert_eq!(tree.state_attr(popup, "data-align"), Some("start"));
    assert_eq!(tree.hit_test(surface, [100., 70.]), Some(popup));
}

#[test]
fn floating_legacy_resize_caps_local_layout_in_a_scaled_portal() {
    use fret_core::behaviors::{
        FloatingSpec, OpenPresentation, Placement, PlacementAdjustments, PlacementPipeline,
        PlacementSize, PlacementTarget,
    };
    use fret_core::input::SeatId;

    for allow_fit_remeasure in [false, true] {
        let mut tree = UiTree::new();
        let surface = tree.spawn(NodeKind::Box, topology(Stack, Fill, Fill));
        let panel = child(&mut tree, surface, fixed(50., 80.));
        tree.node_mut(panel)
            .unwrap()
            .set_transform(Transform2d {
                origin: [0.; 2],
                scale: [2., 1.],
                ..Default::default()
            })
            .unwrap();
        let popup = child(&mut tree, panel, fixed(80., 10.));
        let host = tree
            .capture_portal_host(surface, panel, PortalClip::Surface, PortalModal::Local)
            .unwrap();
        let mut spec = FloatingSpec::new(
            PlacementTarget::Point([0., 0.]),
            AnchorPlacement::BottomStart,
        );
        spec.allow_fit_remeasure = allow_fit_remeasure;
        spec.pipeline = PlacementPipeline::from_legacy_placement(
            Placement {
                adjustments: PlacementAdjustments::RESIZE_X,
                ..Placement::default()
            },
            PlacementSize::empty(),
            false,
        );
        let mut request = OpenPresentation::portal_overlay(
            host,
            Layer::new(popup, LayerKind::Persistent),
            tree.capture_presentation_seat(SeatId::PRIMARY),
        );
        request.floating = Some(spec);
        tree.open_presentation(request).unwrap();
        tree.layout(pass(100., 80.));
        let placed = tree.layer_placement(popup).unwrap();
        assert_eq!(placed.local_bounds(), Rect::new(0., 0., 50., 10.));
        assert_eq!(placed.surface_bounds(), Rect::new(0., 0., 100., 10.));
        assert_eq!(tree.visual_bounds(popup), Some(placed.surface_bounds()));
    }
}

#[test]
fn floating_hide_reports_an_unclipped_anchor_outside_the_surface_viewport() {
    let mut tree = UiTree::new();
    let surface = tree.spawn(NodeKind::Box, topology(Stack, Fill, Fill));
    let anchor = child(
        &mut tree,
        surface,
        fixed(20., 10.).with(|style| {
            style.offset_x = Some(Px(150.));
            style.offset_y = Some(Px(20.));
        }),
    );
    let popup = child(&mut tree, surface, fixed(20., 12.));
    let mut request = OpenPresentation::surface(surface, Layer::new(popup, LayerKind::Persistent));
    request.floating = Some(bottom_start_floating(
        PlacementTarget::Anchor(anchor),
        &[PlacementStep::Hide],
    ));
    let opening = tree.open_presentation(request).unwrap();

    tree.layout(pass(100., 80.));
    assert_eq!(
        tree.visual_bounds(anchor),
        Some(Rect::new(150., 20., 20., 10.))
    );
    assert_eq!(tree.opening_id(popup), Some(opening));
    let placed = tree.layer_placement(popup).unwrap();
    assert!(placed.visibility().reference_hidden);
}

#[test]
fn panel_local_floating_hide_and_flip_respect_the_inner_scrollport() {
    let mut tree = UiTree::new();
    let surface = tree.spawn(NodeKind::Box, topology(Stack, Fill, Fill));
    let panel = child(
        &mut tree,
        surface,
        topology(Stack, Fixed(Px(150.)), Fixed(Px(100.))).with(|style| {
            style.offset_x = Some(Px(20.));
            style.offset_y = Some(Px(10.));
        }),
    );
    let scrollport = child(
        &mut tree,
        panel,
        topology(Stack, Fixed(Px(70.)), Fixed(Px(40.))).with(|style| {
            style.offset_x = Some(Px(10.));
            style.offset_y = Some(Px(10.));
            style.overflow_y = Overflow::Scroll;
        }),
    );
    let anchor = child(
        &mut tree,
        scrollport,
        fixed(12., 20.).with(|style| {
            style.offset_x = Some(Px(15.));
            style.offset_y = Some(Px(55.));
        }),
    );
    let popup = child(&mut tree, panel, fixed(20., 45.));
    let host = tree
        .capture_portal_host(surface, panel, PortalClip::Panel, PortalModal::Local)
        .unwrap();
    let mut request = OpenPresentation::portal_panel(
        host,
        Layer::new(popup, LayerKind::Persistent),
        tree.capture_presentation_seat(SeatId::PRIMARY),
    );
    request.floating = Some(bottom_start_floating(
        PlacementTarget::Anchor(anchor),
        &[
            PlacementStep::Flip {
                cross_axis: false,
                fallback: FallbackStrategy::OppositeOnly,
            },
            PlacementStep::Hide,
        ],
    ));
    tree.open_presentation(request).unwrap();

    tree.layout(pass(220., 160.));
    assert_eq!(
        tree.visual_bounds(anchor),
        Some(Rect::new(45., 75., 12., 20.))
    );
    let placed = tree.layer_placement(popup).unwrap();
    assert!(placed.visibility().reference_hidden);

    tree.node_mut(anchor)
        .unwrap()
        .edit_style(|style| style.offset_y = Some(Px(32.)))
        .unwrap();
    tree.layout(pass(220., 160.));
    let placed = tree.layer_placement(popup).unwrap();
    assert!(!placed.visibility().reference_hidden);
    assert_eq!(placed.side, PlacementSide::Below);
    assert_eq!(placed.local_bounds(), Rect::new(25., 50., 20., 45.));
    assert_eq!(placed.surface_bounds(), Rect::new(45., 60., 20., 45.));
}

fn open_reference_visibility_popup(
    tree: &mut UiTree,
    surface: NodeId,
    panel: Option<NodeId>,
    layer: Layer,
    anchor: NodeId,
) -> OpeningId {
    let mut request = if let Some(panel) = panel {
        let host = tree
            .capture_portal_host(surface, panel, PortalClip::Panel, PortalModal::Local)
            .unwrap();
        OpenPresentation::portal_panel(host, layer, tree.capture_presentation_seat(SeatId::PRIMARY))
    } else {
        OpenPresentation::surface(surface, layer)
    };
    request.floating = Some(bottom_start_floating(
        PlacementTarget::Anchor(anchor),
        &[PlacementStep::Hide],
    ));
    tree.open_presentation(request).unwrap()
}

const CORNER_CUT: &str = "polygon(100% 0%, 100% 100%, 0% 100%)";

#[test]
fn disjoint_ancestor_polygons_hide_the_reference_and_retire_the_detached_popup() {
    let mut tree = UiTree::new();
    let surface = tree.spawn(NodeKind::Box, topology(Stack, Fill, Fill));
    let outer = child(
        &mut tree,
        surface,
        topology(Stack, Fixed(Px(100.)), Fixed(Px(100.))).with(|style| {
            assert!(style.apply_property(
                "clip-path",
                &UiValue::Str("polygon(0% 0%, 80% 0%, 0% 80%)".into())
            ));
        }),
    );
    let inner = child(
        &mut tree,
        outer,
        topology(Stack, Fixed(Px(100.)), Fixed(Px(100.))),
    );
    let anchor = child(&mut tree, inner, fixed(100., 100.));
    let popup = child(&mut tree, surface, fixed(20., 12.));
    let auto_close = child(&mut tree, surface, fixed(20., 12.));
    open_reference_visibility_popup(
        &mut tree,
        surface,
        None,
        Layer::new(popup, LayerKind::Persistent),
        anchor,
    );
    open_reference_visibility_popup(
        &mut tree,
        surface,
        None,
        Layer::new(auto_close, LayerKind::Popover).with(|layer| layer.hide_when_detached = true),
        anchor,
    );
    tree.layout(pass(100., 100.));
    assert_eq!(
        tree.visual_bounds(anchor),
        Some(Rect::new(0., 0., 100., 100.))
    );
    assert!(
        !tree
            .layer_placement(popup)
            .unwrap()
            .visibility()
            .reference_hidden
    );
    assert!(tree.opening_id(auto_close).is_some());

    assert!(tree.node_mut(inner).unwrap().apply_property(
        "clip-path",
        &UiValue::Str("polygon(20% 100%, 100% 20%, 100% 100%)".into()),
    ));
    tree.layout(pass(100., 100.));
    assert!(
        tree.layer_placement(popup)
            .unwrap()
            .visibility()
            .reference_hidden
    );
    assert_eq!(tree.opening_id(auto_close), None);
    let warmed = measure(|| {
        for _ in 0..16 {
            assert_eq!(tree.overlay_anchor_bounds(surface, anchor), None);
        }
    });
    assert_eq!(warmed.count_total, 0);
    assert_eq!(warmed.bytes_total, 0);
}

#[test]
fn panel_local_hide_uses_rounded_and_polygonal_ancestor_contours() {
    for rounded in [true, false] {
        let mut tree = UiTree::new();
        let surface = tree.spawn(NodeKind::Box, topology(Stack, Fill, Fill));
        let panel = child(
            &mut tree,
            surface,
            topology(Stack, Fixed(Px(100.)), Fixed(Px(100.))),
        );
        let clipper = child(
            &mut tree,
            panel,
            topology(Stack, Fixed(Px(100.)), Fixed(Px(100.))).with(|style| {
                if rounded {
                    style.clip_children = true;
                    style.corners = Corners::all(50.);
                } else {
                    assert!(style.apply_property("clip-path", &UiValue::Str(CORNER_CUT.into())));
                }
            }),
        );
        let anchor = child(
            &mut tree,
            clipper,
            fixed(2., 2.).with(|style| {
                style.offset_x = Some(Px(2.));
                style.offset_y = Some(Px(2.));
            }),
        );
        let popup = child(&mut tree, panel, fixed(20., 12.));
        open_reference_visibility_popup(
            &mut tree,
            surface,
            Some(panel),
            Layer::new(popup, LayerKind::Persistent),
            anchor,
        );

        tree.layout(pass(100., 100.));
        assert_eq!(tree.visual_bounds(anchor), Some(Rect::new(2., 2., 2., 2.)));
        let visibility = tree.layer_placement(popup).unwrap().visibility();
        assert!(visibility.reference_hidden, "rounded={rounded}");
        assert!(!visibility.escaped, "rounded={rounded}");
    }
}

#[test]
fn editing_a_warm_clip_refreshes_visibility_and_detachment_during_hover() {
    for clip_path in [false, true] {
        let mut tree = UiTree::new();
        let surface = tree.spawn(NodeKind::Box, topology(Stack, Fill, Fill));
        let clipper = child(
            &mut tree,
            surface,
            topology(Stack, Fixed(Px(100.)), Fixed(Px(100.)))
                .with(|style| style.clip_children = true),
        );
        let anchor = child(
            &mut tree,
            clipper,
            fixed(2., 2.).with(|style| {
                style.offset_x = Some(Px(2.));
                style.offset_y = Some(Px(2.));
            }),
        );
        let popup = child(&mut tree, surface, fixed(20., 12.));
        let auto_close = child(&mut tree, surface, fixed(20., 12.));
        open_reference_visibility_popup(
            &mut tree,
            surface,
            None,
            Layer::new(popup, LayerKind::Persistent),
            anchor,
        );
        open_reference_visibility_popup(
            &mut tree,
            surface,
            None,
            Layer::new(auto_close, LayerKind::Persistent)
                .with(|layer| layer.hide_when_detached = true),
            anchor,
        );
        tree.layout(pass(100., 100.));
        assert!(
            !tree
                .layer_placement(popup)
                .unwrap()
                .visibility()
                .reference_hidden
        );
        assert!(tree.layer_placement(auto_close).is_some());

        tree.track_layout_solves(true);
        let mut clipper = tree.node_mut(clipper).unwrap();
        if clip_path {
            assert!(clipper.apply_property("clip-path", &UiValue::Str(CORNER_CUT.into())));
        } else {
            clipper.set_corners(Corners::all(50.)).unwrap();
        }
        tree.reconcile_pointer_hover(surface);
        assert!(
            tree.layer_placement(popup)
                .unwrap()
                .visibility()
                .reference_hidden
        );
        assert!(tree.opening_id(auto_close).is_none());
        assert_eq!(tree.layout_solve_count(), 0);
    }
}

#[test]
fn a_deep_panel_with_identity_screen_projection_keeps_its_reference_visible() {
    let mut tree = UiTree::new();
    let surface = tree.spawn(NodeKind::Box, topology(Stack, Fill, Fill));
    let panel = child(
        &mut tree,
        surface,
        topology(Stack, Fixed(Px(100.)), Fixed(Px(100.))).with(|style| {
            style.clip_children = true;
            style.corners = Corners::all(10.);
        }),
    );
    tree.node_mut(panel)
        .unwrap()
        .set_transform(Transform2d {
            perspective: 1.,
            translate_z: -20_000.,
            scale: [20_001.; 2],
            origin: [0.; 2],
            ..Default::default()
        })
        .unwrap();
    let anchor = child(
        &mut tree,
        panel,
        fixed(12., 10.).with(|style| {
            style.offset_x = Some(Px(20.));
            style.offset_y = Some(Px(20.));
        }),
    );
    for host in [Some(panel), None] {
        let popup = child(&mut tree, panel, fixed(20., 12.));
        open_reference_visibility_popup(
            &mut tree,
            surface,
            host,
            Layer::new(popup, LayerKind::Persistent),
            anchor,
        );
        tree.layout(pass(100., 100.));
        assert_eq!(
            tree.visual_bounds(anchor),
            Some(Rect::new(20., 20., 12., 10.))
        );
        let placed = tree.layer_placement(popup).unwrap();
        assert_eq!(
            tree.placement_status(popup),
            Some(PlacementStatus::Placed(placed))
        );
        assert!(
            !placed.visibility().reference_hidden,
            "panel-local={}",
            host.is_some()
        );
        assert_eq!(placed.surface_bounds(), Rect::new(20., 30., 20., 12.));
    }
}

#[test]
fn a_panel_local_popup_accepts_a_sibling_anchor_at_a_different_projective_depth() {
    let mut tree = UiTree::new();
    let surface = tree.spawn(NodeKind::Box, topology(Stack, Fill, Fill));
    let mount = child(
        &mut tree,
        surface,
        topology(Stack, Fixed(Px(100.)), Fixed(Px(100.))),
    );
    let panel = child(
        &mut tree,
        mount,
        topology(Stack, Fixed(Px(100.)), Fixed(Px(100.))).with(|style| {
            style.clip_children = true;
            style.corners = Corners::all(10.);
        }),
    );
    let anchor = child(&mut tree, mount, fixed(12., 10.));
    let popup = child(&mut tree, panel, fixed(20., 12.));
    let lifetime = std::sync::Arc::new(());
    tree.set_mount_interaction_limits(mount, std::sync::Arc::downgrade(&lifetime), 1, 0)
        .unwrap();
    tree.node_mut(panel)
        .unwrap()
        .set_transform(Transform2d {
            perspective: 1.,
            translate_z: -32_767.,
            scale: [32_768.; 2],
            origin: [0.; 2],
            ..Default::default()
        })
        .unwrap();
    tree.layout(pass(100., 100.));
    assert_eq!(
        tree.world_homography(panel).unwrap().0,
        [[32768., 0., 0.], [0., 32768., 0.], [0., 0., 32768.]]
    );
    assert_eq!(
        tree.world_homography(anchor),
        Some(fret_render::Homography2d::IDENTITY)
    );

    let opening = open_reference_visibility_popup(
        &mut tree,
        surface,
        Some(panel),
        Layer::new(popup, LayerKind::Popover),
        anchor,
    );
    tree.layout(pass(100., 100.));
    assert_eq!(tree.opening_id(popup), Some(opening));
    let Some(PlacementStatus::Placed(placed)) = tree.placement_status(popup) else {
        panic!(
            "expected a placed popup, got {:?}",
            tree.placement_status(popup)
        );
    };
    assert!(!placed.visibility().reference_hidden);
    assert_eq!(placed.local_bounds(), Rect::new(0., 10., 20., 12.));
    assert_eq!(placed.surface_bounds(), placed.local_bounds());

    tree.append_child(panel, anchor).unwrap();
    tree.node_mut(anchor)
        .unwrap()
        .set_transform(Transform2d {
            translate: [20. / 32_768.; 2],
            scale: [1. / 32_768.; 2],
            translate_z: 32_767.,
            origin: [0.; 2],
            ..Default::default()
        })
        .unwrap();
    tree.layout(pass(100., 100.));
    assert_eq!(
        tree.world_homography(anchor).unwrap().0,
        [[1., 0., 0.], [0., 1., 0.], [20., 20., 1.]]
    );
    let placed = tree.layer_placement(popup).unwrap();
    assert!(!placed.visibility().reference_hidden);
    assert_eq!(placed.surface_bounds(), Rect::new(20., 30., 20., 12.));
}

#[test]
fn hide_when_detached_keeps_a_zero_width_caret_inside_the_viewport_and_on_its_edge() {
    let mut tree = UiTree::new();
    let surface = tree.spawn(NodeKind::Box, topology(Stack, Fill, Fill));
    let caret = child(
        &mut tree,
        surface,
        fixed(0., 12.).with(|style| {
            style.offset_x = Some(Px(20.));
            style.offset_y = Some(Px(30.));
        }),
    );
    let popup = child(&mut tree, surface, fixed(20., 12.));
    let mut request = OpenPresentation::surface(
        surface,
        Layer::new(popup, LayerKind::Persistent).with(|layer| layer.hide_when_detached = true),
    );
    request.floating = Some(bottom_start_floating(
        PlacementTarget::Anchor(caret),
        &[PlacementStep::Hide],
    ));
    let opening = tree.open_presentation(request).unwrap();
    tree.layout(pass(100., 80.));
    assert_eq!(
        tree.visual_bounds(caret),
        Some(Rect::new(20., 30., 0., 12.))
    );
    let placed = tree.layer_placement(popup).unwrap();
    assert_eq!(placed.anchor_point, [20., 42.]);

    for x in [24., 100.] {
        assert!(
            tree.node_mut(caret)
                .unwrap()
                .set_transform(Transform2d {
                    translate: [x - 20., 0.],
                    ..Transform2d::default()
                })
                .unwrap()
        );
        tree.layout(pass(100., 80.));
        assert_eq!(tree.opening_id(popup), Some(opening));
        let placed = tree.layer_placement(popup).unwrap();
        assert_eq!(placed.anchor_point, [x, 42.]);
        assert!(!placed.visibility().reference_hidden);
    }
}

#[test]
fn scaled_overlay_panel_matches_the_surface_anchor_in_popup_local_units() {
    let mut tree = UiTree::new();
    let surface = tree.spawn(NodeKind::Box, topology(Stack, Fill, Fill));
    let anchor = child(
        &mut tree,
        surface,
        fixed(40., 12.).with(|style| {
            style.offset_x = Some(Px(60.));
            style.offset_y = Some(Px(20.));
        }),
    );
    let panel = child(&mut tree, surface, fixed(100., 120.));
    tree.node_mut(panel)
        .unwrap()
        .set_transform(Transform2d {
            origin: [0.; 2],
            scale: [2., 1.],
            ..Transform2d::default()
        })
        .unwrap();
    let popup = child(&mut tree, panel, fixed(17., 12.));
    let host = tree
        .capture_portal_host(surface, panel, PortalClip::Surface, PortalModal::Local)
        .unwrap();
    let mut request = OpenPresentation::portal_overlay(
        host,
        Layer::new(popup, LayerKind::Persistent),
        tree.capture_presentation_seat(SeatId::PRIMARY),
    );
    request.floating = Some(bottom_start_floating(
        PlacementTarget::Anchor(anchor),
        &[PlacementStep::Size(PlacementSize::MATCH_ANCHOR_WIDTH)],
    ));
    tree.open_presentation(request).unwrap();

    tree.layout(pass(240., 180.));
    assert_eq!(tree.local_bounds(popup).unwrap().width, 20.);
    let placed = tree.layer_placement(popup).unwrap();
    assert_eq!(placed.local_bounds(), Rect::new(30., 32., 20., 12.));
    assert_eq!(
        tree.visual_bounds(popup),
        Some(Rect::new(60., 32., 40., 12.))
    );
}

#[test]
fn centered_floating_remeasures_to_fit_around_its_offset_center() {
    let mut tree = UiTree::new();
    let surface = tree.spawn(NodeKind::Box, topology(Stack, Fill, Fill));
    let popup = child(&mut tree, surface, fixed(30., 80.));
    let mut request = OpenPresentation::surface(surface, Layer::new(popup, LayerKind::Persistent));
    let mut spec = bottom_start_floating(
        PlacementTarget::ViewportCenter,
        &[
            PlacementStep::Offset {
                main: 40.,
                cross: 0.,
            },
            PlacementStep::Size(PlacementSize::FIT_AVAILABLE_MAIN),
        ],
    );
    spec.allow_fit_remeasure = true;
    request.floating = Some(spec);
    tree.open_presentation(request).unwrap();

    tree.layout(pass(100., 100.));
    let placed = tree.layer_placement(popup).unwrap();
    assert_eq!(placed.available_size[1], 20.);
    assert_eq!(placed.surface_bounds(), Rect::new(35., 80., 30., 20.));
    assert_eq!(tree.visual_bounds(popup), Some(placed.surface_bounds()));
}

#[test]
fn a_scoped_pass_settles_a_layer_presented_on_an_ordinary_child_surface() {
    let mut tree = UiTree::new();
    let root = tree.spawn(NodeKind::Box, topology(Stack, Fill, Fill));
    let surface = child(
        &mut tree,
        root,
        topology(Stack, Fixed(Px(120.)), Fixed(Px(80.))),
    );
    let popup = child(&mut tree, surface, fixed(30., 12.));
    let mut request = OpenPresentation::surface(surface, Layer::new(popup, LayerKind::Persistent));
    request.floating = Some(bottom_start_floating(
        PlacementTarget::Point([20., 30.]),
        &[],
    ));
    tree.open_presentation(request).unwrap();
    assert_eq!(tree.placement_status(popup), Some(PlacementStatus::Pending));

    tree.layout(pass(160., 100.).for_root(surface, RootSizing::Surface));
    assert_eq!(tree.layer_surface(popup), Some(surface));
    let placed = tree.layer_placement(popup).unwrap();
    assert_eq!(placed.surface_bounds(), Rect::new(20., 30., 30., 12.));
}

#[test]
fn a_full_pass_uses_its_shorter_viewport_instead_of_the_previous_scoped_viewport() {
    let mut tree = UiTree::new();
    let surface = tree.spawn(NodeKind::Box, topology(Stack, Fill, Fill));
    let anchor = child(
        &mut tree,
        surface,
        fixed(20., 10.).with(|style| {
            style.offset_x = Some(Px(20.));
            style.offset_y = Some(Px(70.));
        }),
    );
    let popup = child(&mut tree, surface, fixed(30., 40.));
    let mut request = OpenPresentation::surface(surface, Layer::new(popup, LayerKind::Persistent));
    request.floating = Some(bottom_start_floating(
        PlacementTarget::Anchor(anchor),
        &[PlacementStep::Flip {
            cross_axis: false,
            fallback: FallbackStrategy::OppositeOnly,
        }],
    ));
    tree.open_presentation(request).unwrap();

    tree.layout(pass(160., 200.).for_root(surface, RootSizing::Surface));
    let placed = tree.layer_placement(popup).unwrap();
    assert_eq!(placed.side, PlacementSide::Below);
    assert_eq!(placed.surface_bounds(), Rect::new(20., 80., 30., 40.));

    tree.layout(pass(160., 100.));
    let placed = tree.layer_placement(popup).unwrap();
    assert_eq!(placed.side, PlacementSide::Above);
    assert_eq!(placed.surface_bounds(), Rect::new(20., 30., 30., 40.));
}

#[test]
fn full_layout_replaces_scoped_letterbox_geometry_even_when_the_viewport_is_unchanged() {
    for width in [100., 200.] {
        let mut tree = UiTree::new();
        let surface = tree.spawn(NodeKind::Box, topology(Stack, Fill, Fill));
        let anchor = child(
            &mut tree,
            surface,
            fixed(20., 10.).with(|style| {
                style.offset_x = Some(Px(150.));
                style.offset_y = Some(Px(20.));
            }),
        );
        let popup = child(&mut tree, surface, fixed(20., 12.));
        let opening = open_reference_visibility_popup(
            &mut tree,
            surface,
            None,
            Layer::new(popup, LayerKind::Persistent),
            anchor,
        );
        let mapping = SurfaceMapping::new(
            [440., 240.],
            Rect::new(20.25, 15.25, width * 2., 200.),
            2.,
            2.,
            [0.; 4],
        );
        tree.layout(pass(200., 100.));
        tree.layout(
            pass(width, 100.)
                .for_root(surface, RootSizing::Surface)
                .with_mapping(mapping),
        );
        assert!(mapping.has_letterbox());
        assert_eq!(tree.surface_mapping(anchor), Some(mapping));
        assert_eq!(
            tree.layer_placement(popup)
                .unwrap()
                .visibility()
                .reference_hidden,
            width == 100.
        );
        assert!(tree.needs_layout(&pass(200., 100.)));
        tree.update_presentation(
            opening,
            PresentationUpdate {
                hide_when_detached: Some(true),
                ..Default::default()
            },
        )
        .unwrap();

        tree.layout(pass(200., 100.));
        assert_eq!(tree.surface_mapping(anchor), None);
        assert_eq!(tree.opening_id(popup), Some(opening));
        assert!(
            !tree
                .layer_placement(popup)
                .unwrap()
                .visibility()
                .reference_hidden
        );
        assert!(!tree.needs_layout(&pass(200., 100.)));
    }
}

#[test]
fn a_declarative_portal_preserves_its_intrinsic_cap_without_placement_caps() {
    let mut tree = UiTree::new();
    let surface = tree.spawn(NodeKind::Box, topology(Stack, Fill, Fill));
    let panel = child(&mut tree, surface, fixed(200., 140.));
    let popup = child(&mut tree, panel, topology(Stack, Fit, Fit));
    child(&mut tree, popup, fixed(120., 20.));
    let host = tree
        .capture_portal_host(surface, panel, PortalClip::Surface, PortalModal::Local)
        .unwrap();
    tree.open_presentation(OpenPresentation::portal_overlay(
        host,
        Layer::new(popup, LayerKind::Persistent),
        tree.capture_presentation_seat(SeatId::PRIMARY),
    ))
    .unwrap();

    tree.layout(pass(240., 180.));
    assert_eq!(tree.local_bounds(popup).unwrap().width, 120.);
    tree.set_root_sizing(
        popup,
        RootSizing::Intrinsic {
            max: Some([50., 100.]),
        },
    )
    .unwrap();
    tree.layout(pass(240., 180.));
    assert_eq!(tree.local_bounds(popup).unwrap().width, 50.);
    let placed = tree.layer_placement(popup).unwrap();
    assert_eq!(placed.local_bounds().width, 50.);
}

#[cfg(feature = "test-support")]
#[test]
fn clean_layout_oracle_uses_floating_specs_and_fresh_geometry_in_dependency_order() {
    let mut tree = UiTree::new();
    let surface = tree.spawn(NodeKind::Box, topology(Stack, Fill, Fill));
    let upstream = child(&mut tree, surface, fixed(17., 14.));
    let dependent = child(&mut tree, surface, fixed(19., 10.));
    let match_width = [PlacementStep::Size(PlacementSize::MATCH_ANCHOR_WIDTH)];
    let upstream_spec = |width| {
        bottom_start_floating(
            PlacementTarget::Rect(Rect::new(30., 20., width, 10.)),
            &match_width,
        )
    };
    let mut request =
        OpenPresentation::surface(surface, Layer::new(upstream, LayerKind::Persistent));
    request.floating = Some(upstream_spec(60.));
    let opening = tree.open_presentation(request).unwrap();
    let mut request = OpenPresentation::surface(surface, Layer::new(dependent, LayerKind::Popover));
    request.floating = Some(bottom_start_floating(
        PlacementTarget::Anchor(upstream),
        &match_width,
    ));
    tree.open_presentation(request).unwrap();

    let metrics = ViewportMetrics::new([240., 180.]);
    tree.layout(LayoutPass::new(metrics));
    let roots = [upstream, dependent];
    let live_before = roots.map(|root| geometry(&tree, root));
    assert_eq!(live_before.map(|bounds| bounds.width), [60., 60.]);

    tree.update_presentation(
        opening,
        PresentationUpdate {
            floating: Some(Some(upstream_spec(80.))),
            ..PresentationUpdate::default()
        },
    )
    .unwrap();
    let mut text = TextLayoutCache::new();
    let clean = tree.clean_layout_rects(Some(surface), metrics, &mut text, 1.);
    let clean_bounds = roots.map(|root| {
        clean
            .iter()
            .find_map(|&(node, bounds)| (node == root).then_some(bounds))
            .unwrap()
    });
    assert_eq!(
        clean_bounds,
        [Rect::new(0., 0., 80., 14.), Rect::new(0., 0., 80., 10.)]
    );
    assert_eq!(roots.map(|root| geometry(&tree, root)), live_before);

    tree.layout(LayoutPass::new(metrics));
    assert_eq!(roots.map(|root| geometry(&tree, root)), clean_bounds);
    assert_eq!(
        tree.visual_bounds(dependent),
        Some(Rect::new(30., 44., 80., 10.))
    );
}

#[cfg(feature = "test-support")]
#[test]
fn clean_layout_skips_the_dependents_of_a_detached_retained_layer() {
    let mut tree = UiTree::new();
    let surface = tree.spawn(NodeKind::Box, topology(Stack, Fill, Fill));
    let anchor = child(&mut tree, surface, fixed(60., 10.));
    let upstream = child(&mut tree, surface, fixed(17., 14.));
    let dependent = child(&mut tree, surface, fixed(19., 10.));
    let grandchild = child(&mut tree, dependent, fixed(7., 5.));
    let other = child(&mut tree, surface, fixed(24., 10.));
    for (root, target) in [(upstream, anchor), (dependent, upstream)] {
        tree.open_layer(
            surface,
            Layer::new(root, LayerKind::Persistent).with(|layer| {
                layer.placement_target = Some(PlacementTarget::Anchor(target));
                layer.placement_size = PlacementSize::MATCH_ANCHOR_WIDTH;
            }),
        )
        .unwrap();
    }
    let viewport = ViewportMetrics::new([240., 180.]);
    tree.layout(LayoutPass::new(viewport));
    assert_eq!(
        [upstream, dependent].map(|root| geometry(&tree, root).width),
        [60., 60.]
    );
    tree.detach_subtree(anchor).unwrap();
    tree.layout(LayoutPass::new(viewport));
    let live = [upstream, dependent].map(|root| tree.layer_placement(root).unwrap());
    assert_eq!(live.map(|placed| placed.bounds.width), [60., 60.]);

    let clean = tree.clean_layout_rects(Some(surface), viewport, &mut TextLayoutCache::new(), 1.);
    assert!(clean.contains(&(other, tree.local_bounds(other).unwrap())));
    for (node, bounds) in clean {
        assert!(![upstream, dependent, grandchild].contains(&node));
        assert_eq!(tree.local_bounds(node), Some(bounds));
    }
    assert_eq!(
        [upstream, dependent].map(|root| tree.layer_placement(root).unwrap()),
        live
    );
}

#[test]
fn portal_mirrors_logical_alignment_and_flips_or_clamps_once() {
    use AnchorPlacement::*;
    let (mut tree, surface, panel, anchor, overlay) = portal_fixture();
    tree.node_mut(anchor)
        .unwrap()
        .edit_style(|s| s.direction = LayoutDirection::Rtl)
        .unwrap();
    let host = tree
        .capture_portal_host(surface, panel, PortalClip::Surface, PortalModal::Local)
        .unwrap();
    let spec = AnchorPlacementSpec {
        target: anchor,
        placement: BottomStart,
        offset: [3., 0.],
        flip: true,
        clamp_to_viewport: true,
    };
    tree.open_portal_overlay(host, Layer::new(overlay, LayerKind::Persistent), Some(spec))
        .unwrap();
    tree.layout(pass(200., 160.));
    assert_eq!(
        tree.visual_bounds(overlay),
        Some(Rect::new(97., 80., 20., 12.))
    );
    tree.node_mut(anchor)
        .unwrap()
        .edit_style(|s| s.offset_y = Some(Px(133.)))
        .unwrap();
    tree.layout(pass(200., 160.));
    assert_eq!(
        tree.layer_placement(overlay).unwrap().side,
        PlacementSide::Above
    );
    assert_eq!(
        tree.visual_bounds(overlay),
        Some(Rect::new(97., 131., 20., 12.))
    );
    tree.node_mut(anchor)
        .unwrap()
        .edit_style(|s| s.offset_x = Some(Px(169.)))
        .unwrap();
    tree.set_anchor_placement(
        overlay,
        Some(AnchorPlacementSpec {
            flip: false,
            ..spec
        }),
    )
    .unwrap();
    tree.layout(pass(200., 160.));
    assert_eq!(
        tree.visual_bounds(overlay),
        Some(Rect::new(180., 148., 20., 12.))
    );
    assert_eq!(
        tree.set_anchor_placement(
            overlay,
            Some(AnchorPlacementSpec {
                target: overlay,
                ..spec
            })
        ),
        Err(TreeError::InvalidLayer)
    );
}

#[test]
fn portal_position_follows_anchor_transforms_and_retires_with_the_anchor() {
    let (mut tree, surface, panel, anchor, overlay) = portal_fixture();
    let host = tree
        .capture_portal_host(surface, panel, PortalClip::Surface, PortalModal::Local)
        .unwrap();
    tree.open_portal_overlay(
        host,
        Layer::new(overlay, LayerKind::Persistent),
        Some(AnchorPlacementSpec {
            target: anchor,
            placement: AnchorPlacement::Bottom,
            offset: [0.; 2],
            flip: false,
            clamp_to_viewport: false,
        }),
    )
    .unwrap();
    tree.layout(pass(200., 160.));
    assert_eq!(
        tree.visual_bounds(overlay),
        Some(Rect::new(95., 80., 20., 12.))
    );
    assert!(
        tree.node_mut(anchor)
            .unwrap()
            .set_transform(Transform2d {
                translate: [15., 7.],
                ..Transform2d::default()
            })
            .unwrap()
    );
    assert!(!tree.needs_layout(&pass(200., 160.)));
    tree.layout(pass(200., 160.));
    assert_eq!(
        tree.visual_bounds(overlay),
        Some(Rect::new(110., 87., 20., 12.))
    );
    assert_eq!(tree.hit_test(surface, [115., 90.]), Some(overlay));
    assert!(tree.remove_subtree(anchor));
    tree.layout(pass(200., 160.));
    assert!(tree.layer_placement(overlay).is_none());
    assert_ne!(tree.hit_test(surface, [115., 90.]), Some(overlay));
}

#[test]
fn unprojectable_anchor_hides_a_portal_until_the_anchor_returns() {
    let (mut tree, surface, panel, anchor, overlay) = portal_fixture();
    let host = tree
        .capture_portal_host(surface, panel, PortalClip::Surface, PortalModal::Local)
        .unwrap();
    tree.open_portal_overlay(
        host,
        Layer::new(overlay, LayerKind::Persistent),
        Some(AnchorPlacementSpec {
            target: anchor,
            placement: AnchorPlacement::Bottom,
            offset: [0.; 2],
            flip: false,
            clamp_to_viewport: false,
        }),
    )
    .unwrap();
    let mut list = DrawList::new();
    let mut text = TextLayoutCache::new();
    let mut paint = PaintCache::new();
    for projectable in [true, false, true] {
        list.clear();
        let transform = if projectable {
            Transform2d::default()
        } else {
            Transform2d {
                translate_z: 120.,
                perspective: 100.,
                ..Transform2d::default()
            }
        };
        tree.node_mut(anchor)
            .unwrap()
            .set_transform(transform)
            .unwrap();
        tree.layout(pass(200., 160.));
        assert_eq!(tree.visual_bounds(anchor).is_some(), projectable);
        assert_eq!(tree.layer_surface(overlay), Some(surface));
        assert_eq!(tree.layer_placement(overlay).is_some(), projectable);
        assert_eq!(
            tree.hit_test(surface, [100., 85.]) == Some(overlay),
            projectable
        );
        assert_ne!(tree.hit_test(surface, [22., 12.]), Some(overlay));
        extract_draw_list(&tree, surface, &mut text, &mut paint, 1., &mut list);
        assert_eq!(
            list.commands()
                .iter()
                .any(|cmd| matches!(cmd, DrawCmd::SdfQuad { .. })),
            projectable
        );
    }
}

#[test]
fn projective_portal_clamp_contains_the_reprojected_overlay() {
    let mut tree = UiTree::new();
    let surface = tree.spawn(NodeKind::Box, topology(Stack, Fill, Fill));
    let panel = child(
        &mut tree,
        surface,
        topology(Stack, Fixed(Px(105.)), Fixed(Px(100.))),
    );
    let angle = std::f32::consts::FRAC_PI_3;
    tree.node_mut(panel)
        .unwrap()
        .set_transform(Transform2d {
            origin: [0.; 2],
            scale: [angle.cos().recip(), 1.],
            rotate_y: -angle,
            perspective: 200. * angle.tan(),
            ..Transform2d::default()
        })
        .unwrap();
    let anchor = child(
        &mut tree,
        surface,
        fixed(25., 15.).with(|style| {
            style.offset_x = Some(Px(170.));
            style.offset_y = Some(Px(40.));
        }),
    );
    let overlay = child(&mut tree, panel, fixed(20., 12.));
    let host = tree
        .capture_portal_host(surface, panel, PortalClip::Surface, PortalModal::Local)
        .unwrap();
    tree.open_portal_overlay(
        host,
        Layer::new(overlay, LayerKind::Persistent),
        Some(AnchorPlacementSpec {
            target: anchor,
            placement: AnchorPlacement::End,
            offset: [0.; 2],
            flip: false,
            clamp_to_viewport: true,
        }),
    )
    .unwrap();
    tree.layout(pass(200., 160.));
    let sample = tree
        .world_homography(panel)
        .unwrap()
        .point([100., 0.])
        .unwrap();
    assert!((sample[0] - 200.).abs() < 0.001, "{sample:?}");
    let placed = tree.layer_placement(overlay).unwrap().bounds;
    let visual = tree.visual_bounds(overlay).unwrap();
    for bounds in [placed, visual] {
        assert!(
            bounds.x > 100. && bounds.x + bounds.width <= 200.,
            "{bounds:?}"
        );
        assert!(bounds.x + bounds.width > 199., "{bounds:?}");
        assert!(
            bounds.y >= 0. && bounds.y + bounds.height <= 160.,
            "{bounds:?}"
        );
    }
    assert_eq!(tree.hit_test(surface, [160., 48.]), Some(overlay));
}

#[test]
fn rotated_perspective_portal_clamps_to_a_feasible_origin_and_keeps_its_local_pivot() {
    let mut tree = UiTree::new();
    let surface = tree.spawn(NodeKind::Box, topology(Stack, Fill, Fill));
    let panel = child(
        &mut tree,
        surface,
        topology(Stack, Fixed(Px(125.)), Fixed(Px(100.))),
    );
    let angle = std::f32::consts::FRAC_PI_3;
    tree.node_mut(panel)
        .unwrap()
        .set_transform(Transform2d {
            origin: [0.; 2],
            translate: [100., 0.],
            rotation: std::f32::consts::FRAC_PI_2,
            scale: [angle.cos().recip(), 1.],
            rotate_x: angle,
            perspective: 200. * angle.tan(),
            ..Default::default()
        })
        .unwrap();
    let anchor = child(
        &mut tree,
        surface,
        fixed(8., 10.).with(|style| {
            style.offset_x = Some(Px(36.));
            style.offset_y = Some(Px(110.));
        }),
    );
    let overlay = child(
        &mut tree,
        panel,
        fixed(20., 12.).with(|style| style.background = Color::WHITE),
    );
    let host = tree
        .capture_portal_host(surface, panel, PortalClip::Surface, PortalModal::Local)
        .unwrap();
    let spec = AnchorPlacementSpec {
        target: anchor,
        placement: AnchorPlacement::BottomStart,
        offset: [0.; 2],
        flip: false,
        clamp_to_viewport: false,
    };
    tree.open_portal_overlay(host, Layer::new(overlay, LayerKind::Persistent), Some(spec))
        .unwrap();
    tree.layout(pass(200., 160.));
    let close = |actual: f32, expected: f32| {
        assert!((actual - expected).abs() < 0.002, "{actual} != {expected}")
    };
    let panel_world = tree.world_homography(panel).unwrap();
    for [u, v] in [[0., 0.], [65., 70.], [75., 70.], [85., 82.]] {
        let [x, y] = panel_world.point([u, v]).unwrap();
        close(x, (100. - v) / (1. - u / 200.));
        close(y, u / (1. - u / 200.));
    }
    let before = tree.layer_placement(overlay).unwrap();
    close(before.local_bounds().x, 75.);
    close(before.local_bounds().y, 70.);
    assert!(before.overflowed_viewport());

    tree.set_anchor_placement(
        overlay,
        Some(AnchorPlacementSpec {
            clamp_to_viewport: true,
            ..spec
        }),
    )
    .unwrap();
    tree.layout(pass(200., 160.));
    let placed = tree.layer_placement(overlay).unwrap();
    let local = placed.local_bounds();
    close(local.x, 160. / 1.8 - 20.);
    close(local.y, 70.);
    assert_eq!((local.width, local.height), (20., 12.));
    assert_eq!(placed.available_size, [200., 40.]);
    assert_eq!(placed.bounds, placed.surface_bounds());
    assert!(!placed.overflowed_viewport());
    let world = tree.world_homography(overlay).unwrap();
    for point in [[0., 0.], [20., 0.], [20., 12.], [0., 12.]] {
        let [x, y] = world.point(point).unwrap();
        assert!(
            (0. ..=200.).contains(&x) && (0. ..=160.002).contains(&y),
            "{point:?} -> {x}, {y}"
        );
        assert!(placed.surface_bounds().contains(x, y) || (y - 160.).abs() < 0.002);
    }
    let hit = world.point([10., 6.]).unwrap();
    assert_eq!(tree.hit_test(surface, hit), Some(overlay));
    assert_eq!(tree.state_attr(overlay, "data-side"), Some("bottom"));
    assert_eq!(tree.state_attr(overlay, "data-align"), Some("start"));
    let arrow = placed.arrow.unwrap();
    assert_eq!(arrow.edge, PlacementSide::Left);
    assert!((0. ..12.).contains(&arrow.offset));
    assert_eq!(placed.transform_origin(), [0., arrow.offset / 12.]);
    let pivot = [0., arrow.offset];
    let [pivot_x, pivot_y] = world.point(pivot).unwrap();
    close(pivot_x, 40.);
    tree.node_mut(overlay)
        .unwrap()
        .set_transform(Transform2d {
            scale: [0.5; 2],
            ..Default::default()
        })
        .unwrap();
    let [scaled_x, scaled_y] = tree
        .world_homography(overlay)
        .unwrap()
        .point(pivot)
        .unwrap();
    close(scaled_x, pivot_x);
    close(scaled_y, pivot_y);
    tree.set_transform_origin_explicit(overlay, true).unwrap();
    let [center_x, center_y] = tree
        .world_homography(overlay)
        .unwrap()
        .point([10., 6.])
        .unwrap();
    close(center_x, hit[0]);
    close(center_y, hit[1]);
}

#[test]
fn query_crosses_breakpoint_in_preorder_and_reveals_hidden_subscribers() {
    let mut tree = UiTree::new();
    let root = tree.spawn(NodeKind::Box, topology(Col, Fill, Fixed(Px(80.))));
    let host = child(&mut tree, root, topology(Row, Percent(75.), Fixed(Px(60.))));
    let group = child(
        &mut tree,
        host,
        topology(Row, Fit, Fixed(Px(30.))).with(|s| s.display_mode = DisplayMode::None),
    );
    let item = child(&mut tree, group, fixed(30., 20.));
    let tail = child(&mut tree, host, fixed(20., 20.));
    let rule = |target, layout| ContainerQueryRule {
        breakpoint: 0,
        priority: 0,
        target,
        layout,
    };
    tree.set_container_query_scope(
        host,
        Some(ContainerQueryScope {
            breakpoints: vec![ContainerBreakpoint {
                predicate: ContainerPredicate {
                    axis: LayoutAxis::X,
                    comparison: ContainerComparison::AtLeast,
                    threshold: 150.,
                },
                and: Some(ContainerPredicate {
                    axis: LayoutAxis::Y,
                    comparison: ContainerComparison::AtLeast,
                    threshold: 60.,
                }),
            }],
            rules: vec![
                rule(
                    item,
                    ContainerQueryLayout {
                        w: Some(Fixed(Px(45.))),
                        ..ContainerQueryLayout::default()
                    },
                ),
                rule(
                    group,
                    ContainerQueryLayout {
                        display: Some(DisplayMode::Auto),
                        ..ContainerQueryLayout::default()
                    },
                ),
                rule(
                    host,
                    ContainerQueryLayout {
                        gap: Some(Px(9.)),
                        ..ContainerQueryLayout::default()
                    },
                ),
            ],
        }),
    )
    .unwrap();
    for (width, active) in [
        (180., false),
        (200., true),
        (240., true),
        (180., false),
        (200., true),
    ] {
        tree.layout(pass(width, 80.));
        assert_eq!(tree.container_query_matches(host), Some(u8::from(active)));
        assert_eq!(tree.is_available(item), active);
        assert_eq!(geometry(&tree, tail).x, if active { 54. } else { 0. });
        assert_eq!(geometry(&tree, item).width, if active { 45. } else { 0. });
        assert!(!tree.needs_layout(&pass(width, 80.)));
    }
    tree.set_container_query_scope(host, None).unwrap();
    tree.layout(pass(200., 80.));
    assert!(!tree.is_available(group));
    assert_eq!(geometry(&tree, tail).x, 0.);
}

#[test]
fn outer_query_reprojects_a_nested_query_before_its_children_are_measured() {
    let mut tree = UiTree::new();
    let root = tree.spawn(NodeKind::Box, topology(Col, Fill, Fixed(Px(80.))));
    let nested = child(
        &mut tree,
        root,
        topology(Row, Fixed(Px(100.)), Fixed(Px(50.))),
    );
    let item = child(&mut tree, nested, fixed(12., 10.));
    let scope = |threshold, rules| ContainerQueryScope {
        breakpoints: vec![ContainerBreakpoint {
            predicate: ContainerPredicate {
                axis: LayoutAxis::X,
                comparison: ContainerComparison::AtLeast,
                threshold,
            },
            and: None,
        }],
        rules,
    };
    let rule = |target, layout| ContainerQueryRule {
        breakpoint: 0,
        priority: 0,
        target,
        layout,
    };
    tree.set_container_query_scope(
        nested,
        Some(scope(
            140.,
            vec![
                rule(
                    item,
                    ContainerQueryLayout {
                        w: Some(Fixed(Px(22.))),
                        ..ContainerQueryLayout::default()
                    },
                ),
                rule(
                    nested,
                    ContainerQueryLayout {
                        padding: Some(EdgeInsets::all(Px(6.))),
                        ..ContainerQueryLayout::default()
                    },
                ),
            ],
        )),
    )
    .unwrap();
    tree.set_container_query_scope(
        root,
        Some(scope(
            200.,
            vec![rule(
                nested,
                ContainerQueryLayout {
                    w: Some(Fixed(Px(160.))),
                    ..ContainerQueryLayout::default()
                },
            )],
        )),
    )
    .unwrap();
    for (width, active) in [
        (180., false),
        (200., true),
        (210., true),
        (180., false),
        (240., true),
    ] {
        tree.layout(pass(width, 80.));
        assert_eq!(tree.container_query_matches(nested), Some(u8::from(active)));
        assert_eq!(
            geometry(&tree, nested),
            Rect::new(0., 0., if active { 160. } else { 100. }, 50.)
        );
        assert_eq!(
            geometry(&tree, item),
            if active {
                Rect::new(6., 6., 22., 10.)
            } else {
                Rect::new(0., 0., 12., 10.)
            }
        );
        assert!(!tree.needs_layout(&pass(width, 80.)));
    }
    tree.append_child(root, item).unwrap();
    tree.layout(pass(240., 80.));
    assert_eq!(geometry(&tree, item), Rect::new(0., 50., 12., 10.));
}

#[test]
fn self_query_padding_does_not_oscillate_the_host_breakpoint() {
    for parent in [Row, Stack] {
        let mut tree = UiTree::new();
        let surface = tree.spawn(NodeKind::Box, topology(parent, Fill, Fill));
        let host = child(
            &mut tree,
            surface,
            topology(Row, Percent(50.), Fixed(Px(40.))),
        );
        let item = child(&mut tree, host, fixed(10., 10.));
        tree.set_container_query_scope(
            host,
            Some(query(
                ContainerComparison::Less,
                120.,
                host,
                ContainerQueryLayout {
                    padding: Some(EdgeInsets {
                        start: Px(70.),
                        end: Px(70.),
                        ..EdgeInsets::ZERO
                    }),
                    ..ContainerQueryLayout::default()
                },
            )),
        )
        .unwrap();
        for (width, active) in [(200., 1), (201., 1), (200., 1), (250., 0), (200., 1)] {
            tree.layout(pass(width, 60.));
            assert_eq!(
                tree.container_query_matches(host),
                Some(active),
                "{parent:?} at {width}px"
            );
            let shift = if active == 1 { 70. } else { 0. };
            assert_eq!(geometry(&tree, item).x, shift);
            assert_eq!(tree.layout_box_model(host).unwrap().content.x, shift);
        }
    }
}

#[test]
fn cancelling_exit_restores_the_latest_query_layout_on_descendants() {
    let mut tree = UiTree::new();
    let host = tree.spawn(NodeKind::Box, topology(Row, Fill, Fixed(Px(50.))));
    let branch = child(&mut tree, host, topology(Row, Fit, Fixed(Px(20.))));
    let item = child(&mut tree, branch, fixed(15., 10.));
    tree.set_container_query_scope(
        host,
        Some(query(
            ContainerComparison::AtLeast,
            200.,
            item,
            ContainerQueryLayout {
                w: Some(Fixed(Px(45.))),
                ..ContainerQueryLayout::default()
            },
        )),
    )
    .unwrap();
    tree.layout(pass(180., 50.));
    assert_eq!(geometry(&tree, item).width, 15.);
    assert!(tree.reserve_exit_snapshots(1));
    let exit = tree.begin_exit_snapshot(branch, 1).unwrap();
    tree.layout(pass(200., 50.));
    assert_eq!(tree.container_query_matches(host), Some(1));
    assert_eq!(geometry(&tree, item).width, 15.);
    assert!(tree.cancel_exit_snapshot(exit));
    tree.layout(pass(200., 50.));
    assert_eq!(geometry(&tree, item), Rect::new(0., 0., 45., 10.));
    assert_eq!(geometry(&tree, branch).width, 45.);
}

#[test]
fn stable_layout_reuses_warmed_storage_without_allocating() {
    let (mut tree, surface, panel, anchor, overlay) = portal_fixture();
    let host = tree
        .capture_portal_host(surface, panel, PortalClip::Surface, PortalModal::Local)
        .unwrap();
    tree.open_portal_overlay(
        host,
        Layer::new(overlay, LayerKind::Persistent),
        Some(AnchorPlacementSpec {
            target: anchor,
            placement: AnchorPlacement::Bottom,
            offset: [0.; 2],
            flip: true,
            clamp_to_viewport: true,
        }),
    )
    .unwrap();
    tree.layout(pass(200., 160.));
    tree.clear_dirty();
    let allocs = measure(|| {
        for _ in 0..10 {
            tree.layout(pass(200., 160.));
        }
    });
    assert_eq!(allocs.count_total, 0);
    assert_eq!(allocs.count_current, 0);
}

#[test]
fn a_twenty_level_transformed_clip_chain_projects_exactly_without_allocating() {
    let mut tree = UiTree::new();
    let surface = tree.spawn(NodeKind::Box, topology(Stack, Fill, Fill));
    let clip_style = || {
        topology(Stack, Fixed(Px(100.)), Fixed(Px(100.))).with(|style| {
            style.overflow_x = Overflow::Clip;
            style.overflow_y = Overflow::Clip;
        })
    };
    let translate = |distance| Transform2d {
        translate: [distance; 2],
        ..Transform2d::default()
    };
    let outer_clip = child(&mut tree, surface, clip_style());
    let mut deepest = outer_clip;
    for depth in 0..20 {
        if depth != 0 {
            deepest = child(&mut tree, deepest, clip_style());
        }
        tree.node_mut(deepest)
            .unwrap()
            .set_transform(translate(1.))
            .unwrap();
    }
    let anchor = child(
        &mut tree,
        deepest,
        fixed(16., 20.).with(|style| {
            style.offset_x = Some(Px(75.));
            style.offset_y = Some(Px(75.));
        }),
    );
    let popup = child(&mut tree, surface, fixed(12., 10.));
    let mut request = OpenPresentation::surface(surface, Layer::new(popup, LayerKind::Persistent));
    request.floating = Some(FloatingSpec {
        placement: AnchorPlacement::BottomEnd,
        ..bottom_start_floating(PlacementTarget::Anchor(anchor), &[PlacementStep::Hide])
    });
    tree.open_presentation(request).unwrap();
    tree.layout(pass(240., 180.));

    let mut sample = |distance| {
        assert!(
            tree.node_mut(outer_clip)
                .unwrap()
                .set_transform(translate(distance))
                .unwrap()
        );
        tree.reconcile_pointer_hover(surface);
        let placed = tree.layer_placement(popup).unwrap();
        assert_eq!(placed.anchor_point, [100. + distance; 2]);
        assert_eq!(
            placed.surface_bounds(),
            Rect::new(88. + distance, 100. + distance, 12., 10.)
        );
        assert!(!placed.visibility().reference_hidden);
    };
    sample(2.);
    sample(1.);
    let allocs = measure(|| {
        for _ in 0..10 {
            sample(2.);
            sample(1.);
        }
    });
    assert_eq!(allocs.bytes_total, 0);
    assert_eq!(allocs.count_total, 0);
}

#[test]
fn mixed_polygon_and_rounded_ancestor_clips_hide_and_retire_disjoint_anchor() {
    let mut tree = UiTree::new();
    let surface = tree.spawn(NodeKind::Box, topology(Stack, Fill, Fill));
    let circle = child(
        &mut tree,
        surface,
        topology(Stack, Fixed(Px(100.)), Fixed(Px(100.))).with(|style| {
            style.clip_children = true;
            style.corners = fret_render::Corners::all(50.0);
        }),
    );
    let triangle = child(
        &mut tree,
        circle,
        topology(Stack, Fixed(Px(100.)), Fixed(Px(100.))).with(|style| {
            assert!(style.apply_property(
                "clip-path",
                &UiValue::Str("polygon(0% 0%, 24% 0%, 0% 24%)".into())
            ));
        }),
    );
    let anchor = child(&mut tree, triangle, fixed(100., 100.));
    let popup = child(&mut tree, surface, fixed(20., 12.));
    let auto_close = child(&mut tree, surface, fixed(20., 12.));
    open_reference_visibility_popup(
        &mut tree,
        surface,
        None,
        Layer::new(popup, LayerKind::Persistent),
        anchor,
    );
    open_reference_visibility_popup(
        &mut tree,
        surface,
        None,
        Layer::new(auto_close, LayerKind::Popover).with(|layer| layer.hide_when_detached = true),
        anchor,
    );
    tree.layout(pass(100., 100.));
    assert!(
        tree.layer_placement(popup)
            .unwrap()
            .visibility()
            .reference_hidden
    );
    assert_eq!(tree.opening_id(auto_close), None);
}

#[test]
fn disjoint_nested_rounded_circles_with_polygon_clip_hide_and_retire_anchor() {
    let mut tree = UiTree::new();
    let surface = tree.spawn(NodeKind::Box, topology(Stack, Fill, Fill));
    let circle_a = child(
        &mut tree,
        surface,
        topology(Stack, Fixed(Px(100.)), Fixed(Px(100.))).with(|style| {
            style.clip_children = true;
            style.corners = fret_render::Corners::all(50.0);
        }),
    );
    let circle_b = child(
        &mut tree,
        circle_a,
        topology(Stack, Fixed(Px(100.)), Fixed(Px(100.))).with(|style| {
            style.offset_x = Some(Px(80.));
            style.offset_y = Some(Px(80.));
            style.clip_children = true;
            style.corners = fret_render::Corners::all(50.0);
        }),
    );
    let poly = child(
        &mut tree,
        circle_b,
        topology(Stack, Fixed(Px(20.)), Fixed(Px(20.))).with(|style| {
            assert!(style.apply_property(
                "clip-path",
                &UiValue::Str("polygon(0% 0%, 100% 0%, 100% 100%, 0% 100%)".into())
            ));
        }),
    );
    let anchor = child(&mut tree, poly, fixed(20., 20.));
    let popup = child(&mut tree, surface, fixed(20., 12.));
    let auto_close = child(&mut tree, surface, fixed(20., 12.));
    open_reference_visibility_popup(
        &mut tree,
        surface,
        None,
        Layer::new(popup, LayerKind::Persistent),
        anchor,
    );
    open_reference_visibility_popup(
        &mut tree,
        surface,
        None,
        Layer::new(auto_close, LayerKind::Popover).with(|layer| layer.hide_when_detached = true),
        anchor,
    );
    tree.layout(pass(200., 200.));
    assert!(
        tree.layer_placement(popup)
            .unwrap()
            .visibility()
            .reference_hidden
    );
    assert_eq!(tree.opening_id(auto_close), None);
}
