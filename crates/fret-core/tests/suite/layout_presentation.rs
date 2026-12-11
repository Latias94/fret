use super::common::fixed;

use fret_core::layout::{
    AlignItems, Direction, Display, FlexDirection, LayoutPass, Length, Overflow, OverflowAnchor,
    Position, ScrollMode, Size, ViewportMetrics,
};
use fret_core::paint::{PaintCache, extract_draw_list};
use fret_core::text::TextLayoutCache;
use fret_core::{
    ClipPath, FlipMode, NodeId, NodeKind, NodeStyle, UiTree, UiValue,
    behaviors::{Curve, MotionProperty, TransitionSpec},
};
use fret_render::{
    Affine2d, BorderWidths, ClipShape, Color, Corners, DrawCmd, DrawList, PixelSnap, Rect,
    SnapMode, UvRect,
};

fn pass<'a>() -> LayoutPass<'a> {
    LayoutPass::new(ViewportMetrics::new([300.0, 200.0]))
}

fn draw(tree: &UiTree, root: NodeId) -> DrawList {
    let mut list = DrawList::new();
    extract_draw_list(
        tree,
        root,
        &mut TextLayoutCache::new(),
        &mut PaintCache::new(),
        1.0,
        &mut list,
    );
    assert!(list.is_balanced());
    list
}

fn preserves_edges(list: &DrawList) -> bool {
    list.commands().iter().any(|command| {
        matches!(*command, DrawCmd::PushTransform(id) if list.transform_snap(id) == Some(SnapMode::Preserve))
    })
}

const LINEAR: TransitionSpec = TransitionSpec {
    duration: 1.0,
    curve: Curve::Linear,
};

fn translate_x(tree: &mut UiTree, node: NodeId, value: f64) {
    assert!(
        tree.node_mut(node)
            .unwrap()
            .apply_property("translate-x", &UiValue::from(value))
    );
}

#[test]
fn deep_flex_and_grid_layouts_fit_a_one_mebibyte_stack() {
    std::thread::Builder::new()
        .stack_size(1024 * 1024)
        .spawn(|| {
            for display in [Display::Flex, Display::Grid] {
                let mut tree = UiTree::new();
                let style = fixed(100.0, 100.0).with(|style| style.display = display);
                let root = tree.spawn(NodeKind::Box, style.clone());
                let mut branch = root;
                let mut movable = root;
                let mut checkpoints = Vec::new();
                for depth in 1..=640 {
                    let mut style = style.clone();
                    if depth == 1 {
                        style.overflow_x = Overflow::Clip;
                        style.overflow_y = Overflow::Clip;
                    }
                    branch = tree.spawn_child(branch, NodeKind::Box, style).unwrap();
                    if [64, 128].contains(&depth) {
                        checkpoints.push(branch);
                    }
                    if depth == 632 {
                        movable = branch;
                    }
                }
                tree.layout(pass());
                assert_eq!(tree.len(), 641);
                assert_eq!(tree.bounds(root).unwrap().width, 100.0);
                assert_eq!(tree.local_bounds(branch).unwrap().width, 100.0);
                for checkpoint in checkpoints {
                    assert_eq!(tree.local_bounds(checkpoint).unwrap().width, 100.0);
                }
                for width in [80.0, 100.0] {
                    tree.node_mut(branch)
                        .unwrap()
                        .edit_style(|style| style.width = Length::Px(width))
                        .unwrap();
                    tree.layout(pass());
                    assert_eq!(tree.local_bounds(branch).unwrap().width, width);
                }
                tree.append_child(root, movable).unwrap();
                tree.layout(pass());
                assert_eq!(tree.local_bounds(branch).unwrap().width, 100.0);
            }
        })
        .unwrap()
        .join()
        .unwrap();
}

#[test]
fn fit_content_row_limit_keeps_intrinsic_width_under_definite_available_space() {
    let mut tree = UiTree::new();
    let root = tree.spawn(
        NodeKind::Box,
        fixed(120.0, 80.0).with(|style| {
            style.flex_direction = FlexDirection::Column;
            style.align_items = AlignItems::START;
        }),
    );
    let row = tree
        .spawn_child(root, NodeKind::Box, NodeStyle::default())
        .unwrap();
    let growing = tree
        .spawn_child(
            row,
            NodeKind::Text("measured".into()),
            NodeStyle::default().with(|style| {
                style.flex_grow = 1.0;
                style.flex_basis = Length::Px(0.0);
                style.min_width = Length::Px(0.0);
            }),
        )
        .unwrap();
    let fixed_sibling = tree
        .spawn_child(row, NodeKind::Box, fixed(18.0, 16.0))
        .unwrap();
    let layout = |tree: &mut UiTree| {
        tree.layout(pass().with_measure(&mut |_, _, _, _, _| Size {
            width: 52.0,
            height: 16.0,
        }));
    };
    layout(&mut tree);
    assert_eq!(tree.local_bounds(row).unwrap().width, 70.0);
    assert_eq!(tree.local_bounds(growing).unwrap().width, 52.0);
    assert_eq!(tree.local_bounds(fixed_sibling).unwrap().x, 52.0);

    tree.node_mut(row)
        .unwrap()
        .edit_style(|style| style.width = Length::Px(120.0))
        .unwrap();
    layout(&mut tree);
    assert_eq!(tree.local_bounds(row).unwrap().width, 120.0);
    assert_eq!(tree.local_bounds(growing).unwrap().width, 102.0);
    assert_eq!(tree.local_bounds(fixed_sibling).unwrap().x, 102.0);
}

fn emitted_quad(list: &DrawList, color: Color) -> (Rect, Affine2d, BorderWidths, Corners) {
    let mut stack = vec![Affine2d::IDENTITY];
    for command in list.commands() {
        let world = *stack.last().unwrap();
        match *command {
            DrawCmd::PushTransform(id) => {
                let [x, y, _, t] = *list.transform(id).unwrap();
                stack.push(world.compose(Affine2d::from_cols(
                    [x[0], x[1]],
                    [y[0], y[1]],
                    [t[0], t[1]],
                )));
            }
            DrawCmd::PopTransform => {
                stack.pop();
            }
            DrawCmd::SdfQuad {
                bounds,
                fill,
                border_width,
                paint,
                ..
            } if fill == color => {
                let corners = paint
                    .map(|id| list.quad_paint(id).unwrap().corners)
                    .unwrap_or_default();
                return (bounds, world, border_width, corners);
            }
            _ => {}
        }
    }
    panic!("missing quad {color:?}");
}

#[test]
fn flip_paint_redraws_box_corners_and_border_and_only_translates_children() {
    for mode in [FlipMode::Redraw, FlipMode::Scale] {
        let mut tree = UiTree::new();
        let root = tree.spawn(NodeKind::Box, fixed(240.0, 100.0));
        let panel = tree
            .spawn_child(
                root,
                NodeKind::Box,
                fixed(20.25, 30.0).with(|style| {
                    style.position = Position::Absolute;
                    style.inset.left = Some(Length::Px(10.25));
                    style.background = Color::WHITE;
                    style.border_width = 1.0;
                    style.border_color = Color::BLACK;
                    style.corners = Corners::all(4.0);
                }),
            )
            .unwrap();
        let child = tree
            .spawn_child(
                panel,
                NodeKind::Box,
                fixed(7.0, 9.0).with(|style| {
                    style.position = Position::Absolute;
                    style.inset.left = Some(Length::Px(3.0));
                    style.background = Color::BLACK;
                }),
            )
            .unwrap();
        tree.layout(pass());
        tree.set_layout_transition_with_mode(
            panel,
            Some(TransitionSpec {
                duration: 1.0,
                curve: Curve::Linear,
            }),
            mode,
        );
        tree.node_mut(panel)
            .unwrap()
            .edit_style(|style| {
                style.inset.left = Some(Length::Px(30.75));
                style.width = Length::Px(40.25);
            })
            .unwrap();
        tree.layout(pass());
        assert!(tree.tick_animations(0.5));
        let list = draw(&tree, root);
        let (bounds, world, border_width, corners) = emitted_quad(&list, Color::WHITE);
        let (child_bounds, child_world, _, _) = emitted_quad(&list, Color::BLACK);
        assert_eq!(corners, Corners::all(4.0));
        assert!(preserves_edges(&list));
        assert!(PixelSnap::new(1.0, world).is_some());
        let projected = world.bounds(bounds);
        assert!((projected.x - 20.5).abs() < 0.0001);
        assert!((projected.width - 30.5).abs() < 0.0001);
        let child_width = child_world.bounds(child_bounds).width;
        let transform_width = tree
            .world_affine(child)
            .unwrap()
            .bounds(Rect::new(0.0, 0.0, 7.0, 9.0))
            .width;
        if mode == FlipMode::Redraw {
            assert_eq!(border_width, BorderWidths::all(1.0));
            assert!((bounds.width - projected.width).abs() < 0.0001);
            assert!((child_width - 7.0).abs() < 0.0001);
            assert!((transform_width - 7.0).abs() < 0.0001);
        } else {
            let scale = 30.25 / 40.25;
            assert_eq!(world.to_cols_array()[0], scale);
            assert!((border_width.0[0] * scale - 1.0).abs() < 0.0001);
            assert!(child_width < 6.0);
            assert!(transform_width < 6.0);
        }
    }
}

#[test]
fn translating_quads_keep_fractional_edges_until_the_snapped_rest_pose() {
    let mut tree = UiTree::new();
    let node = tree.spawn(
        NodeKind::Box,
        fixed(22.25, 20.0).with(|style| style.background = Color::WHITE),
    );
    tree.layout(pass());
    tree.set_transitions(
        node,
        &[(
            fret_core::behaviors::MotionProperty::TranslateX,
            TransitionSpec {
                duration: 1.0,
                curve: Curve::Linear,
            },
        )],
    );
    assert!(
        tree.node_mut(node)
            .unwrap()
            .apply_property("translate-x", &UiValue::from(7.55))
    );
    let quad = |tree: &UiTree| {
        let list = draw(tree, node);
        let (bounds, world, ..) = emitted_quad(&list, Color::WHITE);
        let snap = (!preserves_edges(&list))
            .then(|| PixelSnap::new(1.0, world))
            .flatten();
        (
            world.bounds(snap.map_or(bounds, |snap| snap.rect(bounds))),
            snap.is_some(),
        )
    };
    assert!(tree.tick_animations(0.99));
    let (before, snapped) = quad(&tree);
    assert!(!snapped);
    assert!(before.x > 7.8 && before.x < 8.0);
    assert!(tree.tick_animations(0.001));
    let (after, snapped) = quad(&tree);
    assert!(!snapped);
    assert!(after.x > before.x && after.x - before.x < 0.01);
    assert!(tree.tick_animations(0.01));
    let (rest, snapped) = quad(&tree);
    assert!(snapped);
    assert_eq!(rest.x, 8.0);
    assert_eq!(rest.x + rest.width, 30.0);
    assert!((rest.x - after.x).abs() < 0.08);
}

#[test]
fn a_translation_that_crosses_identity_keeps_its_edge_correction() {
    let mut tree = UiTree::new();
    let node = tree.spawn(
        NodeKind::Box,
        fixed(22.25, 20.0).with(|style| style.background = Color::WHITE),
    );
    tree.layout(pass());
    assert!(
        tree.node_mut(node)
            .unwrap()
            .apply_property("translate-x", &UiValue::from(-0.25))
    );
    tree.set_transitions(
        node,
        &[(
            fret_core::behaviors::MotionProperty::TranslateX,
            TransitionSpec {
                duration: 1.0,
                curve: Curve::Linear,
            },
        )],
    );
    assert!(
        tree.node_mut(node)
            .unwrap()
            .apply_property("translate-x", &UiValue::from(0.75))
    );
    assert!(tree.tick_animations(0.25));
    assert!(tree.transform(node).is_none());
    let list = draw(&tree, node);
    let (bounds, world, ..) = emitted_quad(&list, Color::WHITE);
    assert!(preserves_edges(&list));
    assert!(PixelSnap::new(1.0, world).is_some());
    assert_eq!(world.point([bounds.x, bounds.y])[0], 0.25);
}

#[test]
fn glide_reversal_inherits_displayed_correction_with_a_caller_managed_pixel_grid() {
    for origin in [[0.0; 2], [0.25, 0.0]] {
        let mut tree = UiTree::new();
        let node = tree.spawn(
            NodeKind::Box,
            NodeStyle::default().with(|style| style.background = Color::WHITE),
        );
        tree.node_mut(node)
            .unwrap()
            .set_bounds(Rect::new(0.0, 0.0, 20.0, 20.0))
            .unwrap();
        assert!(tree.set_screen_pixel_grid(node, 1.0, origin));
        tree.set_transitions(node, &[(MotionProperty::TranslateX, LINEAR)]);
        let moving = |tree: &UiTree| {
            let list = draw(tree, node);
            assert_eq!(list.pixel_origin(), origin);
            assert!(preserves_edges(&list));
            let (bounds, world, ..) = emitted_quad(&list, Color::WHITE);
            assert!(PixelSnap::new(1.0, world).is_some());
            world.bounds(bounds)
        };
        translate_x(&mut tree, node, 1.0);
        assert!(tree.tick_animations(0.5));
        let before = moving(&tree);
        assert!((before.x - (0.5 - origin[0])).abs() < 1e-5);
        translate_x(&mut tree, node, 0.0);
        assert_eq!(moving(&tree), before);
        assert!(tree.tick_animations(0.125));
        let before = moving(&tree);
        translate_x(&mut tree, node, 1.0);
        assert_eq!(moving(&tree), before);
    }
}

#[test]
fn text_and_vector_icons_use_their_own_glide_endpoints() {
    use fret_core::paint::inspect_text_runs;
    use fret_render::{GlyphRunSource, Icon, IconPath, IconStyle};

    let mut tree = UiTree::new();
    let root = tree.spawn(NodeKind::Box, NodeStyle::default());
    tree.node_mut(root)
        .unwrap()
        .set_bounds(Rect::new(0.0, 0.0, 100.0, 80.0))
        .unwrap();
    let label = tree
        .spawn_child(root, NodeKind::Text("A".into()), NodeStyle::default())
        .unwrap();
    let icon = tree
        .spawn_child(
            root,
            NodeKind::Icon(Icon::new([IconPath::new("M0 0H24V24H0Z", IconStyle::Fill)])),
            NodeStyle::default(),
        )
        .unwrap();
    tree.node_mut(label)
        .unwrap()
        .set_bounds(Rect::new(0.49, 0.0, 50.0, 20.0))
        .unwrap();
    tree.node_mut(icon)
        .unwrap()
        .set_bounds(Rect::new(12.0, 25.0, 24.0, 24.0))
        .unwrap();
    assert!(tree.set_screen_pixel_grid(root, 1.0, [0.0; 2]));
    let mut text = TextLayoutCache::new();
    assert!(text.register_font_bytes(ttf_noto_sans::REGULAR) > 0);
    let mut paint = PaintCache::new();
    let mut list = DrawList::new();
    let mut positions = |tree: &UiTree| {
        extract_draw_list(tree, root, &mut text, &mut paint, 1.0, &mut list);
        let mut pen = None;
        inspect_text_runs(tree, root, &mut text, &list, 1.0, |node, run, _| {
            assert_eq!(node, label);
            let glyph = run.glyphs[0];
            pen = Some(
                run.affine()
                    .unwrap()
                    .point([glyph.x + run.offset[0], glyph.y + run.offset[1]])[0],
            );
        });
        let mut stack = vec![(Affine2d::IDENTITY, SnapMode::Pixel)];
        for command in list.commands() {
            let (world, snap) = *stack.last().unwrap();
            match *command {
                DrawCmd::PushTransform(id) => {
                    let [x, y, _, t] = *list.transform(id).unwrap();
                    stack.push((
                        world.compose(Affine2d::from_cols(
                            [x[0], x[1]],
                            [y[0], y[1]],
                            [t[0], t[1]],
                        )),
                        snap.inherit(list.transform_snap(id).unwrap()),
                    ));
                }
                DrawCmd::PopTransform => {
                    stack.pop();
                }
                DrawCmd::GlyphRun {
                    source: GlyphRunSource::Icon { index, bounds },
                    ..
                } => {
                    let fit = list.icons()[index as usize].fit_rect(bounds);
                    let fit = if snap == SnapMode::Pixel {
                        PixelSnap::new(1.0, world).unwrap().rect(fit)
                    } else {
                        fit
                    };
                    return [pen.unwrap(), world.bounds(fit).x];
                }
                _ => {}
            }
        }
        panic!("missing icon draw");
    };
    let start = positions(&tree);
    for node in [label, icon] {
        tree.set_transitions(node, &[(MotionProperty::TranslateX, LINEAR)]);
    }
    translate_x(&mut tree, label, 0.02);
    translate_x(&mut tree, icon, 1.4);
    assert_eq!(positions(&tree), start);
    assert!(tree.tick_animations(0.5));
    let middle = positions(&tree);
    for (x, start) in middle.into_iter().zip(start) {
        assert!((x - start - 0.5).abs() < 1e-5, "{middle:?}");
    }
    assert!(tree.tick_animations(0.499));
    let last = positions(&tree);
    assert!(tree.tick_animations(0.01));
    let rest = positions(&tree);
    for ((before, after), start) in last.into_iter().zip(rest).zip(start) {
        assert!((before - after).abs() < 0.01);
        assert_eq!(after - start, 1.0);
    }
}

#[test]
fn redraw_preserves_fixed_polygon_edges_and_child_projection() {
    let mut tree = UiTree::new();
    let root = tree.spawn(NodeKind::Box, fixed(300.0, 80.0));
    let panel = tree
        .spawn_child(
            root,
            NodeKind::Box,
            fixed(20.0, 40.0).with(|style| {
                style.position = Position::Absolute;
                style.inset.left = Some(Length::Px(100.0));
                style.background = Color::WHITE;
                style.clip_path =
                    ClipPath::parse("polygon(0px 0px, 10px 0px, 10px 40px, 0px 40px)").unwrap();
                style.overflow_x = Overflow::Clip;
                style.overflow_y = Overflow::Clip;
                style.border_width = 1.0;
                style.corners = Corners::all(4.0);
            }),
        )
        .unwrap();
    let child = tree
        .spawn_child(
            panel,
            NodeKind::Box,
            fixed(10.0, 12.0).with(|style| {
                style.position = Position::Absolute;
                style.inset.left = Some(Length::Px(0.0));
                style.inset.top = Length::Px(8.0);
                style.background = Color::BLACK;
            }),
        )
        .unwrap();
    tree.layout(pass());
    tree.set_layout_transition(panel, Some(LINEAR));
    tree.node_mut(panel)
        .unwrap()
        .edit_style(|style| style.width = Length::Px(100.0))
        .unwrap();
    tree.layout(pass());
    assert!(tree.tick_animations(0.375));
    let list = draw(&tree, root);
    let (bounds, world, _, corners) = emitted_quad(&list, Color::WHITE);
    assert_eq!(world.bounds(bounds), Rect::new(100.0, 0.0, 50.0, 40.0));
    assert_eq!(corners, Corners::all(4.0));
    assert_eq!(tree.hit_test(root, [107.0, 12.0]), Some(child));
    assert_ne!(tree.hit_test(root, [111.0, 12.0]), Some(child));
    assert_eq!(
        list.commands()
            .iter()
            .filter(|cmd| matches!(cmd, DrawCmd::PushClip(_)))
            .count(),
        2
    );
    let local = tree.local_bounds(child).unwrap();
    let via_parent = tree
        .child_homography(panel)
        .unwrap()
        .point([local.x, local.y])
        .unwrap();
    assert_eq!(
        via_parent,
        tree.world_affine(child).unwrap().point([0.0, 0.0])
    );
    assert_eq!(via_parent[0], 100.0 + local.x);
}

#[test]
fn a_collapsed_redraw_box_still_hits_visible_overflow() {
    let mut tree = UiTree::new();
    let root = tree.spawn(NodeKind::Box, fixed(300.0, 80.0));
    let panel = tree
        .spawn_child(root, NodeKind::Box, fixed(100.0, 40.0))
        .unwrap();
    let child = tree
        .spawn_child(
            panel,
            NodeKind::Box,
            fixed(10.0, 12.0).with(|style| {
                style.position = Position::Absolute;
                style.inset.left = Some(Length::Px(20.0));
                style.background = Color::WHITE;
            }),
        )
        .unwrap();
    tree.layout(pass());
    tree.set_layout_transition(
        panel,
        Some(TransitionSpec {
            duration: 1.0,
            curve: Curve::CubicBezier(0.25, 3.0, 0.75, 3.0),
        }),
    );
    tree.node_mut(panel)
        .unwrap()
        .edit_style(|style| style.width = Length::Px(10.0))
        .unwrap();
    tree.layout(pass());
    assert!(tree.tick_animations(0.5));
    assert_eq!(tree.flip_state(panel).unwrap().bounds.width, 0.0);
    assert_eq!(tree.hit_test(root, [22.0, 4.0]), Some(child));
    assert_eq!(emitted_quad(&draw(&tree, root), Color::WHITE).0.width, 10.0);
}

#[test]
fn reveal_preserves_children_moves_siblings_and_clips_at_zero() {
    for display in [Display::Flex, Display::Grid] {
        let mut tree = UiTree::new();
        let root = tree.spawn(
            NodeKind::Box,
            fixed(160.0, 160.0).with(|style| {
                style.display = display;
                style.flex_direction = FlexDirection::Column;
                style.align_content = Some(fret_core::layout::AlignContent::START);
            }),
        );
        let panel = tree
            .spawn_child(
                root,
                NodeKind::Box,
                fixed(90.0, 80.0).with(|style| {
                    style.reveal_height = Some(0.5);
                    style.padding = fret_core::layout::EdgeInsets::all(Length::Px(4.0));
                    style.border_width = 2.0;
                    style.flex_direction = FlexDirection::Column;
                }),
            )
            .unwrap();
        let child = tree
            .spawn_child(
                panel,
                NodeKind::Box,
                fixed(70.0, 68.0).with(|style| {
                    style.background = Color::WHITE;
                }),
            )
            .unwrap();
        let next = tree
            .spawn_child(root, NodeKind::Box, fixed(90.0, 15.0))
            .unwrap();
        tree.layout(pass());
        assert_eq!(tree.local_bounds(panel).unwrap().height, 40.0);
        assert_eq!(
            tree.local_bounds(child),
            Some(Rect::new(6.0, 6.0, 70.0, 68.0))
        );
        assert_eq!(tree.local_bounds(next).unwrap().y, 40.0);
        assert_eq!(tree.layout_metrics(panel)[3], 68.0);
        assert_eq!(tree.hit_test(root, [10.0, 30.0]), Some(child));
        assert_ne!(tree.hit_test(root, [10.0, 60.0]), Some(child));
        let list = draw(&tree, root);
        assert!(list.commands().iter().any(|cmd| matches!(cmd, DrawCmd::PushClip(ClipShape::Box(shape)) if !shape.resolve(None).contains([10.0, 60.0]))));

        assert!(
            tree.node_mut(panel)
                .unwrap()
                .apply_property("reveal-height", &UiValue::F64(-0.25))
        );
        tree.layout(pass());
        assert_eq!(tree.local_bounds(panel).unwrap().height, 0.0);
        assert_eq!(tree.local_bounds(next).unwrap().y, 0.0);
        assert_eq!(tree.local_bounds(child).unwrap().height, 68.0);
        assert_ne!(tree.hit_test(root, [10.0, 10.0]), Some(child));
        assert!(
            !draw(&tree, root)
                .commands()
                .iter()
                .any(|cmd| matches!(cmd, DrawCmd::SdfQuad { fill, .. } if *fill == Color::WHITE))
        );
    }
}

#[test]
fn sticky_scroll_updates_draw_and_hit_and_respects_the_containing_block() {
    let mut tree = UiTree::new();
    let root = tree.spawn(
        NodeKind::Box,
        fixed(100.0, 60.0).with(|style| {
            style.overflow_y = Overflow::Scroll;
            style.flex_direction = FlexDirection::Column;
        }),
    );
    let section = tree
        .spawn_child(
            root,
            NodeKind::Box,
            fixed(100.0, 100.0).with(|style| {
                style.flex_direction = FlexDirection::Column;
            }),
        )
        .unwrap();
    tree.spawn_child(section, NodeKind::Box, fixed(90.0, 20.0))
        .unwrap();
    let sticky = tree
        .spawn_child(
            section,
            NodeKind::Box,
            fixed(90.0, 20.0).with(|style| {
                style.position = Position::Sticky;
                style.inset.top = Length::Percent(10.0);
                style.background = Color::WHITE;
            }),
        )
        .unwrap();
    tree.spawn_child(root, NodeKind::Box, fixed(100.0, 200.0))
        .unwrap();
    tree.layout(pass());
    assert_eq!(tree.bounds(sticky).unwrap().y, 20.0);
    assert!(tree.set_scroll_offset(root, [0.0, 50.0]));
    assert!(!tree.needs_layout(&pass()));
    assert_eq!(
        tree.visual_bounds(sticky),
        Some(Rect::new(0.0, 6.0, 90.0, 20.0))
    );
    assert_eq!(tree.hit_test(root, [10.0, 8.0]), Some(sticky));
    let list = draw(&tree, root);
    let mut transform_y = vec![0.0];
    let mut painted = None;
    for cmd in list.commands() {
        match *cmd {
            DrawCmd::PushTransform(id) => {
                transform_y.push(transform_y.last().unwrap() + list.transform(id).unwrap()[3][1])
            }
            DrawCmd::PopTransform => {
                transform_y.pop();
            }
            DrawCmd::SdfQuad { bounds, fill, .. } if fill == Color::WHITE => {
                painted = Some(bounds.y + transform_y.last().unwrap())
            }
            _ => {}
        }
    }
    assert_eq!(painted, Some(6.0));
    assert!(tree.set_scroll_offset(root, [0.0, 88.0]));
    assert_eq!(tree.visual_bounds(sticky).unwrap().y, -8.0);
}

#[test]
fn sticky_resolves_insets_in_transformed_scrollport_space() {
    let mut tree = UiTree::new();
    let root = tree.spawn(
        NodeKind::Box,
        fixed(100.0, 60.0).with(|style| {
            style.overflow_y = Overflow::Scroll;
            style.flex_direction = FlexDirection::Column;
        }),
    );
    let section = tree
        .spawn_child(
            root,
            NodeKind::Box,
            fixed(100.0, 150.0).with(|style| {
                style.flex_direction = FlexDirection::Column;
            }),
        )
        .unwrap();
    tree.spawn_child(section, NodeKind::Box, fixed(90.0, 50.0))
        .unwrap();
    let sticky = tree
        .spawn_child(
            section,
            NodeKind::Box,
            fixed(90.0, 20.0).with(|style| {
                style.position = Position::Sticky;
                style.inset.top = Length::Px(6.0);
            }),
        )
        .unwrap();
    tree.layout(pass());
    assert!(tree.set_scroll_offset(root, [0.0, 40.0]));
    assert_eq!(tree.visual_bounds(sticky).unwrap().y, 10.0);

    assert!(
        tree.node_mut(section)
            .unwrap()
            .apply_property("translate-y", &UiValue::I64(-30))
    );
    assert!(!tree.needs_layout(&pass()));
    assert_eq!(tree.visual_bounds(sticky).unwrap().y, 6.0);
    assert!(tree.set_scroll_offset(root, [0.0, 70.0]));
    assert_eq!(tree.visual_bounds(sticky).unwrap().y, 6.0);
    assert_eq!(tree.hit_test(root, [10.0, 9.0]), Some(sticky));
}

#[test]
fn sticky_prefers_inline_start_when_opposing_insets_conflict() {
    for (direction, expected_x) in [(Direction::Ltr, 20.0), (Direction::Rtl, 10.0)] {
        let mut tree = UiTree::new();
        tree.set_root_language(direction, None);
        let root = tree.spawn(
            NodeKind::Box,
            fixed(100.0, 60.0).with(|style| {
                style.overflow_x = Overflow::Scroll;
                style.flex_direction = FlexDirection::Column;
                style.align_items = AlignItems::CENTER;
            }),
        );
        let section = tree
            .spawn_child(
                root,
                NodeKind::Box,
                fixed(160.0, 40.0).with(|style| {
                    style.flex_direction = FlexDirection::Column;
                    style.align_items = AlignItems::CENTER;
                }),
            )
            .unwrap();
        let sticky = tree
            .spawn_child(
                section,
                NodeKind::Box,
                fixed(70.0, 20.0).with(|style| {
                    style.position = Position::Sticky;
                    style.inset.left = Some(Length::Px(20.0));
                    style.inset.right = Some(Length::Px(20.0));
                }),
            )
            .unwrap();
        tree.layout(LayoutPass::new(ViewportMetrics::new([100.0, 60.0])));
        assert_eq!(tree.bounds(sticky).unwrap().x, 15.0);
        assert_eq!(tree.visual_bounds(sticky).unwrap().x, expected_x);
    }
}

#[test]
fn reserve_keeps_gutters_stable_and_excludes_them_from_child_hits() {
    let mut tree = UiTree::new();
    let root = tree.spawn(
        NodeKind::Box,
        fixed(100.0, 80.0).with(|style| {
            style.overflow_y = Overflow::Scroll;
            style.scroll_mode = ScrollMode::Reserve;
            style.flex_direction = FlexDirection::Column;
        }),
    );
    let child = tree
        .spawn_child(
            root,
            NodeKind::Box,
            NodeStyle::default().with(|style| {
                style.height = Length::Px(40.0);
                style.flex_shrink = 0.0;
            }),
        )
        .unwrap();
    tree.layout(pass());
    let viewport = Rect::new(0.0, 0.0, 88.0, 80.0);
    assert_eq!(tree.scroll_viewport_rect(root), Some(viewport));
    assert_eq!(tree.content_bounds(root), Some(viewport));
    assert_eq!(tree.scroll_limit(root), [0.0, 0.0]);
    assert_eq!(tree.bounds(child).unwrap().width, 88.0);
    assert!(
        tree.node_mut(child)
            .unwrap()
            .apply_property("height", &UiValue::I64(240))
    );
    tree.layout(pass());
    assert_eq!(tree.bounds(child).unwrap().width, 88.0);
    assert_eq!(tree.scroll_viewport_rect(root), Some(viewport));
    assert_eq!(tree.scroll_limit(root), [0.0, 160.0]);
    assert!(
        tree.node_mut(child)
            .unwrap()
            .apply_property("width", &UiValue::I64(100))
    );
    tree.layout(pass());
    assert_eq!(tree.bounds(child).unwrap().width, 100.0);
    assert_eq!(tree.hit_test(root, [86.0, 20.0]), Some(child));
    assert_ne!(tree.hit_test(root, [92.0, 20.0]), Some(child));
    assert!(draw(&tree, root).commands().iter().any(|cmd| matches!(cmd,
        DrawCmd::PushClip(ClipShape::Box(shape))
            if shape.resolve(None).contains([86.0, 20.0]) && !shape.resolve(None).contains([92.0, 20.0])
    )));
}

#[test]
fn scroll_content_extent_sets_signed_limits_and_gutters_without_children() {
    let mut tree = UiTree::new();
    tree.set_root_language(Direction::Rtl, None);
    let root = tree.spawn(
        NodeKind::Box,
        fixed(100.0, 80.0).with(|style| {
            style.overflow_x = Overflow::Auto;
            style.overflow_y = Overflow::Auto;
        }),
    );
    tree.node_mut(root)
        .unwrap()
        .set_scroll_content_extent([210.0, 120.0])
        .unwrap();
    tree.layout(pass());
    assert_eq!(tree.scroll_limit(root), [-122.0, 52.0]);
    assert_eq!(tree.layout_metrics(root), [100.0, 80.0, 210.0, 120.0]);
    assert!(tree.children(root).is_empty());
    assert!(tree.set_scroll_offset(root, [-90.0, 34.0]));

    let revision = tree.surface_geometry_revision(root);
    tree.node_mut(root)
        .unwrap()
        .set_scroll_content_extent([0.0; 2])
        .unwrap();
    tree.layout(pass());
    assert_eq!(tree.scroll_limit(root), [0.0; 2]);
    assert_eq!(tree.scroll_offset(root), [0.0; 2]);
    assert_ne!(tree.surface_geometry_revision(root), revision);
}

#[test]
fn responsive_calcs_follow_a_reparented_subtree_between_settled_surfaces() {
    use fret_core::layout::RootSizing;

    let mut tree = UiTree::new();
    let old_root = tree.spawn(NodeKind::Box, fixed(200.0, 100.0));
    let new_root = tree.spawn(NodeKind::Box, fixed(400.0, 100.0));
    let branch = tree
        .spawn_child(old_root, NodeKind::Box, fixed(100.0, 40.0))
        .unwrap();
    let mut style = NodeStyle::default();
    assert!(style.apply_property("width", &UiValue::from("calc(25% + 10vw)")));
    let leaf = tree.spawn_child(branch, NodeKind::Box, style).unwrap();
    let old_pass = || {
        LayoutPass::new(ViewportMetrics::new([200.0, 100.0]))
            .for_root(old_root, RootSizing::Surface)
    };
    let new_pass = || {
        LayoutPass::new(ViewportMetrics::new([400.0, 100.0]))
            .for_root(new_root, RootSizing::Surface)
    };
    tree.layout(old_pass());
    tree.layout(new_pass());
    assert_eq!(tree.local_bounds(leaf).unwrap().width, 45.0);
    tree.append_child(new_root, branch).unwrap();
    tree.layout(new_pass());
    assert_eq!(tree.local_bounds(leaf).unwrap().width, 65.0);
}

#[test]
fn revealed_flex_item_scales_its_grown_size_and_keeps_full_child_layout() {
    let mut tree = UiTree::new();
    let root = tree.spawn(
        NodeKind::Box,
        fixed(100.0, 200.0).with(|style| {
            style.flex_direction = FlexDirection::Column;
        }),
    );
    let panel = tree
        .spawn_child(
            root,
            NodeKind::Box,
            fixed(100.0, 80.0).with(|style| {
                style.flex_grow = 1.0;
                style.reveal_height = Some(1.0);
            }),
        )
        .unwrap();
    let inner = tree
        .spawn_child(
            panel,
            NodeKind::Box,
            fixed(50.0, 0.0).with(|style| {
                style.height = Length::Percent(100.0);
            }),
        )
        .unwrap();
    let sibling = tree
        .spawn_child(root, NodeKind::Box, fixed(100.0, 40.0))
        .unwrap();
    for (factor, full) in [
        (1.0, 160.0),
        (0.99, 160.0),
        (0.5, 160.0),
        (0.5, 200.0),
        (0.0, 200.0),
    ] {
        let _ = tree
            .node_mut(root)
            .unwrap()
            .apply_property("height", &UiValue::F64(full + 40.0));
        let _ = tree
            .node_mut(panel)
            .unwrap()
            .apply_property("reveal-height", &UiValue::F64(factor));
        tree.layout(pass());
        let expected = (full * factor) as f32;
        assert!((tree.local_bounds(panel).unwrap().height - expected).abs() < 0.001);
        assert!((tree.local_bounds(sibling).unwrap().y - expected).abs() < 0.001);
        assert_eq!(tree.local_bounds(inner).unwrap().height, full as f32);
    }
}

#[test]
fn scroll_anchor_preserves_visible_content_on_prepend_and_honors_none() {
    for (anchor, expected) in [(OverflowAnchor::Auto, 55.0), (OverflowAnchor::None, 30.0)] {
        let mut tree = UiTree::new();
        let root = tree.spawn(
            NodeKind::Box,
            fixed(100.0, 60.0).with(|style| {
                style.overflow_y = Overflow::Scroll;
                style.overflow_anchor = anchor;
            }),
        );
        let content = tree
            .spawn_child(
                root,
                NodeKind::Box,
                NodeStyle::default().with(|style| {
                    style.flex_direction = FlexDirection::Column;
                }),
            )
            .unwrap();
        let first = tree
            .spawn_child(content, NodeKind::Box, fixed(100.0, 25.0))
            .unwrap();
        let visible = tree
            .spawn_child(content, NodeKind::Box, fixed(100.0, 100.0))
            .unwrap();
        tree.layout(pass());
        assert!(tree.set_scroll_offset(root, [0.0, 30.0]));
        let before = tree.visual_bounds(visible).unwrap().y;
        let next = tree
            .spawn_child(content, NodeKind::Box, fixed(100.0, 25.0))
            .unwrap();
        tree.reorder_children(content, &[next, first, visible])
            .unwrap();
        tree.layout(pass());
        assert_eq!(tree.scroll_offset(root)[1], expected);
        assert_eq!(
            tree.visual_bounds(visible).unwrap().y,
            before + 55.0 - expected
        );
    }
}

#[test]
fn scroll_anchor_skips_descendants_outside_ancestor_clips() {
    for reveal in [Some(0.5), None] {
        let mut tree = UiTree::new();
        let root = tree.spawn(
            NodeKind::Box,
            fixed(100.0, 80.0).with(|style| {
                style.overflow_y = Overflow::Scroll;
                style.flex_direction = FlexDirection::Column;
            }),
        );
        let panel = tree
            .spawn_child(
                root,
                NodeKind::Box,
                fixed(100.0, if reveal.is_some() { 100.0 } else { 50.0 }).with(|style| {
                    style.flex_direction = FlexDirection::Column;
                    style.reveal_height = reveal;
                    if reveal.is_none() {
                        style.overflow_y = Overflow::Hidden;
                    }
                }),
            )
            .unwrap();
        let spacer = tree
            .spawn_child(
                panel,
                NodeKind::Box,
                fixed(100.0, 60.0).with(|style| {
                    style.overflow_anchor = OverflowAnchor::None;
                }),
            )
            .unwrap();
        tree.spawn_child(panel, NodeKind::Box, fixed(100.0, 20.0))
            .unwrap();
        tree.spawn_child(root, NodeKind::Box, fixed(100.0, 150.0))
            .unwrap();
        tree.layout(pass());
        assert!(tree.set_scroll_offset(root, [0.0, 30.0]));
        assert!(
            tree.node_mut(spacer)
                .unwrap()
                .apply_property("height", &UiValue::I64(70))
        );
        tree.layout(pass());
        assert_eq!(tree.scroll_offset(root), [0.0, 30.0]);
    }
}

#[test]
fn viewport_resolution_and_resize_events_follow_settled_layout() {
    let mut tree = UiTree::new();
    let root = tree.spawn(
        NodeKind::viewport(None, UvRect::FULL, true),
        fixed(160.0, 90.0),
    );
    tree.set_resize_observer(root, true).unwrap();
    tree.layout(pass());
    let initial = Rect::new(0.0, 0.0, 160.0, 90.0);
    assert_eq!(tree.drain_resized_nodes(), vec![(root, initial)]);
    assert_eq!(tree.viewport_target_size(root), Some([160.0, 90.0]));
    assert!(tree.set_viewport_stretch_shrink(root, 2.0).unwrap());
    assert_eq!(tree.viewport_target_size(root), Some([80.0, 45.0]));
    assert_eq!(tree.viewport_content_rect(root), Some(initial));
    assert!(tree.set_viewport_stretch_shrink(root, f32::NAN).unwrap());
    tree.layout(pass());
    assert!(tree.drain_resized_nodes().is_empty());
    assert_eq!(tree.viewport_target_size(root), Some([160.0, 90.0]));
    assert!(
        tree.node_mut(root)
            .unwrap()
            .apply_property("width", &UiValue::I64(200))
    );
    tree.layout(pass());
    assert_eq!(
        tree.drain_resized_nodes(),
        vec![(root, Rect::new(0.0, 0.0, 200.0, 90.0))]
    );
    assert!(
        tree.node_mut(root)
            .unwrap()
            .apply_property("width", &UiValue::I64(230))
    );
    tree.layout(pass());
    assert!(tree.remove_subtree(root));
    assert!(tree.drain_resized_nodes().is_empty());
    assert!(tree.set_resize_observer(root, true).is_err());
}
