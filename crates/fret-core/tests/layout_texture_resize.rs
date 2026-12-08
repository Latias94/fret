use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};

use fret_core::layout::{AlignItems, FlexDirection, LayoutPass, Length, Size, ViewportMetrics};
use fret_core::observe::{CoreFrameStats, UiObserver};
use fret_core::paint::{PaintCache, extract_draw_list};
use fret_core::text::{ResolvedTextStyle, TextLayoutCache};
use fret_core::{
    DirtyFlags, NodeKind, NodeStyle, ResourceStatus, TextureResolution, TextureResource, UiTree,
};
use fret_render::{Color, DrawCmd, DrawList, NineSliceInsets, Rect, TextureFit, TextureId, UvRect};

#[derive(Default)]
struct LayoutPasses(AtomicUsize);

impl UiObserver for LayoutPasses {
    fn on_frame(&self, stats: CoreFrameStats) {
        self.0.store(stats.layout_passes, Ordering::Relaxed);
    }
}

#[test]
fn pending_textures_reflow_nested_flex_and_refresh_fixed_box_uvs_on_resize() {
    let caps = NineSliceInsets {
        left: 2.0,
        right: 2.0,
        top: 2.0,
        bottom: 2.0,
        inset_scale: 1.0,
    };
    // Each of the three resource consumers has both an intrinsic item and an item
    // whose layout box stays fixed while its fitted geometry changes.
    for viewport in [false, true] {
        let variants: &[_] = if viewport {
            &[None]
        } else {
            &[None, Some(caps)]
        };
        for &nine_slice in variants {
            let mut tree = UiTree::new();
            let fixed = |width, height| {
                NodeStyle::default().with(|style| {
                    style.width = Length::Px(width);
                    style.height = Length::Px(height);
                    style.flex_shrink = 0.0;
                    style.align_items = AlignItems::START;
                })
            };
            let root = tree.spawn(NodeKind::Box, fixed(220.0, 100.0));
            let column = tree
                .spawn_child(
                    root,
                    NodeKind::Box,
                    fixed(120.0, 100.0).with(|style| {
                        style.flex_direction = FlexDirection::Column;
                    }),
                )
                .unwrap();
            let row = tree
                .spawn_child(
                    column,
                    NodeKind::Box,
                    NodeStyle::default().with(|style| {
                        style.align_items = AlignItems::START;
                    }),
                )
                .unwrap();
            let kind = || {
                if viewport {
                    NodeKind::viewport(None, UvRect::FULL, true)
                } else {
                    NodeKind::Sprite {
                        texture: TextureId(0),
                        uv: UvRect::FULL,
                        nine_slice,
                    }
                }
            };
            let intrinsic = tree
                .spawn_child(
                    row,
                    kind(),
                    NodeStyle::default().with(|style| {
                        style.flex_shrink = 0.0;
                    }),
                )
                .unwrap();
            let marker = tree
                .spawn_child(row, NodeKind::Box, fixed(8.0, 8.0))
                .unwrap();
            let frame = tree
                .spawn_child(root, NodeKind::Box, fixed(80.0, 80.0))
                .unwrap();
            let framed = tree.spawn_child(frame, kind(), fixed(80.0, 80.0)).unwrap();
            if viewport {
                tree.set_viewport_fit(framed, TextureFit::Cover).unwrap();
            } else if nine_slice.is_none() {
                assert!(tree.set_sprite_fit(framed, TextureFit::Cover));
            }

            let passes = Arc::new(LayoutPasses::default());
            tree.set_observer(Some(passes.clone()));
            let mut text = TextLayoutCache::new();
            let mut paint = PaintCache::new();
            let mut list = DrawList::new();
            let metrics = ViewportMetrics::new([220.0, 100.0]);
            let intrinsic_texture = TextureId(1);
            let framed_texture = TextureId(2);
            let mut previous_bounds = None;
            for (index, [width, height]) in [[0.0, 0.0], [40.0, 20.0], [20.0, 40.0]]
                .into_iter()
                .enumerate()
            {
                let ready = index != 0;
                for (node, texture) in [(intrinsic, intrinsic_texture), (framed, framed_texture)] {
                    let changed = tree
                        .set_texture_resource(
                            node,
                            TextureResource {
                                resolution: Some(if ready {
                                    TextureResolution::Ready(texture)
                                } else {
                                    TextureResolution::Loading
                                }),
                                fallback_color: Some(Color::WHITE),
                                ..TextureResource::default()
                            },
                        )
                        .unwrap();
                    assert_eq!(
                        changed,
                        index < 2,
                        "the ready revision retains the registered handle"
                    );
                    assert_eq!(
                        tree.resource_status(node),
                        Some(if ready {
                            ResourceStatus::Ready
                        } else {
                            ResourceStatus::Loading
                        })
                    );
                }
                if viewport && ready {
                    tree.node_mut(framed)
                        .unwrap()
                        .set_viewport_content_size(Some([width, height]))
                        .unwrap();
                }
                // The host supplies size and its invalidation independently of GPU residency.
                tree.mark_dirty(intrinsic, DirtyFlags::LAYOUT);
                let mut measure = |node, _: &NodeKind, _: ResolvedTextStyle<'_>, _, _| {
                    if node == intrinsic {
                        Size { width, height }
                    } else {
                        Size::ZERO
                    }
                };
                tree.layout(
                    LayoutPass::new(metrics)
                        .with_text(&mut text, 1.0)
                        .with_measure(&mut measure),
                );
                extract_draw_list(&tree, root, &mut text, &mut paint, 1.0, &mut list);
                assert_eq!(passes.0.load(Ordering::Relaxed), 1);
                assert_eq!(
                    tree.local_bounds(intrinsic),
                    Some(Rect::new(0.0, 0.0, width, height))
                );
                assert_eq!(tree.local_bounds(marker).unwrap().x, width);
                let bounds = tree.bounds(framed).unwrap();
                assert_eq!(*previous_bounds.get_or_insert(bounds), bounds);
                if !ready {
                    assert!(list.commands().iter().any(|cmd| matches!(cmd, DrawCmd::SdfQuad { bounds: drawn, fill: Color::WHITE, .. } if *drawn == bounds)));
                    assert!(!list.commands().iter().any(|cmd| matches!(
                        cmd,
                        DrawCmd::Sprite { .. } | DrawCmd::ExternalTexture { .. }
                    )));
                } else if viewport {
                    let expected = if index == 1 {
                        UvRect {
                            u0: 0.25,
                            u1: 0.75,
                            ..UvRect::FULL
                        }
                    } else {
                        UvRect {
                            v0: 0.25,
                            v1: 0.75,
                            ..UvRect::FULL
                        }
                    };
                    assert!(list.commands().iter().any(|cmd| matches!(cmd, DrawCmd::ExternalTexture { texture, bounds: drawn, uv, .. } if *texture == framed_texture && *drawn == bounds && *uv == expected)));
                    let expected_hit = if index == 1 {
                        [0.375, 0.25]
                    } else {
                        [0.25, 0.375]
                    };
                    assert_eq!(
                        tree.viewport_point_to_uv(framed, [20.0, 20.0]),
                        Some(expected_hit)
                    );
                } else {
                    let Some((uv, paint)) = list.commands().iter().find_map(|cmd| match cmd {
                        DrawCmd::Sprite {
                            texture,
                            bounds: drawn,
                            uv,
                            paint,
                            ..
                        } if *texture == framed_texture && *drawn == bounds => Some((*uv, *paint)),
                        _ => None,
                    }) else {
                        panic!("missing fixed sprite at {bounds:?}");
                    };
                    assert_eq!(uv, UvRect::FULL);
                    let paint = paint.expect("sprite fit or slice paint");
                    if nine_slice.is_some() {
                        assert_eq!(list.texture_paint(paint).unwrap().nine_slice, nine_slice);
                        assert_eq!(
                            tree.sprite_point_to_uv(framed, [1.0, 1.0], [width, height], None),
                            Some([1.0 / width, 1.0 / height])
                        );
                    } else {
                        assert_eq!(list.texture_fit(paint), Some(TextureFit::Cover));
                        let expected = if index == 1 {
                            [0.375, 0.25]
                        } else {
                            [0.25, 0.375]
                        };
                        assert_eq!(
                            tree.sprite_point_to_uv(framed, [20.0, 20.0], [width, height], None),
                            Some(expected)
                        );
                    }
                }
                assert!(!tree.needs_layout(&LayoutPass::new(metrics).with_text(&mut text, 1.0)));
                tree.clear_dirty();
                tree.layout(
                    LayoutPass::new(metrics)
                        .with_text(&mut text, 1.0)
                        .with_measure(&mut measure),
                );
                tree.observe_frame(&list);
                assert_eq!(passes.0.load(Ordering::Relaxed), 0);
            }
        }
    }
}
