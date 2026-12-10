use fret_compiler::{CompileOptions, MemoryPackageFs};
use fret_core::{
    InputEvent, NodeKind, ResourceStatus, TextureResolution, TextureResource,
    text::{EnterKeyHint, FontWeight, ImePurpose, InputMode},
};
use fret_data::{
    DataStore,
    runtime::{BundleMountOptions, FretBundle},
};
use fret_render::{
    AxisStretchMode, Color, DrawCmd, GlyphRunSource, Icon, IconPath, IconStyle, NineSliceInsets,
    NineSliceStyle, Rect, SpriteRadialFill, StrokeLineCap, StrokeLineJoin, TextureFit, TextureId,
    UvRect,
};

use super::super::Fixture;

#[test]
fn rich_text_spans_reach_the_retained_payload() {
    let scene = Fixture::new(
        r##"@fret(1)
export component Main() {
    rich_text &label(rich([span("Hi "), span("pilot", color: #ff0000, font_weight: 650)]))
}
"##,
    );
    let Some(NodeKind::RichText(rich)) = scene.tree.kind(scene.node("label")) else {
        panic!("expected a rich text payload")
    };
    assert_eq!(rich.text, "Hi pilot");
    assert_eq!(rich.spans.len(), 2);
    let styled = &rich.spans[1];
    assert_eq!(styled.range, 3..8);
    assert_eq!(styled.color, Some(Color::from_srgb8(255, 0, 0, 255)));
    assert_eq!(styled.weight, Some(FontWeight::new(650.0)));
}

#[test]
fn authored_editor_configuration_controls_real_text_input() {
    let mut scene = Fixture::new(
        r#"@fret(1)
export component Main() {
    text &label("Copy me", selectable: true)
    text_input &editor(
        value: "Seed", w: 90px, h: 22px,
        multiline: true, primary_enter_submit: true, clear_on_escape: true,
        select_all_on_focus: true, deselect_on_focus_loss: false, middle_mouse_paste: true,
        max_length: 4, caret_blink_ms: 42,
        ime_purpose: .search, input_mode: .decimal, enter_key_hint: .send,
    )
}
"#,
    );
    let editor = scene.node("editor");
    let root = scene.root();
    assert!(scene.tree.is_text_selectable(scene.node("label")));
    assert!(scene.tree.set_focus_in(root, editor));
    assert!(
        scene
            .dispatch(InputEvent::TextCommit("12345".into()))
            .consumed
    );
    let edit = scene.tree.text_edit(editor).unwrap();
    assert_eq!(edit.draft(), "1234");
    let config = edit.config().unwrap();
    assert!(config.multiline && config.submit_on_primary_enter && config.clear_on_escape);
    assert!(config.select_all_on_focus && config.middle_mouse_paste);
    assert!(!config.deselect_on_focus_loss);
    assert_eq!(config.max_length, Some(4));
    assert_eq!(config.caret_blink_interval_ms, Some(42));
    assert_eq!(
        (config.ime_purpose, config.input_mode, config.enter_key_hint),
        (
            ImePurpose::Search,
            Some(InputMode::Decimal),
            Some(EnterKeyHint::Send)
        )
    );
}

#[test]
fn render_slot_publishes_geometry_to_the_presenter() {
    let mut scene = Fixture::new(
        r#"@fret(1)
export component Main() { render_slot &preview(id: 37, w: 40px, aspect_ratio: 2.0) }
"#,
    );
    let preview = scene.node("preview");
    scene.layout();
    assert_eq!(
        scene.tree.kind(preview),
        Some(&NodeKind::RenderSlot { id: 37 })
    );
    assert!(
        matches!(scene.draw().commands(), [DrawCmd::RenderSlot { id: 37, bounds }] if *bounds == Rect::new(0.0, 0.0, 40.0, 20.0))
    );
}

#[test]
fn packaged_image_resolves_by_digest_and_supports_live_texture_fallbacks() {
    let mut fs = MemoryPackageFs::new();
    fs.insert_text("fret.toml", "[package]\nname = 'media'\nversion = '1.0.0'\nrole = 'app'\nentry = 'src/main.fret'\n[assets]\ninclude = ['assets/cover.png']\n");
    fs.insert_text(
        "src/main.fret",
        r#"@fret(1)
tokens Media { cover: AssetRef<Image> = "assets/cover.png" }
export component Main() { image &cover($Media.cover, w: 40px, h: 40px) }
"#,
    );
    let mut png_header = b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR".to_vec();
    png_header.extend_from_slice(&80u32.to_be_bytes());
    png_header.extend_from_slice(&40u32.to_be_bytes());
    fs.insert_bytes("assets/cover.png", png_header);
    let bundle = FretBundle::compile_package(&fs, "", None, &CompileOptions::default()).unwrap();
    assert_eq!(bundle.asset_count(), 1);
    let image = bundle.asset(0).unwrap();
    let mut unresolved = Fixture::mount(&bundle, DataStore::new(), Default::default());
    unresolved.layout();
    assert!(unresolved.draw().commands().is_empty());

    let texture = TextureId(11);
    let fallback = TextureId(23);
    let mut scene = Fixture::mount(
        &bundle,
        DataStore::new(),
        BundleMountOptions {
            textures: &[(image.digest, texture)],
            ..Default::default()
        },
    );
    let cover = scene.node("cover");
    scene.layout();
    assert!(
        matches!(scene.draw().commands(), [DrawCmd::Sprite { texture: drawn, uv, .. }] if *drawn == texture && *uv == UvRect::FULL)
    );
    assert!(scene.tree.set_sprite_fit(cover, TextureFit::Contain));
    assert_eq!(
        scene
            .tree
            .sprite_point_to_uv(cover, [20.0, 20.0], [80.0, 40.0], None),
        Some([0.5, 0.5])
    );
    assert_eq!(
        scene
            .tree
            .sprite_point_to_uv(cover, [20.0, 5.0], [80.0, 40.0], None),
        None
    );

    let mut resource = TextureResource {
        resolution: Some(TextureResolution::Loading),
        fallback_texture: Some(fallback),
        fallback_color: Some(Color::WHITE),
    };
    assert!(scene.tree.set_texture_resource(cover, resource).unwrap());
    assert_eq!(
        scene.tree.resource_status(cover),
        Some(ResourceStatus::Loading)
    );
    assert!(
        matches!(scene.draw().commands(), [DrawCmd::Sprite { texture: drawn, .. }] if *drawn == fallback)
    );
    resource.resolution = Some(TextureResolution::Error);
    resource.fallback_texture = None;
    assert!(scene.tree.set_texture_resource(cover, resource).unwrap());
    assert_eq!(
        scene.tree.resource_status(cover),
        Some(ResourceStatus::Error)
    );
    assert!(matches!(
        scene.draw().commands(),
        [DrawCmd::SdfQuad {
            fill: Color::WHITE,
            ..
        }]
    ));
    resource.resolution = Some(TextureResolution::Ready(texture));
    assert!(scene.tree.set_texture_resource(cover, resource).unwrap());
    assert_eq!(
        scene.tree.resource_status(cover),
        Some(ResourceStatus::Ready)
    );
    assert!(
        matches!(scene.draw().commands(), [DrawCmd::Sprite { texture: drawn, .. }] if *drawn == texture)
    );
}

#[test]
fn retained_slice_and_radial_parameters_are_in_the_draw_payload() {
    let mut scene = Fixture::new(
        r#"@fret(1)
export component Main() { frame &media(size: 40px) }
"#,
    );
    let media = scene.node("media");
    let insets = NineSliceInsets::from_array([2.0, 3.0, 4.0, 5.0]);
    let uv = UvRect {
        u0: 0.125,
        v0: 0.25,
        u1: 0.75,
        v1: 0.875,
    };
    scene
        .tree
        .node_mut(media)
        .unwrap()
        .set_kind(NodeKind::Sprite {
            texture: TextureId(11),
            uv,
            nine_slice: Some(insets),
        })
        .unwrap();
    let slices = NineSliceStyle {
        horizontal_stretch: AxisStretchMode::Tile,
        vertical_stretch: AxisStretchMode::TileFit,
        omit_center: true,
    };
    let radial = SpriteRadialFill {
        amount: 0.25,
        start_angle: 1.5,
        clockwise: false,
    };
    scene.tree.set_nine_slice_style(media, slices).unwrap();
    scene
        .tree
        .set_sprite_radial_fill(media, Some(radial))
        .unwrap();
    scene.layout();
    let list = scene.draw();
    let [
        DrawCmd::Sprite {
            uv: drawn_uv,
            paint: Some(paint),
            ..
        },
    ] = list.commands()
    else {
        panic!(
            "expected one sprite with paint parameters, got {:?}",
            list.commands()
        )
    };
    let paint = list.texture_paint(*paint).unwrap();
    assert_eq!(*drawn_uv, uv);
    assert_eq!(paint.nine_slice, Some(insets));
    assert_eq!(paint.nine_slice_style, slices);
    assert_eq!(paint.radial_fill, Some(radial));
}

#[test]
fn retained_viewport_uses_content_extent_and_target_scale() {
    let mut scene = Fixture::new(
        r#"@fret(1)
export component Main() { render_slot &preview(w: 60px, h: 40px) }
"#,
    );
    let preview = scene.node("preview");
    let mut node = scene.tree.node_mut(preview).unwrap();
    node.set_kind(NodeKind::Viewport {
        texture: Some(TextureId(7)),
        uv: UvRect::FULL,
        interactive: true,
        fit: TextureFit::Contain,
    })
    .unwrap();
    node.set_viewport_content_size(Some([80.0, 40.0])).unwrap();
    assert!(node.set_viewport_stretch_shrink(2.0).unwrap());
    scene.layout();
    assert_eq!(scene.tree.viewport_target_size(preview), Some([30.0, 15.0]));
    assert_eq!(
        scene.tree.viewport_point_to_uv(preview, [30.0, 20.0]),
        Some([0.5, 0.5])
    );
    assert_eq!(scene.tree.viewport_point_to_uv(preview, [30.0, 2.0]), None);
    assert!(matches!(
        scene.draw().commands(),
        [DrawCmd::ExternalTexture {
            texture: TextureId(7),
            ..
        }]
    ));
}

#[test]
fn retained_vector_icon_emits_a_glyph_run_and_keeps_stroke_geometry() {
    let mut scene = Fixture::new(
        r##"@fret(1)
export component Main() { frame &mark(w: 40px, h: 30px, color: #ff0000) }
"##,
    );
    let mark = scene.node("mark");
    let path = IconPath::new("M0 0 L20 0 L0 10 Z", IconStyle::Stroke { width: 2.0 })
        .with_stroke_style(StrokeLineCap::Square, StrokeLineJoin::Miter);
    let icon = Icon::new([path.clone()]).with_view_box(Rect::new(1.0, 2.0, 20.0, 10.0));
    assert_eq!(icon.paths(), [path]);
    assert_eq!(
        icon.fit_rect(Rect::new(0.0, 0.0, 40.0, 30.0)),
        Rect::new(0.0, 5.0, 40.0, 20.0)
    );
    scene
        .tree
        .node_mut(mark)
        .unwrap()
        .set_kind(NodeKind::Icon(icon))
        .unwrap();
    scene.layout();
    assert!(
        matches!(scene.draw().commands(), [DrawCmd::GlyphRun { source: GlyphRunSource::Icon { .. }, color, .. }] if *color == Color::from_srgb8(255, 0, 0, 255))
    );
}
