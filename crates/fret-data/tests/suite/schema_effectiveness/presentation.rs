use fret_core::{
    PointerFilter,
    layout::{AxisSizing, ContainerTopology, LayoutDirection, Length},
    layout::{LayoutPass, ViewportMetrics},
    text::{FontStyle, TextLayoutCache},
};
use fret_render::{Color, Corners, DrawCmd, Gradient};

use super::Fixture;

#[test]
fn sizes_alignment_and_grid_tracks_reach_layout() {
    let mut scene = Fixture::new(
        r#"@fret(1)
export component Main() {
    col &panel(w: 140px, gap: 8px) {
        row &bar(w: .fill, h: 28px, gap_x: 6px, align_y: .center) {
            frame &fixed(w: 30px, h: 10px)
            frame &flex(w: 1fr, h: 16px)
        }
        grid &matrix(w: 90px, h: 30px, cols: [30px, 60px], rows: [30px]) {
            frame &tile(grid_col: 2, w: 40px, aspect_ratio: 2.0, self_align_x: .end)
        }
        flow &flow(dir: .col, w: 30px, h: 25px, gap: 3px) {
            frame &first(size: 8px)
            frame &second(size: 8px)
        }
        stack &overlay(w: 80px, h: 30px) {
            frame &badge(size: 8px, anchor: .bottom_end)
        }
    }
}
"#,
    );
    scene.layout();
    for (name, expected) in [
        ("panel", ContainerTopology::Col),
        ("bar", ContainerTopology::Row),
        ("matrix", ContainerTopology::Grid),
        ("flow", ContainerTopology::Flow),
        ("overlay", ContainerTopology::Stack),
        ("fixed", ContainerTopology::Frame),
    ] {
        assert_eq!(
            scene.tree.style(scene.node(name)).unwrap().topology,
            Some(expected)
        );
    }
    let bounds = |name| scene.tree.bounds(scene.node(name)).unwrap();
    let bar = bounds("bar");
    let fixed = bounds("fixed");
    let flex = bounds("flex");
    assert_eq!((bar.width, fixed.width, fixed.height), (140.0, 30.0, 10.0));
    assert_eq!(
        (
            fixed.y - bar.y,
            flex.x - (fixed.x + fixed.width),
            flex.width
        ),
        (9.0, 6.0, 104.0)
    );
    let matrix = bounds("matrix");
    let tile = bounds("tile");
    assert_eq!(
        (
            matrix.y - (bar.y + bar.height),
            tile.x - matrix.x,
            tile.width,
            tile.height
        ),
        (8.0, 50.0, 40.0, 20.0)
    );
    let first = bounds("first");
    assert_eq!(bounds("second").y - (first.y + first.height), 3.0);
    let overlay = bounds("overlay");
    let badge = bounds("badge");
    assert_eq!(
        (badge.x + badge.width, badge.y + badge.height),
        (overlay.x + overlay.width, overlay.y + overlay.height)
    );
}

#[test]
fn logical_edges_follow_inherited_direction_in_layout() {
    let mut scene = Fixture::new(
        r#"@fret(1)
component Panel(rtl: Bool) {
    row(w: 120px, h: 30px, direction: rtl ? .rtl : .ltr, pad_start: 11px, pad_end: 3px, pad_y: 4px) {
        frame(w: 20px, h: 12px, margin_start: 7px, margin_end: 2px)
    }
}

export component Main() {
    col {
        Panel &ltr(rtl: false)
        Panel &rtl(rtl: true)
    }
}
"#,
    );
    scene.layout();
    for (name, direction, offset) in [
        ("ltr", LayoutDirection::Ltr, 18.0),
        ("rtl", LayoutDirection::Rtl, 82.0),
    ] {
        let panel = scene.node(name);
        let [child] = scene.tree.children(panel) else {
            panic!("expected one panel child")
        };
        let style = scene.tree.style(*child).unwrap();
        assert_eq!(
            (style.margin.start, style.margin.end),
            (Length::Px(7.0), Length::Px(2.0))
        );
        assert_eq!(scene.tree.style(panel).unwrap().direction, direction);
        let panel = scene.tree.bounds(panel).unwrap();
        let child = scene.tree.bounds(*child).unwrap();
        assert_eq!(
            (child.x - panel.x, child.y - panel.y),
            (offset, 4.0),
            "{direction:?}"
        );
    }
}

#[test]
fn reverse_flow_and_hud_safe_area_reach_the_solver() {
    let mut scene = Fixture::with_externs(
        r#"@fret(1)
extern title_safe: Bool
export component Main() {
    hud_layer &hud(w: .fill, h: .fill, safe_area: title_safe ? .title : .action) {
        flow &lane(w: 100px, h: 24px, anchor: .top_start, reverse: true, gap: 3px) {
            frame &first(size: 8px)
            frame &second(size: 8px)
        }
    }
}
"#,
        [("title_safe", true.into())],
    );
    let lane = scene.node("lane");
    let first = scene.node("first");
    let second = scene.node("second");
    scene.layout();
    let bounds = scene.tree.bounds(lane).unwrap();
    assert_eq!((bounds.x, bounds.y), (12.0, 8.0));
    let x = |scene: &Fixture, node| scene.tree.bounds(node).unwrap().x;
    assert_eq!(x(&scene, first) - x(&scene, second), 11.0);
    scene.set("title_safe", false);
    scene.layout();
    let bounds = scene.tree.bounds(lane).unwrap();
    assert_eq!((bounds.x, bounds.y), (6.0, 4.0));
}

#[test]
fn paint_slots_reach_draw_commands_and_hit_policy() {
    let mut scene = Fixture::new(
        r##"@fret(1)
export component Main() {
    row {
        frame &solid(w: 40px, h: 20px, bg: #ff0000, border_color: #0000ff, border_width: 2px, radius: 3px, opacity: 0.5, hit: .opaque)
        frame &gradient(w: 40px, h: 20px, bg: linear_gradient(0.5rad, [(#ffffff, ratio(0.0)), (#0000ff, ratio(1.0))]), hit: .none)
    }
}
"##,
    );
    scene.layout();
    let solid = scene.node("solid");
    let gradient = scene.node("gradient");
    assert_eq!(
        scene.tree.style(solid).unwrap().pointer_filter,
        PointerFilter::Stop
    );
    assert_eq!(scene.tree.hit_test(scene.root(), [10.0, 10.0]), Some(solid));
    assert_ne!(
        scene.tree.hit_test(scene.root(), [50.0, 10.0]),
        Some(gradient)
    );
    let list = scene.draw();
    assert!(list.commands().iter().any(
        |cmd| matches!(cmd, DrawCmd::SdfQuad { fill, opacity, paint: Some(paint), .. }
        if *fill == Color::from_srgb8(255, 0, 0, 255) && *opacity == 0.5
            && list.quad_paint(*paint).is_some_and(|paint| paint.corners == Corners::all(3.0)))
    ));
    let style = scene.tree.style(gradient).unwrap();
    let Some(Gradient::Linear { angle, stops, .. }) = style.decoration.and_then(|d| d.gradient)
    else {
        panic!("expected a projected gradient")
    };
    assert_eq!(angle, 0.5);
    assert_eq!(
        stops.iter().map(|stop| stop.color).collect::<Vec<_>>(),
        [Color::WHITE, Color::from_srgb8(0, 0, 255, 255)]
    );
}

#[test]
fn bounded_text_and_transforms_reach_retained_consumers() {
    let mut scene = Fixture::with_externs(
        r#"@fret(1)
extern origin: Number = "host.origin"
export component Main() {
    state scale: Number = 2.0
    col {
        text &caption("A long file name to truncate", w: clamp(28px, 40px, 44px), truncate: true, max_lines: 1)
        frame &translated(w: 20px, h: 10px, x: 7px, y: 4px, scale_x: 2.0, rotate: 0.25rad)
        frame &mirrored(w: 20px, h: 10px, direction: .rtl, transform: { x: 7px, y: 4px, scale_x: scale, rotate: 0.25rad }) {
            when .rtl {
                transform: { pivot: (1.0, 0.5) }
                origin_x: origin
            }
        }
        frame &scalar_origin(w: 20px, h: 10px, origin_y: 0.25)
    }
}
"#,
        [("host.origin", 0.75.into())],
    );
    scene.layout();
    let caption = scene.node("caption");
    assert_eq!(scene.tree.bounds(caption).unwrap().width, 40.0);
    let leaf = scene.tree.node_text_leaf_payload(caption).unwrap();
    assert_eq!(leaf.max_lines.map(|lines| lines.get()), Some(1));
    assert!(leaf.truncate);
    let node = scene.node("translated");
    assert_eq!(
        scene.tree.style(node).unwrap().w,
        Some(AxisSizing::Fixed(Length::Px(20.0)))
    );
    let transform = scene.tree.transform(node).unwrap();
    assert_eq!(transform.translate, [7.0, 4.0]);
    assert_eq!(transform.scale, [2.0, 1.0]);
    assert_eq!(transform.rotation, 0.25);
    let mirrored = scene.tree.transform(scene.node("mirrored")).unwrap();
    assert_eq!(mirrored.translate, transform.translate);
    assert_eq!(mirrored.scale, transform.scale);
    assert_eq!(mirrored.rotation, transform.rotation);
    assert_eq!(mirrored.origin, [0.75, 0.5]);
    let scalar = scene.tree.transform(scene.node("scalar_origin")).unwrap();
    assert_eq!(scalar.origin, [0.5, 0.25]);
    scene.set("host.origin", 0.125);
    let mirrored = scene.tree.transform(scene.node("mirrored")).unwrap();
    assert_eq!(mirrored.origin, [0.125, 0.5]);
}

#[test]
fn retained_keys_preserve_typed_identity_for_full_width_integers() {
    use fret_core::value::NodeKey;

    let mut scene = Fixture::with_externs(
        r#"@fret(1)
extern column: RowKey = "host.column"
extern offset: Int = "host.offset"
export component Main() {
    row {
        frame &unsigned(key: column)
        frame &signed(key: offset)
        frame &text(key: "18446744073709551615")
    }
}
"#,
        [
            ("host.column", u64::MAX.into()),
            ("host.offset", 0i64.into()),
        ],
    );
    let unsigned = scene.node("unsigned");
    let signed = scene.node("signed");
    let text = scene.node("text");
    assert_eq!(scene.tree.key(text), Some("18446744073709551615"));
    assert_eq!(
        scene.tree.key(unsigned).and_then(NodeKey::decode),
        Some(NodeKey::Unsigned(u64::MAX))
    );
    assert_eq!(
        scene.tree.key(signed).and_then(NodeKey::decode),
        Some(NodeKey::Signed(0))
    );
    assert_ne!(scene.tree.key(unsigned), scene.tree.key(text));
    scene.set("host.column", u64::MAX - 1);
    scene.set("host.offset", i64::MIN);
    assert_eq!(
        scene.tree.key(unsigned).and_then(NodeKey::decode),
        Some(NodeKey::Unsigned(u64::MAX - 1))
    );
    assert_eq!(
        scene.tree.key(signed).and_then(NodeKey::decode),
        Some(NodeKey::Signed(i64::MIN))
    );
    let allocation = allocation_counter::measure(|| {
        std::hint::black_box(NodeKey::Unsigned(u64::MAX).encode());
        std::hint::black_box(NodeKey::Signed(i64::MIN).encode());
    });
    assert_eq!(allocation.count_total, 0);
}

#[test]
fn shadow_and_polygon_reach_paint_and_polygon_governs_hit_testing() {
    let mut scene = Fixture::with_externs(
        r##"@fret(1)
extern enabled: Bool
export component Main() {
    frame &panel(
        size: 40px,
        bg: #fff,
        hit: .opaque,
        box_shadow: enabled ? { color: #0008, offset_y: 2px, blur: 3px } : null,
        clip_path: enabled ? [(0px, 0px), (100%, 0px), (0px, 100%)] : null,
    )
}
"##,
        [("enabled", true.into())],
    );
    scene.layout();
    let panel = scene.node("panel");
    assert_eq!(scene.tree.hit_test(scene.root(), [8.0, 8.0]), Some(panel));
    assert_ne!(scene.tree.hit_test(scene.root(), [32.0, 32.0]), Some(panel));
    let draw = scene.draw();
    assert!(
        draw.commands()
            .iter()
            .any(|cmd| { matches!(cmd, DrawCmd::PushClip(fret_render::ClipShape::Polygon(_))) })
    );
    let shadow = draw
        .commands()
        .iter()
        .find_map(|cmd| {
            let DrawCmd::SdfQuad {
                paint: Some(paint), ..
            } = cmd
            else {
                return None;
            };
            draw.decoration(draw.quad_paint(*paint)?.decoration?)?
                .shadows
                .first()
        })
        .unwrap();
    assert_eq!(
        (shadow.offset, shadow.blur, shadow.spread, shadow.inset),
        ([0.0, 2.0], 3.0, 0.0, false)
    );
    scene.set("enabled", false);
    assert_eq!(scene.tree.hit_test(scene.root(), [32.0, 32.0]), Some(panel));
    assert!(scene.tree.style(panel).unwrap().decoration.is_none());
}

#[test]
fn aria_properties_and_touch_policy_follow_live_bindings() {
    use fret_core::{
        input::TouchAction,
        semantics::{AriaCurrent, Orientation, SemanticsFlags, SortDirection},
    };

    let mut scene = Fixture::with_externs(
        r#"@fret(1)
extern active: Bool
export component Main() {
    col {
        frame &field(
            aria_expanded: active,
            aria_required: active,
            aria_errormessage: active ? &error : null,
            aria_orientation: active ? .vertical : null,
            aria_sort: active ? .ascending : .none,
            aria_current: active,
            aria_roledescription: active ? "picker" : null,
            touch_action: active ? .pan_y : .none,
        )
        text &error("Choose a file")
    }
}
"#,
        [("active", true.into())],
    );
    let field = scene.node("field");
    let error = scene.node("error");
    let sem = scene.tree.semantic_node(field).unwrap();
    assert!(sem.flags.contains(SemanticsFlags::EXPANDED));
    assert_eq!(sem.orientation, Some(Orientation::Vertical));
    let props = sem.properties.unwrap();
    assert_eq!(props.required, Some(true));
    assert_eq!(props.error_message, Some(error));
    assert_eq!(props.sort_direction, Some(SortDirection::Ascending));
    assert_eq!(props.current, Some(AriaCurrent::True));
    assert_eq!(props.role_description.as_deref(), Some("picker"));
    assert_eq!(
        scene.tree.style(field).unwrap().touch_action,
        TouchAction::PanY
    );
    scene.set("active", false);
    let sem = scene.tree.semantic_node(field).unwrap();
    assert!(sem.flags.contains(SemanticsFlags::COLLAPSED));
    assert!(!sem.flags.contains(SemanticsFlags::EXPANDED));
    assert_eq!(sem.orientation, None);
    let props = sem.properties.unwrap();
    assert_eq!(props.required, Some(false));
    assert_eq!(props.error_message, None);
    assert_eq!(props.sort_direction, Some(SortDirection::None));
    assert_eq!(props.current, Some(AriaCurrent::False));
    assert_eq!(props.role_description, None);
    assert_eq!(
        scene.tree.style(field).unwrap().touch_action,
        TouchAction::None
    );
}

#[test]
fn retained_typography_uses_the_style_for_measurement() {
    let mut scene = Fixture::new(
        r#"@fret(1)
export component Main() { text &label("Typography") }
"#,
    );
    let mut text = TextLayoutCache::new();
    assert!(
        text.register_font_bytes(include_bytes!(
            "../../../../../registries/fret-ui-app/fonts/InterVariable.ttf"
        )) > 0
    );
    let viewport = ViewportMetrics::new([240.0, 160.0]);
    scene
        .tree
        .layout(LayoutPass::new(viewport).with_text(&mut text, 1.0));
    let label = scene.node("label");
    let before = scene.tree.bounds(label).unwrap();
    let mut style = scene.tree.text_style(label).cloned().unwrap_or_default();
    style.font_size = Length::Px(30.0);
    style.font_style = FontStyle::Italic;
    style.letter_spacing = 2.0;
    scene
        .tree
        .node_mut(label)
        .unwrap()
        .set_text_style(Some(style))
        .unwrap();
    scene
        .tree
        .layout(LayoutPass::new(viewport).with_text(&mut text, 1.0));
    let after = scene.tree.bounds(label).unwrap();
    assert!(after.height > before.height, "{before:?} -> {after:?}");
    assert_eq!(
        scene.tree.text_style(label).unwrap().font_style,
        FontStyle::Italic
    );
}
