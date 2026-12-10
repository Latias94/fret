use fret_core::layout::{Direction, LayoutPass, ViewportMetrics};
use fret_core::paint::{PaintCache, extract_draw_list};
use fret_core::text::TextLayoutCache;
use fret_core::{NodeId, UiTree};
use fret_data::{
    DataStore, UiValue,
    blueprint::parse_blueprint,
    patch::{mount_blueprint, patch_blueprint},
};
use fret_render::{
    BorderWidths, Corners, DrawCmd, DrawList, GlyphRunSource, NineSliceInsets, Rect, TextureFit,
    TextureId, UvRect,
};
use smol_str::SmolStr;

fn layout(tree: &mut UiTree) {
    tree.layout(LayoutPass::new(ViewportMetrics::new([240.0, 160.0])));
}

#[test]
fn border_sides_and_corners_override_bound_shorthands() {
    let source = parse_blueprint(
        r#"
        @fret(1)

        style (.card) {
            border-width: frame
            border-left-width: 4px
            border-bottom-width: 6
            radius: rounding
            radius-top-left: 8
            radius-bottom-right: 10
        }
        template Main {
            box {
                class: "card"
                width: 80px
                height: 40px
                border-right-width: 9
                radius-bottom-left: 12
                border-color: #ffffff
            }
        }
        "#,
    )
    .unwrap();
    let mut store = DataStore::new();
    let mut tree = UiTree::new();
    let frame = store.key::<f32>("frame");
    let rounding = store.key::<f32>("rounding");
    assert!(store.set_typed(frame, 2.0));
    assert!(store.set_typed(rounding, 3.0));
    let mount = mount_blueprint(&mut tree, &mut store, source, "Main", None).unwrap();
    let root = mount.root();
    let card = tree.children(root)[0];
    let mut text = TextLayoutCache::new();
    let mut paint_cache = PaintCache::new();
    let mut list = DrawList::new();
    let mut check = |tree: &mut UiTree, top, top_right| {
        layout(tree);
        let boxes = tree.box_model(card).unwrap();
        assert_eq!(
            boxes.content,
            Rect::new(boxes.border.x + 4.0, boxes.border.y + top, 67.0, 34.0 - top)
        );
        extract_draw_list(tree, root, &mut text, &mut paint_cache, 1.0, &mut list);
        let [
            DrawCmd::SdfQuad {
                border_width,
                paint: Some(paint),
                ..
            },
        ] = list.commands()
        else {
            panic!("expected one painted card");
        };
        assert_eq!(*border_width, BorderWidths([4.0, 9.0, top, 6.0]));
        assert_eq!(
            list.quad_paint(*paint).unwrap().corners,
            Corners {
                top_left: 8.0,
                top_right,
                bottom_right: 10.0,
                bottom_left: 12.0,
            }
        );
    };
    check(&mut tree, 2.0, 3.0);
    assert!(store.set_typed(frame, 5.0));
    assert!(store.set_typed(rounding, 7.0));
    store.flush(&mut tree);
    check(&mut tree, 5.0, 7.0);
}

#[test]
fn axis_spacing_shorthands_cascade_across_live_rtl_layout() {
    let source = parse_blueprint(
        r#"
        @fret(1)

        style (.panel) {
            padding: 1px
            padding-left: 30px
            padding-x: space
            padding-y: 6px
        }
        template Main {
            box {
                class: "panel"
                width: 100px
                height: 64px
                padding-start: 13px
                padding-right: 19px
                box {
                    width: 10px
                    height: 10px
                    margin-left: 31px
                    margin-x: margins
                    margin-y: 4px
                    margin-top: 9px
                }
            }
        }
        "#,
    )
    .unwrap();
    let mut store = DataStore::new();
    let mut tree = UiTree::new();
    let space = store.key::<f32>("space");
    let margins = store.key::<f32>("margins");
    assert!(store.set_typed(space, 8.0));
    assert!(store.set_typed(margins, 5.0));
    let mount = mount_blueprint(&mut tree, &mut store, source, "Main", None).unwrap();
    let panel = tree.children(mount.root())[0];
    let child = tree.children(panel)[0];
    let check = |tree: &mut UiTree, left, margin_x| {
        layout(tree);
        let bounds = tree.bounds(panel).unwrap();
        assert_eq!(
            tree.content_bounds(panel),
            Some(Rect::new(
                bounds.x + left,
                bounds.y + 6.0,
                81.0 - left,
                52.0,
            ))
        );
        let boxes = tree.box_model(child).unwrap();
        assert_eq!(
            boxes.margin,
            Rect::new(
                boxes.border.x - margin_x,
                boxes.border.y - 9.0,
                10.0 + 2.0 * margin_x,
                23.0,
            )
        );
    };
    check(&mut tree, 13.0, 5.0);
    tree.set_root_language(Direction::Rtl, None);
    check(&mut tree, 8.0, 5.0);
    assert!(store.set_typed(space, 14.0));
    assert!(store.set_typed(margins, 7.0));
    store.flush(&mut tree);
    tree.set_root_language(Direction::Rtl, None);
    check(&mut tree, 14.0, 7.0);
}

#[test]
fn grid_tracks_and_align_self_reach_taffy_and_update_live() {
    let source = parse_blueprint(
        r#"
        @fret(1)

        style (.grid) {
            grid-template-rows: "repeat(2, 20px)"
        }
        template Main {
            box {
                class: "grid"
                display: "grid"
                width: 100px
                height: 40px
                grid-template-columns: tracks
                align-items: "start"
                box {
                    height: 5px
                }
                box {
                    height: 6px
                    align-self: alignment
                }
                box {
                    align-self: "stretch"
                }
            }
        }
        "#,
    )
    .unwrap();
    let mut store = DataStore::new();
    let mut tree = UiTree::new();
    let tracks = store.key::<SmolStr>("tracks");
    let alignment = store.key::<SmolStr>("alignment");
    assert!(store.set_typed(tracks, "2rem minmax(10px, 1fr)".into()));
    assert!(store.set_typed(alignment, "end".into()));
    let mount = mount_blueprint(&mut tree, &mut store, source, "Main", None).unwrap();
    let grid = tree.children(mount.root())[0];
    let [first, second, third]: [NodeId; 3] = tree.children(grid).try_into().unwrap();
    let check = |tree: &mut UiTree, first_width, second_y| {
        layout(tree);
        let first_cell = Rect::new(0.0, 0.0, first_width, 5.0);
        let second_cell = Rect::new(first_width, second_y, 100.0 - first_width, 6.0);
        let third_cell = Rect::new(0.0, 20.0, first_width, 20.0);
        let origin = tree.bounds(grid).unwrap();
        for (node, expected) in [
            (first, first_cell),
            (second, second_cell),
            (third, third_cell),
        ] {
            assert_eq!(
                tree.bounds(node),
                Some(expected.translated([origin.x, origin.y]))
            );
        }
    };
    check(&mut tree, 32.0, 14.0);
    assert!(store.set_typed(tracks, "40px 1fr".into()));
    assert!(store.set_typed(alignment, "auto".into()));
    store.flush(&mut tree);
    check(&mut tree, 40.0, 0.0);
    assert!(store.set_typed(tracks, "repeat(1025, 1px)".into()));
    store.flush(&mut tree);
    check(&mut tree, 40.0, 0.0);
}

#[test]
fn sprite_fit_and_inset_scale_cascade_and_update_independently() {
    let source = |style| {
        parse_blueprint(&format!(
            r"
@fret(1)

style (sprite) {{
    {style}
}}
template Main {{
    sprite &panel {{
        width: 24px
        height: 24px
        texture: sheet
        nine-slice: caps
    }}
}}
            ",
        ))
        .unwrap()
    };
    let mut store = DataStore::new();
    let mut tree = UiTree::new();
    let fit = store.path("fit_mode");
    let scale = store.path("scale");
    let caps = store.path("caps");
    let sheet = store.path("sheet");
    assert!(store.set(fit, "contain".into()));
    assert!(store.set(scale, 2.into()));
    assert!(store.set(caps, [2.0, 5.0, 3.0, 4.0].into()));
    assert!(store.set(sheet, TextureId(4).into()));
    let mut mount = mount_blueprint(
        &mut tree,
        &mut store,
        source("fit: fit_mode; inset-scale: scale;"),
        "Main",
        None,
    )
    .unwrap();
    let root = mount.root();
    let mut text = TextLayoutCache::new();
    let mut cache = PaintCache::new();
    let mut list = DrawList::new();
    let mut check = |tree: &mut UiTree, fit, insets: Option<NineSliceInsets>| {
        layout(tree);
        extract_draw_list(tree, root, &mut text, &mut cache, 1.0, &mut list);
        let [DrawCmd::Sprite { paint, .. }] = list.commands() else {
            panic!("expected a single sprite");
        };
        assert_eq!(
            paint
                .and_then(|id| list.texture_fit(id))
                .unwrap_or_default(),
            fit
        );
        assert_eq!(
            paint
                .and_then(|id| list.texture_paint(id))
                .and_then(|paint| paint.nine_slice),
            insets
        );
    };
    check(
        &mut tree,
        TextureFit::Contain,
        Some(NineSliceInsets {
            inset_scale: 2.0,
            ..NineSliceInsets::from_array([2.0, 5.0, 3.0, 4.0])
        }),
    );
    for invalid in ["inset-scale: 0;", "fit: 3;", "isolate-layer: \"yes\";"] {
        let result = patch_blueprint(&mut tree, &mut store, &mut mount, source(invalid));
        assert!(result.is_err(), "accepted {invalid}");
        assert_eq!(mount.root(), root);
        check(
            &mut tree,
            TextureFit::Contain,
            Some(NineSliceInsets {
                inset_scale: 2.0,
                ..NineSliceInsets::from_array([2.0, 5.0, 3.0, 4.0])
            }),
        );
    }

    assert!(store.set(caps, UiValue::Null));
    assert!(store.set(fit, "cover".into()));
    mount.flush(&mut tree, &mut store).unwrap();
    check(&mut tree, TextureFit::Cover, None);
    let widths = [7.0, 8.0, 9.0, 10.0];
    assert!(store.set(caps, widths.into()));
    mount.flush(&mut tree, &mut store).unwrap();
    check(
        &mut tree,
        TextureFit::Cover,
        Some(NineSliceInsets {
            inset_scale: 2.0,
            ..NineSliceInsets::from_array(widths)
        }),
    );

    patch_blueprint(&mut tree, &mut store, &mut mount, source("")).unwrap();
    check(
        &mut tree,
        TextureFit::Fill,
        Some(NineSliceInsets::from_array(widths)),
    );
}

#[test]
fn rtl_mirrors_only_opted_in_sprite_and_icon_content() {
    let source = parse_blueprint(
        r#"
        @fret(1)

        template Main {
            box {
                flex-direction: "row"
                width: 160px
                height: 32px
                sprite {
                    width: 24px
                    height: 24px
                    texture: sheet
                    uv: region
                    nine-slice: caps
                    mirror-rtl: true
                    radius-top-left: 4
                }
                sprite {
                    width: 24px
                    height: 24px
                    texture: sheet
                    uv: region
                }
                icon {
                    width: 24px
                    height: 24px
                    path: "M2 3 H18 L5 20 Z"
                    mirror-rtl: true
                    padding-left: 3px
                }
                icon {
                    width: 24px
                    height: 24px
                    path: "M2 3 H18 L5 20 Z"
                    mirror-rtl: true
                    direction: "ltr"
                }
            }
        }
        "#,
    )
    .unwrap();
    let mut store = DataStore::new();
    let mut tree = UiTree::new();
    let texture = store.key::<TextureId>("sheet");
    let region = store.key::<[f32; 4]>("region");
    let caps = store.key::<[f32; 4]>("caps");
    assert!(store.set_typed(texture, TextureId(4)));
    assert!(store.set_typed(region, [0.125, 0.25, 0.625, 0.75]));
    assert!(store.set_typed(caps, [2.0, 5.0, 3.0, 4.0]));
    let mount = mount_blueprint(&mut tree, &mut store, source, "Main", None).unwrap();
    let root = mount.root();
    let row = tree.children(root)[0];
    let icon = tree.children(row)[2];
    let mut text = TextLayoutCache::new();
    let mut paint_cache = PaintCache::new();
    let mut list = DrawList::new();
    for direction in [Direction::Ltr, Direction::Rtl, Direction::Ltr] {
        tree.set_root_language(direction, None);
        layout(&mut tree);
        extract_draw_list(&tree, root, &mut text, &mut paint_cache, 1.0, &mut list);
        let [
            DrawCmd::Sprite {
                uv: sliced,
                paint: Some(paint),
                ..
            },
            DrawCmd::Sprite { uv: plain, .. },
            icons @ ..,
        ] = list.commands()
        else {
            panic!("expected both sprites before the icons");
        };
        let normal = UvRect {
            u0: 0.125,
            v0: 0.25,
            u1: 0.625,
            v1: 0.75,
        };
        assert_eq!(*plain, normal);
        let paint = list.texture_paint(*paint).unwrap();
        assert_eq!(paint.corners.top_left, 4.0);
        assert_eq!(paint.corners.top_right, 0.0);
        let caps = paint.nine_slice.unwrap();
        let content = tree.content_bounds(icon).unwrap();
        if direction.is_rtl() {
            assert_eq!(
                *sliced,
                UvRect {
                    u0: normal.u1,
                    u1: normal.u0,
                    ..normal
                }
            );
            assert_eq!(
                [caps.left, caps.right, caps.top, caps.bottom],
                [5.0, 2.0, 3.0, 4.0]
            );
            let [
                DrawCmd::PushTransform(matrix),
                DrawCmd::GlyphRun {
                    source: GlyphRunSource::Icon { bounds, .. },
                    ..
                },
                DrawCmd::PopTransform,
                DrawCmd::GlyphRun {
                    source: GlyphRunSource::Icon { .. },
                    ..
                },
            ] = icons
            else {
                panic!("expected only the inherited RTL icon to reflect");
            };
            assert_eq!(*bounds, content);
            let matrix = list.transform(*matrix).unwrap();
            assert_eq!(matrix[0], [-1.0, 0.0, 0.0, 0.0]);
            assert_eq!(matrix[3][0], 2.0 * content.x + content.width);
        } else {
            assert_eq!(*sliced, normal);
            assert_eq!(
                [caps.left, caps.right, caps.top, caps.bottom],
                [2.0, 5.0, 3.0, 4.0]
            );
            assert!(matches!(
                icons,
                [
                    DrawCmd::GlyphRun {
                        source: GlyphRunSource::Icon { .. },
                        ..
                    },
                    DrawCmd::GlyphRun {
                        source: GlyphRunSource::Icon { .. },
                        ..
                    },
                ]
            ));
        }
        assert!(list.is_balanced());
    }
}
