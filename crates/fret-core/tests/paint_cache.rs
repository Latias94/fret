use allocation_counter::measure;
use fret_core::{
    ClipPath, DragPreview, InputDeviceId, NodeId, NodeKind, NodeStyle, PhysicalSequenceId,
    PointerButton, PointerId, PointerSequenceKey, SeatId, ThemedBackground, Transform2d, UiTree,
    UiValue,
    behaviors::{Curve, MotionProperty, TransitionSpec},
    input::{DragKindId, DragPayload},
    layout::{FlexDirection, LayoutPass, Length, Overflow, ViewportMetrics},
    paint::{
        FullDamageReason, PaintCache, PaintDamagePath, PaintOverlay, PaintOverlayContext,
        ScrollDrawList, ScrollPaintFallback, ScrollPaintPath, ScrollPaintUpdate, SubtreeMissReason,
        extract_draw_list_unobserved, extract_draw_list_with_damage,
        extract_draw_list_with_overlay, extract_scroll_draw_list,
    },
    runtime::{ThemeContextId, ThemeScopeDiff},
    text::TextLayoutCache,
};
use fret_render::{
    BlendMode, BorderWidths, BoxShadow, ClipShape, Color, ColorMatrix, Corners, DamageRegion,
    DrawCmd, DrawList, Gradient, GradientRomTemplate, GradientStop, Icon, IconPath, IconStyle,
    Isolation, MaterialId, PaintInkRef, PaintTemplateId, QuadDecoration, Rect, SnapMode,
    StrokeLineCap, TextureId, TextureSampling, UiSurface, UvRect,
};

const VIEW: [f32; 2] = [960.0, 768.0];

fn place(tree: &mut UiTree, node: NodeId, bounds: Rect) {
    tree.node_mut(node).unwrap().set_bounds(bounds).unwrap();
}

fn color(tree: &mut UiTree, node: NodeId, color: Color) {
    tree.node_mut(node).unwrap().set_background(color).unwrap();
}

fn grid() -> (UiTree, NodeId, NodeId) {
    let mut tree = UiTree::new();
    let root = tree.spawn(
        NodeKind::Box,
        NodeStyle::default().with(|style| {
            style.flex_direction = FlexDirection::Column;
        }),
    );
    let cell = NodeStyle::default().with(|style| {
        style.width = Length::Px(9.0);
        style.height = Length::Px(7.0);
        style.flex_shrink = 0.0;
        style.background = Color::WHITE;
    });
    let mut last = root;
    for _ in 0..99 {
        let row = tree
            .spawn_child(root, NodeKind::Box, NodeStyle::default())
            .unwrap();
        for _ in 0..100 {
            last = tree.spawn_child(row, NodeKind::Box, cell.clone()).unwrap();
        }
    }
    tree.layout(LayoutPass::new(ViewportMetrics::new(VIEW)));
    tree.clear_dirty();
    (tree, root, last)
}

#[test]
fn ten_thousand_nodes_reuse_clean_rows_and_rebuild_after_dirty_flags_are_cleared() {
    let (mut tree, root, last) = grid();
    assert_eq!(tree.len(), 10_000);
    let mut text = TextLayoutCache::new();
    let mut cache = PaintCache::new();
    let mut list = DrawList::new();
    cache.set_verify_cache(true);

    for fill in [Color::WHITE, Color::BLACK, Color::TRANSPARENT, Color::WHITE] {
        color(&mut tree, last, fill);
        tree.clear_dirty();
        let damage =
            extract_draw_list_with_damage(&tree, root, &mut text, &mut cache, 1.0, &mut list);
        let stats = cache.last_stats();
        if stats.subtree_misses(SubtreeMissReason::FirstExtraction) == 99 {
            assert_eq!(
                stats.damage,
                PaintDamagePath::Full(FullDamageReason::FirstFrame)
            );
        } else {
            assert_eq!(stats.subtree_hits, 98);
            assert_eq!(stats.subtree_misses(SubtreeMissReason::DirtyPaint), 1);
            assert_eq!(damage, DamageRegion::from(tree.bounds(last).unwrap()));
        }
        assert_eq!(
            list.commands().len(),
            if fill == Color::TRANSPARENT {
                9_899
            } else {
                9_900
            }
        );
    }

    let parent = tree.parent(last).unwrap();
    place(&mut tree, parent, Rect::new(1.0, 1.0, 900.0, 7.0));
    extract_draw_list_with_damage(&tree, root, &mut text, &mut cache, 1.0, &mut list);
    assert!(
        cache
            .last_stats()
            .subtree_misses(SubtreeMissReason::DirtyLayout)
            > 0
    );

    extract_draw_list_with_damage(&tree, root, &mut text, &mut cache, 2.0, &mut list);
    assert_eq!(
        cache
            .last_stats()
            .subtree_misses(SubtreeMissReason::ScaleOrSurfaceChanged),
        99
    );
    assert_eq!(
        cache.last_stats().damage,
        PaintDamagePath::Full(FullDamageReason::ScaleChanged)
    );

    assert!(text.register_font_bytes(font_test_data::AHEM) > 0);
    extract_draw_list_with_damage(&tree, root, &mut text, &mut cache, 2.0, &mut list);
    assert_eq!(
        cache
            .last_stats()
            .subtree_misses(SubtreeMissReason::FontScopeChanged),
        99
    );

    assert!(tree.remove_subtree(last));
    extract_draw_list_with_damage(&tree, root, &mut text, &mut cache, 2.0, &mut list);
    assert_eq!(
        cache
            .last_stats()
            .subtree_misses(SubtreeMissReason::DirtyOrder),
        99
    );
    let replacement = tree
        .spawn_child(parent, NodeKind::Box, NodeStyle::default())
        .unwrap();
    color(&mut tree, replacement, Color::BLACK);
    place(&mut tree, replacement, Rect::new(10.0, 10.0, 8.0, 7.0));
    extract_draw_list_with_damage(&tree, root, &mut text, &mut cache, 2.0, &mut list);
    assert_eq!(list.commands().len(), 9_900);
}

#[test]
fn warmed_grid_reuses_paint_and_damage_storage_without_allocating() {
    let (mut tree, root, last) = grid();
    let (mut text, mut cache, mut list) =
        (TextLayoutCache::new(), PaintCache::new(), DrawList::new());
    for tracking in [false, true] {
        if tracking {
            cache.enable_damage_tracking();
        }
        for _ in 0..3 {
            extract_draw_list_unobserved(&tree, root, &mut text, &mut cache, 1.0, &mut list);
        }
        let allocation = measure(|| {
            for frame in 0..16 {
                color(
                    &mut tree,
                    last,
                    if frame % 2 == 0 {
                        Color::BLACK
                    } else {
                        Color::WHITE
                    },
                );
                extract_draw_list_unobserved(&tree, root, &mut text, &mut cache, 1.0, &mut list);
                assert_eq!(cache.last_stats().subtree_hits, 98);
                assert_eq!(list.commands().len(), 9_900);
                tree.clear_dirty();
            }
        });
        assert_eq!(
            (allocation.count_total, allocation.bytes_total),
            (0, 0),
            "{tracking}: {allocation:?}"
        );
    }
}

#[test]
fn verifier_replays_sampling_border_colors_and_pixel_snap_after_dirty_flags_clear() {
    let mut tree = UiTree::new();
    let root = tree.spawn(NodeKind::Box, NodeStyle::default());
    place(&mut tree, root, Rect::new(0.0, 0.0, 80.0, 32.0));
    assert!(tree.set_screen_pixel_grid(root, 1.0, [0.0; 2]));
    let texture = TextureId(1);
    let sprite = tree
        .spawn_child(
            root,
            NodeKind::Sprite {
                texture,
                uv: UvRect::FULL,
                nine_slice: None,
            },
            NodeStyle::default(),
        )
        .unwrap();
    let viewport = tree
        .spawn_child(
            root,
            NodeKind::viewport(Some(texture), UvRect::FULL, false),
            NodeStyle::default(),
        )
        .unwrap();
    let border = tree
        .spawn_child(
            root,
            NodeKind::Box,
            NodeStyle::default().with(|style| {
                style.paint_border = Some(BorderWidths::all(2.0));
            }),
        )
        .unwrap();
    let snap = tree
        .spawn_child(
            root,
            NodeKind::Box,
            NodeStyle::default().with(|style| style.background = Color::BLACK),
        )
        .unwrap();
    for (index, node) in [sprite, viewport, border, snap].into_iter().enumerate() {
        place(
            &mut tree,
            node,
            Rect::new(index as f32 * 16.0 + 0.25, 0.75, 12.25, 16.5),
        );
    }
    for _ in 0..3 {
        let leaf = tree
            .spawn_child(root, NodeKind::Box, NodeStyle::default())
            .unwrap();
        place(&mut tree, leaf, Rect::default());
    }

    let (mut text, mut cache, mut list) =
        (TextLayoutCache::new(), PaintCache::new(), DrawList::new());
    cache.set_verify_cache(true);
    let mut frame = |tree: &mut UiTree| {
        tree.clear_dirty();
        extract_draw_list_with_damage(tree, root, &mut text, &mut cache, 1.0, &mut list);
        let stats = cache.last_stats();
        (
            list.fingerprint(),
            stats.subtree_misses(SubtreeMissReason::DirtyPaint),
            stats.subtree_hits,
        )
    };
    let mut previous = frame(&mut tree).0;
    assert_eq!(frame(&mut tree), (previous, 0, 1));
    type StyleEdit = fn(&mut NodeStyle);
    let edits: [(NodeId, StyleEdit); 5] = [
        (sprite, |style| {
            style.texture_sampling = TextureSampling::Nearest
        }),
        (viewport, |style| {
            style.texture_sampling = TextureSampling::Nearest
        }),
        (border, |style| {
            style.border_color_overrides[2] = Some(Color::WHITE)
        }),
        (border, |style| {
            style.border_inline_colors[0] = Some(Color::BLACK)
        }),
        (snap, |style| style.pixel_snap = Some(false)),
    ];
    for (node, edit) in edits {
        tree.node_mut(node).unwrap().edit_style(edit).unwrap();
        let (fingerprint, misses, hits) = frame(&mut tree);
        assert_ne!(fingerprint, previous);
        assert_eq!((misses, hits), (1, 0));
        assert_eq!(frame(&mut tree), (fingerprint, 0, 1));
        previous = fingerprint;
    }
}

#[test]
fn verifier_rejects_plain_box_replay_when_pixel_snap_is_disabled() {
    let mut tree = UiTree::new();
    let root = tree.spawn(NodeKind::Box, NodeStyle::default());
    place(&mut tree, root, Rect::new(0.0, 0.0, 24.0, 24.0));
    let mut leaf = root;
    for i in 0..7 {
        leaf = tree
            .spawn_child(root, NodeKind::Box, NodeStyle::default())
            .unwrap();
        place(
            &mut tree,
            leaf,
            Rect::new(2.0 * i as f32 + 0.25, 0.75, 1.5, 8.75),
        );
        color(&mut tree, leaf, Color::BLACK);
    }
    let (mut text, mut cache, mut list) =
        (TextLayoutCache::new(), PaintCache::new(), DrawList::new());
    cache.set_verify_cache(true);
    for _ in 0..2 {
        extract_draw_list_unobserved(&tree, root, &mut text, &mut cache, 1.0, &mut list);
    }
    assert_eq!(cache.last_stats().subtree_hits, 1);
    assert_eq!(list.commands().len(), 7);
    tree.node_mut(leaf)
        .unwrap()
        .edit_style(|style| style.pixel_snap = Some(false))
        .unwrap();
    tree.clear_dirty();
    for _ in 0..2 {
        extract_draw_list_unobserved(&tree, root, &mut text, &mut cache, 1.0, &mut list);
        let DrawCmd::PushTransform(transform) = list.commands()[6] else {
            panic!("expected a preserve scope");
        };
        assert_eq!(list.transform_snap(transform), Some(SnapMode::Preserve));
    }
    assert_eq!(cache.last_stats().subtree_hits, 1);
}

fn icon_branch(tree: &mut UiTree, root: NodeId, icon: Icon) -> (NodeId, NodeId) {
    let branch = tree
        .spawn_child(root, NodeKind::Box, NodeStyle::default())
        .unwrap();
    place(tree, branch, Rect::new(0.0, 0.0, 32.0, 32.0));
    for _ in 0..6 {
        let leaf = tree
            .spawn_child(branch, NodeKind::Box, NodeStyle::default())
            .unwrap();
        place(tree, leaf, Rect::new(0.0, 0.0, 32.0, 32.0));
    }
    let icon = tree
        .spawn_child(branch, NodeKind::Icon(icon), NodeStyle::default())
        .unwrap();
    place(tree, icon, Rect::new(0.0, 0.0, 24.0, 24.0));
    (branch, icon)
}

#[test]
fn alternating_z_order_reuses_warmed_rich_entries_without_allocations() {
    let mut tree = UiTree::new();
    let root = tree.spawn(NodeKind::Box, NodeStyle::default());
    place(&mut tree, root, Rect::new(0.0, 0.0, 100.0, 100.0));
    let first = Icon::new([IconPath::new("M0 0H24V24Z", IconStyle::Fill)]);
    let second = Icon::new([IconPath::new("M0 0H12V12Z", IconStyle::Fill)]);
    let (branch, _) = icon_branch(&mut tree, root, first.clone());
    icon_branch(&mut tree, root, second.clone());
    for _ in 0..257 {
        tree.spawn_child(root, NodeKind::Box, NodeStyle::default())
            .unwrap();
    }
    let (mut text, mut cache, mut list) =
        (TextLayoutCache::new(), PaintCache::new(), DrawList::new());
    cache.enable_damage_tracking();
    let mut extract = |frame: usize| {
        let z = if frame.is_multiple_of(2) { 1 } else { -1 };
        tree.node_mut(branch)
            .unwrap()
            .edit_style(|style| style.z_index = z)
            .unwrap();
        extract_draw_list_unobserved(&tree, root, &mut text, &mut cache, 1.0, &mut list);
        assert_eq!(list.icons().len(), 2);
        assert_eq!(&list.icons()[0], if z < 0 { &first } else { &second });
        if frame > 0 {
            assert_eq!(
                cache
                    .last_stats()
                    .subtree_misses(SubtreeMissReason::DirtyOrder),
                2
            );
        }
        tree.clear_dirty();
    };
    for frame in 0..8 {
        extract(frame);
    }
    let allocations = measure(|| {
        for frame in 8..32 {
            extract(frame);
        }
    });
    assert_eq!(
        (allocations.count_total, allocations.bytes_total),
        (0, 0),
        "{allocations:?}"
    );
}

#[test]
fn changing_an_unused_icon_stroke_cap_does_not_reuse_a_stale_icon_value() {
    let mut tree = UiTree::new();
    let root = tree.spawn(NodeKind::Box, NodeStyle::default());
    place(&mut tree, root, Rect::new(0.0, 0.0, 100.0, 100.0));
    let original = Icon::new([IconPath::new("M0 0H24V24Z", IconStyle::Fill)]);
    let (_, icon) = icon_branch(&mut tree, root, original.clone());
    let (mut text, mut cache, mut list) =
        (TextLayoutCache::new(), PaintCache::new(), DrawList::new());
    cache.set_verify_cache(true);
    for _ in 0..2 {
        extract_draw_list_unobserved(&tree, root, &mut text, &mut cache, 1.0, &mut list);
    }
    assert_eq!(cache.last_stats().subtree_hits, 1);
    assert_eq!(list.icons(), std::slice::from_ref(&original));

    let mut edited = original.clone();
    assert!(!edited.set_stroke_line_cap(StrokeLineCap::Square));
    assert_eq!(edited.id(), original.id());
    assert_ne!(edited, original);
    tree.node_mut(icon)
        .unwrap()
        .set_kind(NodeKind::Icon(edited.clone()))
        .unwrap();
    tree.clear_dirty();
    extract_draw_list_unobserved(&tree, root, &mut text, &mut cache, 1.0, &mut list);
    assert_eq!(
        cache
            .last_stats()
            .subtree_misses(SubtreeMissReason::DirtyPaint),
        1
    );
    assert_eq!(list.icons(), std::slice::from_ref(&edited));
}

#[test]
fn oracle_covers_clips_transforms_text_icons_themes_layers_and_side_payloads() {
    let mut tree = UiTree::new();
    let root = tree.spawn(NodeKind::Box, NodeStyle::default());
    place(&mut tree, root, Rect::new(0.0, 0.0, 300.0, 180.0));
    let clip = tree
        .spawn_child(
            root,
            NodeKind::Box,
            NodeStyle::default().with(|style| {
                style.clip_children = true;
                style.corners = Corners::all(7.0);
                style.border_color = Color::WHITE;
                style.border_width = 1.0;
                style.opacity = 0.75;
                style.isolation = Isolation::Isolate;
                style.blend_mode = BlendMode::Screen;
                style.clip_path =
                    ClipPath::parse("polygon(0% 0%, 100% 0%, 100% 100%, 0% 100%)").unwrap();
                style.decoration = Some(QuadDecoration {
                    shadows: smallvec::smallvec![BoxShadow {
                        blur: 3.0,
                        color: Color::BLACK,
                        ..Default::default()
                    }],
                    gradient: Some(Gradient::Linear {
                        angle: 0.5,
                        stops: smallvec::smallvec![
                            GradientStop {
                                color: Color::WHITE,
                                offset: 0.0
                            },
                            GradientStop {
                                color: Color::BLACK,
                                offset: 1.0
                            }
                        ],
                        color_space: Default::default(),
                    }),
                    ..Default::default()
                });
            }),
        )
        .unwrap();
    place(&mut tree, clip, Rect::new(8.0, 12.0, 200.0, 130.0));
    tree.node_mut(clip)
        .unwrap()
        .set_transform(Transform2d {
            translate: [10.0, 4.0],
            ..Default::default()
        })
        .unwrap();
    tree.set_color_matrix(clip, Some(ColorMatrix::grayscale(0.25)))
        .unwrap();

    let text_node = tree
        .spawn_child(
            clip,
            NodeKind::Text("cache oracle".into()),
            NodeStyle::default(),
        )
        .unwrap();
    place(&mut tree, text_node, Rect::new(24.0, 40.0, 160.0, 24.0));
    let icon = tree
        .spawn_child(
            clip,
            NodeKind::Icon(Icon::new([IconPath::new("M0 0H24V24Z", IconStyle::Fill)])),
            NodeStyle::default(),
        )
        .unwrap();
    place(&mut tree, icon, Rect::new(24.0, 72.0, 24.0, 24.0));
    let material = tree
        .spawn_child(clip, NodeKind::custom(MaterialId(12)), NodeStyle::default())
        .unwrap();
    place(&mut tree, material, Rect::new(60.0, 72.0, 24.0, 24.0));
    tree.node_mut(material)
        .unwrap()
        .set_material_parameters(Some(&[1, 2, 3, 4]))
        .unwrap();
    let sprite = tree
        .spawn_child(
            clip,
            NodeKind::Sprite {
                texture: TextureId(3),
                uv: UvRect::FULL,
                nine_slice: None,
            },
            NodeStyle::default().with(|style| {
                style.corners = Corners::all(4.0);
                style.backdrop_blur = 3.0;
            }),
        )
        .unwrap();
    place(&mut tree, sprite, Rect::new(96.0, 72.0, 24.0, 24.0));

    let day = ThemeContextId(1);
    let night = ThemeContextId(2);
    let tag = PaintTemplateId(4);
    let ink = PaintInkRef(7);
    tree.set_themed_paint_ink(Some(day), ink, Color::WHITE);
    tree.set_themed_paint_ink(Some(night), ink, Color::BLACK);
    tree.set_gradient_template(
        tag,
        GradientRomTemplate {
            kind: 0,
            stop_count: 2,
            flags: 0,
            angle_or_from_rad: 0.0,
            center: [0.5; 2],
            stops_ink: [ink; 8],
            stops_pos: [0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0],
        },
    );
    let scope = tree.mount_theme_scope(root, day, [0; 4]).unwrap();
    for _ in 0..4 {
        tree.spawn_child(clip, NodeKind::Box, NodeStyle::default())
            .unwrap();
    }

    let mut text = TextLayoutCache::new();
    text.register_font_bytes(font_test_data::AHEM);
    let (mut cache, mut list) = (PaintCache::new(), DrawList::new());
    cache.set_verify_cache(true);
    assert!(
        extract_draw_list_with_damage(&tree, root, &mut text, &mut cache, 1.0, &mut list).is_full()
    );
    assert!(!list.glyphs().is_empty());
    assert_eq!(list.icons().len(), 1);
    assert!(list.is_balanced());
    assert!(
        list.commands()
            .iter()
            .any(|cmd| matches!(cmd, DrawCmd::PushClip(ClipShape::Polygon(_))))
    );
    assert!(list.commands().iter().any(|cmd| matches!(
        cmd,
        DrawCmd::PushLayer {
            color_matrix: Some(_),
            ..
        }
    )));
    assert!(
        list.commands()
            .iter()
            .any(|cmd| matches!(cmd, DrawCmd::BackdropBlur { .. }))
    );
    assert!(list.commands().iter().any(|cmd| matches!(cmd, DrawCmd::CustomMaterial { payload, .. } if list.material_payload(*payload) == Some(&[1, 2, 3, 4]))));
    extract_draw_list_with_damage(&tree, root, &mut text, &mut cache, 1.0, &mut list);
    assert_eq!(cache.last_stats().subtree_hits, 1);
    assert!(cache.damage_region().is_empty());
    assert!(tree.set_node_themed_background(
        sprite,
        ThemedBackground {
            gradient: Some(tag),
            image: None
        }
    ));
    extract_draw_list_with_damage(&tree, root, &mut text, &mut cache, 1.0, &mut list);
    assert_eq!(
        cache
            .last_stats()
            .subtree_misses(SubtreeMissReason::DirtyPaint),
        1
    );
    extract_draw_list_with_damage(&tree, root, &mut text, &mut cache, 1.0, &mut list);
    assert_eq!(cache.last_stats().subtree_hits, 1);
    assert!(cache.damage_region().is_empty());
    let before = list.fingerprint();
    assert!(tree.switch_theme_scope(scope, night, ThemeScopeDiff::PAINT));
    tree.clear_dirty();
    let damage = extract_draw_list_with_damage(&tree, root, &mut text, &mut cache, 1.0, &mut list);
    assert_eq!(
        cache
            .last_stats()
            .subtree_misses(SubtreeMissReason::DirtyPaint),
        1
    );
    assert!(!damage.is_empty());
    assert_ne!(before, list.fingerprint());
}

#[test]
fn previews_and_overlays_bypass_the_cache_and_scope_removal_preserves_damage() {
    struct Overlay {
        root: NodeId,
        calls: usize,
    }
    impl PaintOverlay for Overlay {
        fn bounds(&self, node: NodeId, bounds: Rect) -> Option<Rect> {
            (node == self.root).then_some(bounds)
        }
        fn paint(&mut self, _: &UiTree, _: PaintOverlayContext, _: &mut DrawList) {
            self.calls += 1;
        }
    }

    let mut tree = UiTree::new();
    let root = tree.spawn(NodeKind::Box, NodeStyle::default());
    let other = tree.spawn(NodeKind::Box, NodeStyle::default());
    place(&mut tree, root, Rect::new(0.0, 0.0, 300.0, 180.0));
    let source = tree
        .spawn_child(root, NodeKind::Box, NodeStyle::default())
        .unwrap();
    place(&mut tree, source, Rect::new(10.0, 10.0, 60.0, 40.0));
    for index in 0..8 {
        let leaf = tree
            .spawn_child(source, NodeKind::Box, NodeStyle::default())
            .unwrap();
        place(
            &mut tree,
            leaf,
            Rect::new(12.0 + 5.0 * index as f32, 12.0, 5.0, 5.0),
        );
        color(&mut tree, leaf, Color::WHITE);
    }
    let (mut text, mut cache, mut list) =
        (TextLayoutCache::new(), PaintCache::new(), DrawList::new());
    cache.set_verify_cache(true);
    extract_draw_list_with_damage(&tree, root, &mut text, &mut cache, 1.0, &mut list);
    let mut overlay = Overlay { root, calls: 0 };
    extract_draw_list_with_overlay(
        &tree,
        root,
        &mut text,
        &mut cache,
        1.0,
        &mut list,
        &mut overlay,
    );
    assert_eq!(overlay.calls, 1);
    assert_eq!(
        cache
            .last_stats()
            .subtree_misses(SubtreeMissReason::OverlayOrPreviewActive),
        1
    );

    tree.set_drag_source(source, Some(DragPayload::new(DragKindId(1), 42)));
    assert!(tree.set_drag_preview(source, Some(DragPreview::subtree(source))));
    let key = PointerSequenceKey {
        device: InputDeviceId(1),
        pointer: PointerId::Touch(5),
        button: PointerButton::Primary,
        sequence: PhysicalSequenceId(7),
    };
    let gesture = tree
        .begin_pointer_sequence(root, SeatId::PRIMARY, key, [12.0; 2], 1)
        .unwrap();
    tree.register_transfer_drag_candidate(gesture, source, 1, 6.0, false)
        .unwrap();
    assert!(tree.seal_pointer_sequence(gesture).is_empty());
    assert!(
        !tree
            .advance_pointer_sequence(key, [160.0, 90.0], 2)
            .is_empty()
    );
    extract_draw_list_with_damage(&tree, root, &mut text, &mut cache, 1.0, &mut list);
    assert_eq!(
        cache
            .last_stats()
            .subtree_misses(SubtreeMissReason::OverlayOrPreviewActive),
        1
    );
    assert!(
        list.commands()
            .iter()
            .any(|cmd| matches!(cmd, DrawCmd::PushTransform(_)))
    );

    assert!(tree.remove_subtree(root));
    extract_draw_list_with_damage(&tree, other, &mut text, &mut cache, 1.0, &mut list);
    assert!(
        extract_draw_list_with_damage(&tree, root, &mut text, &mut cache, 1.0, &mut list).is_full()
    );
    assert_eq!(
        cache.last_stats().damage,
        PaintDamagePath::Full(FullDamageReason::SurfaceForgotten)
    );
}

#[test]
fn scroll_offsets_within_and_outside_overscan_have_distinct_attribution() {
    let mut tree = UiTree::new();
    let root = tree.spawn(NodeKind::Box, NodeStyle::default());
    let scroll = tree
        .spawn_child(
            root,
            NodeKind::Box,
            NodeStyle::default().with(|style| {
                style.flex_direction = FlexDirection::Column;
                style.overflow_y = Overflow::Scroll;
                style.width = Length::Px(100.0);
                style.height = Length::Px(100.0);
                style.flex_shrink = 0.0;
            }),
        )
        .unwrap();
    for index in 0_usize..16 {
        tree.spawn_child(
            scroll,
            NodeKind::Box,
            NodeStyle::default().with(|style| {
                style.width = Length::Px(100.0);
                style.height = Length::Px(64.0);
                style.flex_shrink = 0.0;
                style.background = if index.is_multiple_of(2) {
                    Color::BLACK
                } else {
                    Color::WHITE
                };
            }),
        )
        .unwrap();
    }
    tree.layout(LayoutPass::new(ViewportMetrics::new([100.0; 2])));
    let surface = UiSurface::ScreenOverlay {
        width: 100.0,
        height: 100.0,
        scale_factor: 1.0,
    };
    let (mut text, mut cache, mut list) =
        (TextLayoutCache::new(), PaintCache::new(), DrawList::new());
    cache.set_verify_cache(true);
    for (offset, expected) in [
        (
            0.0,
            ScrollPaintPath::Rebuilt(ScrollPaintFallback::FirstExtraction),
        ),
        (40.5, ScrollPaintPath::Hit),
        (
            410.0,
            ScrollPaintPath::Rebuilt(ScrollPaintFallback::OffsetOutsideOverscan),
        ),
    ] {
        assert_eq!(tree.set_scroll_offset(scroll, [0.0, offset]), offset != 0.0);
        let draw = extract_scroll_draw_list(
            &tree,
            root,
            &mut text,
            &mut cache,
            surface,
            &mut list,
            ScrollPaintUpdate::OffsetsOnly,
        );
        assert!(
            matches!(draw, ScrollDrawList::Scroll { offsets, .. } if offsets[0].1[1] == -offset),
            "offset {offset}: {draw:?}"
        );
        assert_eq!(cache.last_stats().scroll, expected);
    }
    cache.enable_damage_tracking();
    let draw = extract_scroll_draw_list(
        &tree,
        root,
        &mut text,
        &mut cache,
        surface,
        &mut list,
        ScrollPaintUpdate::OffsetsOnly,
    );
    assert!(matches!(draw, ScrollDrawList::Visible(_)));
    assert_eq!(
        cache.last_stats().scroll,
        ScrollPaintPath::Visible(ScrollPaintFallback::DamageTracking)
    );
}

#[test]
fn scroll_verifier_checks_visible_fallback_without_scroll_groups() {
    let mut tree = UiTree::new();
    let root = tree.spawn(
        NodeKind::Box,
        NodeStyle::default().with(|style| {
            style.clip_children = true;
            style.corners = Corners::all(4.0);
        }),
    );
    place(&mut tree, root, Rect::new(0.0, 0.0, 100.0, 100.0));
    let leaf = tree
        .spawn_child(root, NodeKind::Box, NodeStyle::default())
        .unwrap();
    place(&mut tree, leaf, Rect::new(0.0, 0.0, 8.0, 8.0));
    color(&mut tree, leaf, Color::BLACK);

    let (mut text, mut cache, mut list) =
        (TextLayoutCache::new(), PaintCache::new(), DrawList::new());
    cache.set_verify_cache(true);
    let draw = extract_scroll_draw_list(
        &tree,
        root,
        &mut text,
        &mut cache,
        UiSurface::ScreenOverlay {
            width: 100.0,
            height: 100.0,
            scale_factor: 1.0,
        },
        &mut list,
        ScrollPaintUpdate::Rebuild,
    );
    let ScrollDrawList::Visible(visible) = draw else {
        panic!("expected ordinary visible paint")
    };
    assert_eq!(visible.commands().len(), 3);
    assert_eq!(
        cache.last_stats().scroll,
        ScrollPaintPath::Visible(ScrollPaintFallback::NoScrollGroups)
    );
}

#[test]
fn auto_isolation_opacity_transitions_verify_and_warm_without_allocating() {
    let mut tree = UiTree::new();
    let root = tree.spawn(NodeKind::Box, NodeStyle::default());
    place(&mut tree, root, Rect::new(0.0, 0.0, 200.0, 120.0));
    let group = tree
        .spawn_child(root, NodeKind::Box, NodeStyle::default())
        .unwrap();
    place(&mut tree, group, Rect::new(8.0, 8.0, 120.0, 60.0));
    color(&mut tree, group, Color::WHITE);
    let mut leaves = Vec::new();
    for index in 0..8 {
        let leaf = tree
            .spawn_child(group, NodeKind::Box, NodeStyle::default())
            .unwrap();
        place(
            &mut tree,
            leaf,
            Rect::new(12.0 + 4.0 * index as f32, 12.0, 20.0, 20.0),
        );
        color(&mut tree, leaf, Color::BLACK);
        leaves.push(leaf);
    }
    let fader = leaves[0];

    let (mut text, mut cache, mut list) =
        (TextLayoutCache::new(), PaintCache::new(), DrawList::new());
    cache.set_verify_cache(true);

    // Group-level Isolation::Auto with overlapping children switches PushLayer on/off across opacity.
    for (opacity, expect_layer) in [
        (0.0, false),
        (0.25, true),
        (0.25, true),
        (1.0, false),
        (1.0, false),
        (0.5, true),
        (0.0, false),
    ] {
        tree.node_mut(group)
            .unwrap()
            .edit_style(|style| style.opacity = opacity)
            .unwrap();
        tree.clear_dirty();
        extract_draw_list_with_damage(&tree, root, &mut text, &mut cache, 1.0, &mut list);
        assert_eq!(
            list.commands()
                .iter()
                .any(|cmd| matches!(cmd, DrawCmd::PushLayer { .. })),
            expect_layer,
            "group opacity {opacity}"
        );
    }
    tree.node_mut(group)
        .unwrap()
        .edit_style(|style| style.opacity = 1.0)
        .unwrap();

    // Leaf fading from 0.0 -> 0.25 (warmup) -> 1.0 must warm the RichCache entry upfront
    // and allocate nothing when reaching full opacity.
    cache.set_verify_cache(false);
    tree.node_mut(fader)
        .unwrap()
        .edit_style(|style| style.opacity = 0.0)
        .unwrap();
    extract_draw_list_unobserved(&tree, root, &mut text, &mut cache, 1.0, &mut list);
    tree.node_mut(fader)
        .unwrap()
        .edit_style(|style| style.opacity = 0.25)
        .unwrap();
    extract_draw_list_unobserved(&tree, root, &mut text, &mut cache, 1.0, &mut list);
    tree.clear_dirty();

    let allocations = measure(|| {
        for step in 1..=16 {
            let opacity = step as f32 / 16.0;
            tree.node_mut(fader)
                .unwrap()
                .edit_style(|style| style.opacity = opacity)
                .unwrap();
            extract_draw_list_unobserved(&tree, root, &mut text, &mut cache, 1.0, &mut list);
            tree.clear_dirty();
        }
    });
    assert_eq!(
        (allocations.count_total, allocations.bytes_total),
        (0, 0),
        "{allocations:?}"
    );
}

#[test]
fn active_translation_transition_keeps_static_sibling_cached_and_verifies() {
    let mut tree = UiTree::new();
    let root = tree.spawn(NodeKind::Box, NodeStyle::default());
    place(&mut tree, root, Rect::new(0.0, 0.0, 300.0, 160.0));
    let spawn_branch = |tree: &mut UiTree, x: f32| {
        let branch = tree
            .spawn_child(root, NodeKind::Box, NodeStyle::default())
            .unwrap();
        place(tree, branch, Rect::new(x, 10.0, 100.0, 100.0));
        color(tree, branch, Color::WHITE);
        for index in 0..8 {
            let leaf = tree
                .spawn_child(branch, NodeKind::Box, NodeStyle::default())
                .unwrap();
            place(
                tree,
                leaf,
                Rect::new(x + 4.0 * index as f32, 16.0, 8.0, 8.0),
            );
            color(tree, leaf, Color::BLACK);
        }
        branch
    };
    let animated = spawn_branch(&mut tree, 10.0);
    let _static_sibling = spawn_branch(&mut tree, 140.0);
    for _ in 0..257 {
        tree.spawn_child(root, NodeKind::Box, NodeStyle::default())
            .unwrap();
    }
    let spec = TransitionSpec {
        duration: 0.5,
        curve: Curve::Linear,
    };
    tree.set_transitions(animated, &[(MotionProperty::TranslateX, spec)]);
    let (mut text, mut cache, mut list) =
        (TextLayoutCache::new(), PaintCache::new(), DrawList::new());
    cache.set_verify_cache(true);

    extract_draw_list_with_damage(&tree, root, &mut text, &mut cache, 1.0, &mut list);
    assert!(
        tree.node_mut(animated)
            .unwrap()
            .apply_property("translate-x", &UiValue::F64(24.0))
    );
    assert!(tree.tick_animations(0.15));
    tree.clear_dirty();
    extract_draw_list_with_damage(&tree, root, &mut text, &mut cache, 1.0, &mut list);
    assert_eq!(
        cache
            .last_stats()
            .subtree_misses(SubtreeMissReason::UnsupportedFeature),
        1
    );

    // On subsequent mid-transition frames, the static sibling stays cached in RichCache
    // while the actively gliding sibling stays bypassed cleanly.
    assert!(tree.tick_animations(0.15));
    tree.clear_dirty();
    extract_draw_list_with_damage(&tree, root, &mut text, &mut cache, 1.0, &mut list);
    assert_eq!(cache.last_stats().subtree_hits, 1);
    assert_eq!(
        cache
            .last_stats()
            .subtree_misses(SubtreeMissReason::UnsupportedFeature),
        1
    );

    let _ = tree.tick_animations(0.30);
    assert!(!tree.has_active_animations());
    tree.clear_dirty();
    extract_draw_list_with_damage(&tree, root, &mut text, &mut cache, 1.0, &mut list);
    extract_draw_list_with_damage(&tree, root, &mut text, &mut cache, 1.0, &mut list);
    assert_eq!(cache.last_stats().subtree_hits, 2);
}
