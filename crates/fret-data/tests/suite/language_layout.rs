use fret_core::layout::{LayoutPass, ViewportMetrics};
use fret_core::paint::{PaintCache, extract_draw_list};
use fret_core::text::TextLayoutCache;
use fret_core::{NodeKind, UiTree};
use fret_data::{DataStore, parse_blueprint, patch::mount_blueprint};
use fret_render::{
    BorderWidths, Corners, DrawCmd, DrawList, GlyphRunSource, Icon, IconPath, IconStyle,
    NineSliceInsets, Rect, TextureFit, TextureId, UvRect,
};

fn layout(tree: &mut UiTree) {
    tree.layout(LayoutPass::new(ViewportMetrics::new([240.0, 160.0])));
}

#[test]
fn border_sides_and_corners_override_bound_shorthands() {
    let source = parse_blueprint(
        r#"@fret(1)
extern readonly thickness: Length = "thickness"
extern readonly rounding: Length = "rounding"
skin Card {
    border_start_width: 4px
    border_bottom_width: 6px
    radius_top_start: 8px
    radius_bottom_end: 10px
}
export component Main() {
    frame &card(w: 80px, h: 40px, skin: Card, border_width: thickness,
        border_end_width: 9px, border_color: #ffffff, radius: rounding, radius_bottom_start: 12px)
}
"#,
    )
    .unwrap();
    let mut store = DataStore::new();
    let mut tree = UiTree::new();
    let thickness = store.path("thickness");
    let rounding = store.path("rounding");
    let px = fret_core::layout::Length::Px;
    assert!(store.set(thickness, px(2.0).into()));
    assert!(store.set(rounding, px(3.0).into()));
    let mut mount = mount_blueprint(&mut tree, &mut store, source, "Main", None).unwrap();
    let root = mount.root();
    let card = mount.named_node("card").unwrap();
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
            panic!("expected one painted card, got {:?}", list.commands());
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
    assert!(store.set(thickness, px(5.0).into()));
    assert!(store.set(rounding, px(7.0).into()));
    mount.flush(&mut tree, &mut store).unwrap();
    check(&mut tree, 5.0, 7.0);
}

#[test]
fn axis_spacing_shorthands_cascade_across_live_rtl_layout() {
    let source = parse_blueprint(
        r#"@fret(1)
extern readonly rtl: Bool = "rtl"
extern readonly space: Length = "space"
extern readonly margins: Length = "margins"
skin Panel { pad: 1px; pad_y: 6px }
export component Main() {
    col &panel(w: 100px, h: 64px, skin: Panel, pad_x: space, pad_start: 13px,
        direction: rtl ? .rtl : .ltr) {
        frame &child(size: 10px, margin_x: margins, margin_y: 4px, margin_top: 9px)
    }
}
"#,
    )
    .unwrap();
    let mut store = DataStore::new();
    let mut tree = UiTree::new();
    let rtl = store.path("rtl");
    let space = store.path("space");
    let margins = store.path("margins");
    let px = fret_core::layout::Length::Px;
    assert!(store.set(rtl, false.into()));
    assert!(store.set(space, px(8.0).into()));
    assert!(store.set(margins, px(5.0).into()));
    let mut mount = mount_blueprint(&mut tree, &mut store, source, "Main", None).unwrap();
    let panel = mount.named_node("panel").unwrap();
    let child = mount.named_node("child").unwrap();
    let check = |tree: &mut UiTree, left, right, margin_x| {
        layout(tree);
        let bounds = tree.bounds(panel).unwrap();
        assert_eq!(
            tree.content_bounds(panel),
            Some(Rect::new(
                bounds.x + left,
                bounds.y + 6.0,
                100.0 - left - right,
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
    check(&mut tree, 13.0, 8.0, 5.0);
    assert!(store.set(rtl, true.into()));
    mount.flush(&mut tree, &mut store).unwrap();
    check(&mut tree, 8.0, 13.0, 5.0);
    assert!(store.set(space, px(14.0).into()));
    assert!(store.set(margins, px(7.0).into()));
    mount.flush(&mut tree, &mut store).unwrap();
    check(&mut tree, 14.0, 13.0, 7.0);
}

#[test]
fn grid_tracks_and_align_self_reach_taffy_and_update_live() {
    let source = parse_blueprint(
        r#"@fret(1)
extern readonly expanded: Bool = "expanded"
skin Tracks { rows: [repeat(2, 20px)] }
export component Main() {
    grid &matrix(w: 100px, h: 40px, skin: Tracks, cols: [2rem, minmax(10px, 1fr)], align_x: .stretch) {
        when expanded { cols: [40px, 1fr] }
        frame &first(h: 5px)
        frame &second(h: 6px, self_align_y: expanded ? .start : .end)
        frame &third(self_align_y: .stretch)
    }
}
"#,
    )
    .unwrap();
    let mut store = DataStore::new();
    let mut tree = UiTree::new();
    let expanded = store.path("expanded");
    assert!(store.set(expanded, false.into()));
    let mut mount = mount_blueprint(&mut tree, &mut store, source, "Main", None).unwrap();
    let [grid, first, second, third] =
        ["matrix", "first", "second", "third"].map(|name| mount.named_node(name).unwrap());
    let check = |tree: &mut UiTree, first_width, second_y| {
        layout(tree);
        let origin = tree.bounds(grid).unwrap();
        for (node, expected) in [
            (first, Rect::new(0.0, 0.0, first_width, 5.0)),
            (
                second,
                Rect::new(first_width, second_y, 100.0 - first_width, 6.0),
            ),
            (third, Rect::new(0.0, 20.0, first_width, 20.0)),
        ] {
            assert_eq!(
                tree.bounds(node),
                Some(expected.translated([origin.x, origin.y]))
            );
        }
    };
    check(&mut tree, 32.0, 14.0);
    assert!(store.set(expanded, true.into()));
    mount.flush(&mut tree, &mut store).unwrap();
    check(&mut tree, 40.0, 0.0);
}

#[test]
fn image_fit_cascades_into_the_packaged_texture_draw() {
    use fret_compiler::{CompileOptions, MemoryPackageFs};
    use fret_data::runtime::{BundleMountOptions, FretBundle};

    let mut fs = MemoryPackageFs::new();
    fs.insert_text(
        "fret.toml",
        "[package]\nname = 'media'\nversion = '1.0.0'\nrole = 'app'\nentry = 'src/main.fret'\n[assets]\ninclude = ['assets/panel.png']\n",
    );
    fs.insert_text(
        "src/main.fret",
        r#"@fret(1)
extern readonly cropped: Bool = "cropped"
tokens Media { panel: AssetRef<Image> = "assets/panel.png" }
skin Panel { fit: .contain }
export component Main() {
    image &panel($Media.panel, size: 24px, skin: Panel) {
        when cropped { fit: .cover }
    }
}
"#,
    );
    fs.insert_bytes(
        "assets/panel.png",
        include_bytes!("../../../../kits/fret-test/tests/goldens/tile.png").to_vec(),
    );
    let bundle = FretBundle::compile_package(&fs, "", None, &CompileOptions::default()).unwrap();
    let texture = TextureId(4);
    let mut store = DataStore::new();
    let mut tree = UiTree::new();
    let cropped = store.path("cropped");
    assert!(store.set(cropped, false.into()));
    let mut mount = bundle
        .mount(
            "Main",
            &mut tree,
            &mut store,
            BundleMountOptions {
                extern_paths: &[cropped],
                textures: &[(bundle.asset(0).unwrap().digest, texture)],
                ..Default::default()
            },
        )
        .unwrap();
    let mut list = DrawList::new();
    let mut text = TextLayoutCache::new();
    let mut cache = PaintCache::new();
    let root = mount.root();
    let mut check_fit = |tree: &mut UiTree, fit| {
        layout(tree);
        extract_draw_list(tree, root, &mut text, &mut cache, 1.0, &mut list);
        let [
            DrawCmd::Sprite {
                texture: drawn,
                paint,
                ..
            },
        ] = list.commands()
        else {
            panic!("expected a single sprite, got {:?}", list.commands());
        };
        assert_eq!(*drawn, texture);
        assert_eq!(
            paint
                .and_then(|id| list.texture_fit(id))
                .unwrap_or_default(),
            fit
        );
    };
    check_fit(&mut tree, TextureFit::Contain);
    for (cropping, fit) in [(true, TextureFit::Cover), (false, TextureFit::Contain)] {
        assert!(store.set(cropped, cropping.into()));
        mount.flush(&mut tree, &mut store).unwrap();
        check_fit(&mut tree, fit);
    }
}

#[test]
fn retained_sprite_fit_and_inset_scale_update_independently() {
    let mut store = DataStore::new();
    let mut tree = UiTree::new();
    let source =
        parse_blueprint("@fret(1)\nexport component Main() { frame &panel(size: 24px) }").unwrap();
    let mount = mount_blueprint(&mut tree, &mut store, source, "Main", None).unwrap();
    let panel = mount.named_node("panel").unwrap();
    let mut text = TextLayoutCache::new();
    let mut cache = PaintCache::new();
    let mut list = DrawList::new();
    let first = NineSliceInsets::from_array([2.0, 5.0, 3.0, 4.0]);
    let updated = NineSliceInsets::from_array([7.0, 8.0, 9.0, 10.0]);
    let mut current_fit = TextureFit::Fill;
    for (fit, insets) in [
        (
            TextureFit::Contain,
            Some(NineSliceInsets {
                inset_scale: 2.0,
                ..first
            }),
        ),
        (TextureFit::Cover, None),
        (
            TextureFit::Cover,
            Some(NineSliceInsets {
                inset_scale: 2.0,
                ..updated
            }),
        ),
        (TextureFit::Fill, Some(updated)),
    ] {
        tree.node_mut(panel)
            .unwrap()
            .set_kind(NodeKind::Sprite {
                texture: TextureId(4),
                uv: UvRect::FULL,
                nine_slice: insets,
            })
            .unwrap();
        assert_eq!(tree.set_sprite_fit(panel, fit), fit != current_fit);
        current_fit = fit;
        layout(&mut tree);
        extract_draw_list(&tree, mount.root(), &mut text, &mut cache, 1.0, &mut list);
        let [DrawCmd::Sprite { paint, .. }] = list.commands() else {
            panic!("expected a single sprite, got {:?}", list.commands());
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
    }
}

#[test]
fn rtl_mirrors_only_opted_in_sprite_and_icon_content() {
    use fret_core::layout::Direction;
    let source = parse_blueprint(
        r#"@fret(1)
export component Main() {
    row(w: 160px, h: 32px) {
        frame &sliced(size: 24px)
        frame &plain(size: 24px)
        frame &mirrored(size: 24px, pad_start: 3px)
        frame &fixed(size: 24px, direction: .ltr)
    }
}
"#,
    )
    .unwrap();
    let mut store = DataStore::new();
    let mut tree = UiTree::new();
    let mount = mount_blueprint(&mut tree, &mut store, source, "Main", None).unwrap();
    let root = mount.root();
    let [sliced, plain, mirrored, fixed] =
        ["sliced", "plain", "mirrored", "fixed"].map(|name| mount.named_node(name).unwrap());
    let normal = UvRect {
        u0: 0.125,
        v0: 0.25,
        u1: 0.625,
        v1: 0.75,
    };
    let insets = NineSliceInsets::from_array([2.0, 5.0, 3.0, 4.0]);
    for (node, caps) in [(sliced, Some(insets)), (plain, None)] {
        tree.node_mut(node)
            .unwrap()
            .set_kind(NodeKind::Sprite {
                texture: TextureId(4),
                uv: normal,
                nine_slice: caps,
            })
            .unwrap();
    }
    for node in [mirrored, fixed] {
        tree.node_mut(node)
            .unwrap()
            .set_kind(NodeKind::Icon(Icon::new([IconPath::new(
                "M2 3 H18 L5 20 Z",
                IconStyle::Fill,
            )])))
            .unwrap();
    }
    for id in [sliced, mirrored, fixed] {
        tree.node_mut(id)
            .unwrap()
            .edit_style(|style| style.mirror_rtl = true)
            .unwrap();
    }
    tree.node_mut(sliced)
        .unwrap()
        .edit_style(|style| style.corners.top_left = 4.0)
        .unwrap();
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
            panic!(
                "expected both sprites before the icons, got {:?}",
                list.commands()
            );
        };
        assert_eq!(*plain, normal);
        let paint = list.texture_paint(*paint).unwrap();
        assert_eq!(
            (paint.corners.top_left, paint.corners.top_right),
            (4.0, 0.0)
        );
        let caps = paint.nine_slice.unwrap();
        let content = tree.content_bounds(mirrored).unwrap();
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
                panic!("expected the inherited RTL icon to reflect, got {icons:?}");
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
