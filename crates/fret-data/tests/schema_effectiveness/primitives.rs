use fret_core::{
    NodeKind,
    text::{EnterKeyHint, ImePurpose, InputMode},
};
use fret_data::{TextureResolution, UiValue, asset::AssetUri};
use fret_render::{
    AxisStretchMode, Color, DrawCmd, IconStyle, MaterialId, NineSliceInsets, Rect, StrokeLineCap,
    StrokeLineJoin, TextureFit, TextureId, UvRect,
};

use super::super::{Coverage, Fixture, Property};

pub(crate) fn check(coverage: &mut Coverage) {
    editors_and_slots(coverage);
    textures(coverage);
    icons(coverage);
    materials(coverage);
}

fn styled<'a>(
    coverage: &'a mut Coverage,
    tag: &'static str,
    attrs: &'a str,
) -> impl FnMut(&'static str, &str) -> Fixture + 'a {
    move |name, value| {
        coverage.record(Property::Tag(tag, name));
        Fixture::styled(tag, attrs, name, value)
    }
}

fn editors_and_slots(coverage: &mut Coverage) {
    coverage.record(Property::Tag("rich_text", "value"));
    let scene = Fixture::new("@fret(1)\ntemplate Main { rich_text(\"Readable\"); }");
    assert!(
        matches!(scene.tree.kind(scene.node()), Some(NodeKind::RichText(text)) if text.text == "Readable")
    );

    coverage.record(Property::Tag("text", "selectable"));
    let scene = Fixture::new(
        r#"@fret(1)
template Main { text { value: "Copy me"; selectable: true } }"#,
    );
    assert!(scene.tree.is_text_selectable(scene.node()));

    for (tag, multiline) in [
        ("text_input", true),
        ("text-input", true),
        ("text_area", false),
        ("text-area", false),
    ] {
        let source_tag = tag.replace('-', "_");
        let sample = |name, value| {
            coverage.record(Property::Tag(tag, name));
            Fixture::new(&format!(
                "@fret(1)\ntemplate Main {{ {source_tag} {{ {name}: {value} }} }}"
            ))
        };
        observe_fields!(sample, |scene: &Fixture| scene.tree.text_edit(scene.node()).unwrap().config().unwrap();
            "multiline": if multiline { "true" } else { "false" } => multiline = multiline;
            "primary-enter-submit": "true" => submit_on_primary_enter = true;
            "clear-on-escape": "true" => clear_on_escape = true;
            "select-all-on-focus": "true" => select_all_on_focus = true;
            "deselect-on-focus-loss": "false" => deselect_on_focus_loss = false;
            "middle-mouse-paste": "true" => middle_mouse_paste = true;
            "max-length": "12" => max_length = Some(12);
            "caret-blink-ms": "42" => caret_blink_interval_ms = Some(42);
            "ime-purpose": r#""search""# => ime_purpose = ImePurpose::Search;
            "input-mode": r#""decimal""# => input_mode = Some(InputMode::Decimal);
            "enter-key-hint": r#""send""# => enter_key_hint = Some(EnterKeyHint::Send);
        );
    }

    coverage.record(Property::Tag("host_slot", "key"));
    let scene = Fixture::new(
        r#"@fret(1)
template Main { host_slot { key: "inspector" } }"#,
    );
    assert_eq!(scene.mount.host_slot("inspector"), Some(scene.node()));
    assert!(scene.mount.is_host_container(scene.node()));

    coverage.record(Property::Tag("render-slot", "id"));
    let mut scene = Fixture::new(
        r#"
@fret(1)

template Main {
    render_slot {
        id: 37
        width: 20px
        height: 20px
    }
}
"#,
    );
    scene.layout();
    assert!(matches!(
        scene.draw().commands(),
        [DrawCmd::RenderSlot { id: 37, .. }]
    ));
}

fn resolve_texture(scene: &mut Fixture, uri: &str, texture: TextureId) {
    let uri = AssetUri::new(uri).unwrap();
    assert!(
        scene
            .store
            .set_texture_resolution(&uri, TextureResolution::Ready(texture))
    );
    scene
        .mount
        .flush(&mut scene.tree, &mut scene.store)
        .unwrap();
}

fn drawn_texture(scene: &mut Fixture) -> TextureId {
    scene.layout();
    match scene.draw().commands() {
        [DrawCmd::Sprite { texture, .. } | DrawCmd::ExternalTexture { texture, .. }] => *texture,
        commands => panic!("expected one texture draw, got {commands:?}"),
    }
}

fn textures(coverage: &mut Coverage) {
    for tag in ["sprite", "nine_slice", "viewport"] {
        let is_viewport = tag == "viewport";
        let size = "width: 40px; height: 40px";
        let mut scene = styled(coverage, tag, size)("texture", r#""main.png""#);
        resolve_texture(&mut scene, "main.png", TextureId(11));
        assert_eq!(drawn_texture(&mut scene), TextureId(11), "{tag} texture");

        let mut scene = styled(
            coverage,
            tag,
            r#"width: 40px; height: 40px; texture: "main.png""#,
        )("fallback-texture", r#""fallback.png""#);
        resolve_texture(&mut scene, "fallback.png", TextureId(23));
        assert_eq!(
            drawn_texture(&mut scene),
            TextureId(23),
            "{tag} fallback-texture"
        );

        let mut scene = styled(
            coverage,
            tag,
            r#"width: 40px; height: 40px; texture: "main.png""#,
        )("fallback-color", "\"#ff0000\"");
        scene.layout();
        assert!(
            matches!(scene.draw().commands(), [DrawCmd::SdfQuad { fill, .. }] if *fill == Color::from_srgb8(255, 0, 0, 255)),
            "{tag} fallback-color"
        );

        let mut scene = styled(coverage, tag, size)("uv", "region");
        scene.set("region", UiValue::Vec4([0.125, 0.25, 0.75, 0.875]));
        let Some(NodeKind::Sprite { uv, .. } | NodeKind::Viewport { uv, .. }) =
            scene.tree.kind(scene.node())
        else {
            panic!("expected a media node ({tag})");
        };
        assert_eq!(
            *uv,
            UvRect {
                u0: 0.125,
                v0: 0.25,
                u1: 0.75,
                v1: 0.875
            },
            "{tag} uv"
        );

        if is_viewport {
            observe_fields!(styled(coverage, tag, size), |scene: &Fixture| {
                let Some(NodeKind::Viewport { fit, interactive, .. }) = scene.tree.kind(scene.node()) else { panic!("expected viewport") };
                Viewport { fit: *fit, interactive: *interactive }
            };
                "fit": r#""cover""# => fit = TextureFit::Cover;
                "interactive": "true" => interactive = true;
            );
            let mut scene = styled(coverage, tag, size)("stretch-shrink", "2");
            scene.layout();
            assert_eq!(
                scene.tree.viewport_target_size(scene.node()),
                Some([20.0, 20.0])
            );
        } else {
            let mut scene = styled(
                coverage,
                tag,
                r#"width: 40px; height: 40px; texture: "main.png""#,
            )("fit", r#""contain""#);
            resolve_texture(&mut scene, "main.png", TextureId(11));
            scene.layout();
            let sample = |point| {
                scene
                    .tree
                    .sprite_point_to_uv(scene.node(), point, [80.0, 40.0], None)
            };
            assert_eq!(sample([20.0, 20.0]), Some([0.5, 0.5]), "{tag} fit");
            assert_eq!(sample([20.0, 5.0]), None, "{tag} fit");
            sprite_options(coverage, tag);
        }
    }
}

struct Viewport {
    fit: TextureFit,
    interactive: bool,
}

fn sprite_options(coverage: &mut Coverage, tag: &'static str) {
    let mut scene = styled(coverage, tag, "")("nine-slice", "insets");
    scene.set("insets", UiValue::Vec4([2.0, 3.0, 4.0, 5.0]));
    assert!(
        matches!(scene.tree.kind(scene.node()), Some(NodeKind::Sprite { nine_slice: Some(insets), .. })
        if *insets == NineSliceInsets::from_array([2.0, 3.0, 4.0, 5.0])),
        "{tag} nine-slice"
    );
    let scene = styled(coverage, tag, "")("inset-scale", "2");
    assert!(
        matches!(scene.tree.kind(scene.node()), Some(NodeKind::Sprite { nine_slice: Some(insets), .. }) if insets.inset_scale == 2.0),
        "{tag} inset-scale"
    );
    observe_fields!(styled(coverage, tag, ""), |scene: &Fixture| scene.tree.nine_slice_style(scene.node());
        "nine-slice-x": r#""tile""# => horizontal_stretch = AxisStretchMode::Tile;
        "nine-slice-y": r#""tile-fit""# => vertical_stretch = AxisStretchMode::TileFit;
        "omit-center": "true" => omit_center = true;
    );
    let radial = |scene: &Fixture| scene.tree.sprite_radial_fill(scene.node()).unwrap();
    observe_fields!(styled(coverage, tag, ""), radial;
        "radial-fill": "0.25" => amount = 0.25;
    );
    observe_fields!(styled(coverage, tag, "radial-fill: 0.25"), radial;
        "radial-start-angle": "1.5" => start_angle = 1.5;
        "radial-clockwise": "false" => clockwise = false;
    );
}

fn icon(scene: &Fixture) -> &fret_render::Icon {
    let Some(NodeKind::Icon(icon)) = scene.tree.kind(scene.node()) else {
        panic!("expected icon")
    };
    icon
}

fn icons(coverage: &mut Coverage) {
    const PATH: &str = r#""M0 0 L20 0 L0 10 Z""#;
    let scene = styled(coverage, "icon", "")("icon-path", PATH);
    assert_eq!(icon(&scene).paths()[0].data, "M0 0 L20 0 L0 10 Z");
    let attrs = format!("icon-path: {PATH}");
    let scene = styled(coverage, "icon", &attrs)("view-box", r#""1 2 20 10""#);
    assert_eq!(icon(&scene).view_box(), Rect::new(1.0, 2.0, 20.0, 10.0));
    let path = |scene: &Fixture| icon(scene).paths()[0].clone();
    observe_fields!(styled(coverage, "icon", &attrs), path;
        "fill-rule": r#""evenodd""# => style = IconStyle::EvenOddFill;
        "stroke-width": "2" => style = IconStyle::Stroke { width: 2.0 };
    );
    let attrs = format!("{attrs}; stroke-width: 2");
    observe_fields!(styled(coverage, "icon", &attrs), path;
        "stroke-linecap": r#""square""# => line_cap = StrokeLineCap::Square;
        "stroke-linejoin": r#""miter""# => line_join = StrokeLineJoin::Miter;
    );
}

fn materials(coverage: &mut Coverage) {
    coverage.general(&["material", "vertex-count"]);
    let scene = Fixture::new(
        r#"
@fret(1)

style (custom) {
    material: 7
    vertex-count: 12
}
template Main {
    custom
}
"#,
    );
    assert_eq!(
        scene.tree.kind(scene.node()),
        Some(&NodeKind::Custom {
            material: MaterialId(7),
            vertex_count: 12
        })
    );

    for (family, name, parameter, offset, expected) in [
        (
            "material-param.float.*",
            "material-param.float.4",
            "float_4: 2",
            4,
            &[2.0][..],
        ),
        (
            "material-param.vec4.*",
            "material-param.vec4.16",
            "vec4_16: [3, 4, 5, 6]",
            16,
            &[3.0, 4.0, 5.0, 6.0][..],
        ),
    ] {
        coverage.pattern(family, "custom", name);
        let mut scene = Fixture::new(&format!(
            "@fret(1)\ntemplate Main {{ custom @material(7, params: {{{parameter}}}) {{ width: 20px; height: 20px }} }}"
        ));
        scene.layout();
        let list = scene.draw();
        let [DrawCmd::CustomMaterial { payload, .. }] = list.commands() else {
            panic!("{name}: expected a custom draw")
        };
        let payload = list.material_payload(*payload).unwrap();
        let bytes: Vec<_> = expected
            .iter()
            .flat_map(|&value: &f32| value.to_le_bytes())
            .collect();
        assert_eq!(&payload[offset..offset + bytes.len()], bytes, "{name}");
    }
}
