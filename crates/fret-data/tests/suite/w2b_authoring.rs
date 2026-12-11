use fret_core::{
    NodeKind, UiTree,
    layout::{LayoutPass, ViewportMetrics},
    paint::{PaintCache, extract_draw_list},
    text::{ImePurpose, TextEffect, TextLayoutCache, TextStyle, VisibleCharsMode},
};
use fret_data::{DataStore, parse_blueprint, patch::mount_blueprint};
use fret_render::{
    AxisStretchMode, Color, ColorMatrix, DrawCmd, DrawList, NineSliceInsets, NineSliceStyle,
    SpriteRadialFill, TextureId, UvRect,
};

#[test]
fn host_color_filter_and_backdrop_blur_reach_the_draw_list() {
    let source = parse_blueprint(
        r##"@fret(1)
export component Main() {
    frame &glass(w: 40px, h: 40px, bg: #ffffff, backdrop_blur: 6px)
}
"##,
    )
    .unwrap();
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mut mounted = mount_blueprint(&mut tree, &mut store, source, "Main", None).unwrap();
    let glass = mounted.named_node("glass").unwrap();
    let mut expected = ColorMatrix::IDENTITY;
    for row in &mut expected.rows[..3] {
        row[4] = 0.25;
    }
    let contrast = ColorMatrix::contrast(0.5);
    let brightness = ColorMatrix::brightness(2.0);
    tree.set_color_matrix(glass, Some(contrast.concat(brightness)))
        .unwrap();
    tree.set_backdrop_saturation(glass, 0.4).unwrap();
    mounted.flush(&mut tree, &mut store).unwrap();
    assert_eq!(tree.color_matrix(glass), Some(&expected));
    assert_eq!(tree.backdrop_saturation(glass), 0.4);

    tree.layout(LayoutPass::new(ViewportMetrics::new([100.0, 80.0])));
    let mut list = DrawList::new();
    extract_draw_list(
        &tree,
        mounted.root(),
        &mut TextLayoutCache::new(),
        &mut PaintCache::new(),
        1.0,
        &mut list,
    );
    assert!(list.commands().iter().any(|command| match command {
        DrawCmd::PushLayer {
            color_matrix: Some(matrix),
            ..
        } => list.color_matrix(*matrix) == Some(&expected),
        _ => false,
    }));
    assert!(list.commands().iter().any(
        |command| matches!(command, DrawCmd::BackdropBlur { saturation, .. } if *saturation == 0.4)
    ));
    tree.set_color_matrix(glass, Some(brightness.concat(contrast)))
        .unwrap();
    for row in &mut expected.rows[..3] {
        row[4] = 0.5;
    }
    assert_eq!(tree.color_matrix(glass), Some(&expected));
    let mut invalid = expected;
    invalid.rows[0][0] = f32::NAN;
    assert!(tree.set_color_matrix(glass, Some(invalid)).is_err());
    assert_eq!(tree.color_matrix(glass), Some(&expected));
}

#[test]
fn host_sprite_slice_and_radial_edits_update_hit_testing() {
    let source = parse_blueprint(
        r#"@fret(1)
export component Main() {
    row {
        frame &sprite(size: 32px)
        frame &slices(size: 32px)
    }
}
"#,
    )
    .unwrap();
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mounted = mount_blueprint(&mut tree, &mut store, source, "Main", None).unwrap();
    let sprite = mounted.named_node("sprite").unwrap();
    let slices = mounted.named_node("slices").unwrap();
    for (node, nine_slice) in [
        (sprite, None),
        (slices, Some(NineSliceInsets::from_array([2.0; 4]))),
    ] {
        tree.node_mut(node)
            .unwrap()
            .set_kind(NodeKind::Sprite {
                texture: TextureId(7),
                uv: UvRect::FULL,
                nine_slice,
            })
            .unwrap();
    }
    let mut radial = SpriteRadialFill {
        amount: 0.25,
        start_angle: std::f32::consts::FRAC_PI_2,
        clockwise: false,
    };
    tree.set_sprite_radial_fill(sprite, Some(radial)).unwrap();
    let mut paint = NineSliceStyle {
        horizontal_stretch: AxisStretchMode::Tile,
        vertical_stretch: AxisStretchMode::TileFit,
        omit_center: true,
    };
    tree.set_nine_slice_style(slices, paint).unwrap();
    tree.layout(LayoutPass::new(ViewportMetrics::new([100.0, 80.0])));
    let sample = |tree: &UiTree, node, local| {
        tree.sprite_point_to_uv(node, local, [32.0; 2], None)
            .is_some()
    };
    assert!(sample(&tree, sprite, [24.0, 8.0]));
    assert!(!sample(&tree, sprite, [24.0, 24.0]));
    assert!(sample(&tree, slices, [1.0, 1.0]));
    assert!(!sample(&tree, slices, [16.0, 16.0]));
    radial.clockwise = true;
    tree.set_sprite_radial_fill(sprite, Some(radial)).unwrap();
    paint.horizontal_stretch = AxisStretchMode::Stretch;
    tree.set_nine_slice_style(slices, paint).unwrap();
    assert_eq!(tree.nine_slice_style(slices), paint);
    assert!(!sample(&tree, sprite, [24.0, 8.0]));
    assert!(sample(&tree, sprite, [24.0, 24.0]));
    tree.set_sprite_radial_fill(sprite, None).unwrap();
    assert!(sample(&tree, sprite, [8.0, 8.0]));
}

#[test]
fn lexical_editor_color_switch_keeps_host_text_reveal_and_effect() {
    let source = parse_blueprint(
        r##"@fret(1)
tokens Palette as ui { ink: Color = #336699 }
theme contrast for Palette { ink = #ffffff }
extern readonly high_contrast: Bool
export component Main() {
    col @theme(apply: high_contrast ? contrast : null) {
        text &label("Status")
        text_area &editor(value: "Filter", color: $ui.ink)
    }
}
"##,
    )
    .unwrap();
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let contrast = store.key::<bool>("high_contrast");
    assert!(store.set_typed(contrast, false));
    let mut mounted = mount_blueprint(&mut tree, &mut store, source, "Main", None).unwrap();
    let editor = mounted.named_node("editor").unwrap();
    let label = mounted.named_node("label").unwrap();
    let mut style = TextStyle::default();
    style.visible_chars_mode = VisibleCharsMode::BeforeShaping;
    style.visible_chars = Some(4);
    style.text_effect = Some(TextEffect::Shake {
        amplitude: 2.0,
        frequency: 0.0,
        speed: 12.0,
    });
    tree.node_mut(label)
        .unwrap()
        .set_text_style(Some(style.clone()))
        .unwrap();
    assert_eq!(
        tree.style(editor).unwrap().text_color,
        Color::from_srgb8(0x33, 0x66, 0x99, 0xff)
    );
    assert!(store.set_typed(contrast, true));
    mounted.flush(&mut tree, &mut store).unwrap();
    assert_eq!(tree.style(editor).unwrap().text_color, Color::WHITE);
    assert_eq!(tree.text_style(label), Some(&style));
    style.visible_chars = Some(1);
    style.text_effect = None;
    tree.node_mut(label)
        .unwrap()
        .set_text_style(Some(style.clone()))
        .unwrap();
    assert_eq!(tree.text_style(label), Some(&style));
}

#[test]
fn declarative_text_reveal_and_text_effect_project_and_reload_cleanly() {
    let before = fret_data::runtime::FretBundle::compile_single_module(
        r#"@fret(1)
extern readonly progress: Number = "progress"
export component Main() {
    col {
        text &dialogue(
            "Signal locked",
            visible_chars: 4,
            visible_chars_mode: .before_shaping,
            text_effect: "wave(0.8, 0.5, 5)",
        )
        text &ratio_copy(
            "Streaming",
            visible_ratio: clamp(0.0, progress, 1.0),
        )
    }
}
"#,
    )
    .unwrap();
    let after = fret_data::runtime::FretBundle::compile_single_module(
        r#"@fret(1)
extern readonly progress: Number = "progress"
export component Main() {
    col {
        text &dialogue(
            "Signal locked",
            visible_chars: 6,
            visible_chars_mode: .after_shaping,
            text_effect: "none",
        )
        text &ratio_copy(
            "Streaming",
            visible_ratio: clamp(0.0, progress, 1.0),
        )
    }
}
"#,
    )
    .unwrap();
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let progress = store.path("progress");
    assert!(store.set(progress, 0.25_f64.into()));
    let options = fret_data::runtime::BundleMountOptions {
        extern_paths: &[progress],
        ..Default::default()
    };
    let mut mounted = before
        .mount("Main", &mut tree, &mut store, options)
        .unwrap();
    let dialogue = mounted.named_node("dialogue").unwrap();
    let ratio_copy = mounted.named_node("ratio_copy").unwrap();
    let style = tree.text_style(dialogue).unwrap();
    assert_eq!(style.visible_chars, Some(4));
    assert_eq!(style.visible_chars_mode, VisibleCharsMode::BeforeShaping);
    assert_eq!(
        style.text_effect,
        Some(TextEffect::Wave {
            amplitude: 0.8,
            frequency: 0.5,
            speed: 5.0,
        })
    );
    assert_eq!(
        tree.text_style(ratio_copy).unwrap().visible_ratio,
        Some(0.25)
    );

    assert!(store.set(progress, 0.75_f64.into()));
    mounted.flush(&mut tree, &mut store).unwrap();
    assert_eq!(
        tree.text_style(ratio_copy).unwrap().visible_ratio,
        Some(0.75)
    );

    mounted
        .reload(&after, "Main", &mut tree, &mut store, options)
        .unwrap();
    let updated = tree.text_style(dialogue).unwrap();
    assert_eq!(updated.visible_chars, Some(6));
    assert_eq!(updated.visible_chars_mode, VisibleCharsMode::AfterShaping);
    assert_eq!(updated.text_effect, None);
}

#[test]
fn invalid_editor_and_typography_values_have_source_spans() {
    for body in [
        "text_input(max_length: -1)",
        "text_input(caret_blink_ms: 4294967296)",
        "text_input(ime_purpose: true)",
        "text(\"Label\", max_lines: 0)",
        "text(\"Label\", font_size: false)",
    ] {
        let source = format!("@fret(1)\nexport component Main() {{ {body} }}");
        let error = parse_blueprint(&source)
            .and_then(|blueprint| blueprint.compile(&[]))
            .unwrap_err();
        assert!(error.message.starts_with("E"), "{body}: {error}");
        assert!(error.span.len > 0, "{body}: {error}");
    }
}

#[test]
fn text_input_options_reach_retained_edit_config() {
    let source = parse_blueprint(
        r#"@fret(1)
export component Main() {
    text_input(
        value: "Filter", select_all_on_focus: true, deselect_on_focus_loss: false,
        middle_mouse_paste: true, max_length: 12, caret_blink_ms: null, ime_purpose: .search,
    )
    text_area(value: "Notes", primary_enter_submit: true, clear_on_escape: true)
    text_input(value: "Amount", caret_blink_ms: 0, ime_purpose: .decimal)
}
"#,
    )
    .unwrap();
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mounted = mount_blueprint(&mut tree, &mut store, source, "Main", None).unwrap();
    let [filter, notes, amount] = *tree.children(mounted.root()) else {
        panic!("expected three editors")
    };
    let config = |id| tree.text_edit(id).unwrap().config().unwrap();
    let filter = config(filter);
    assert!(!filter.multiline);
    assert!(filter.select_all_on_focus);
    assert!(!filter.deselect_on_focus_loss);
    assert!(filter.middle_mouse_paste);
    assert_eq!(filter.max_length, Some(12));
    assert_eq!(filter.caret_blink_interval_ms, None);
    assert_eq!(filter.ime_purpose, ImePurpose::Search);
    let notes = config(notes);
    assert!(notes.multiline);
    assert!(notes.submit_on_primary_enter);
    assert!(notes.clear_on_escape);
    assert!(notes.deselect_on_focus_loss);
    assert_eq!(notes.caret_blink_interval_ms, Some(530));
    assert_eq!(config(amount).caret_blink_interval_ms, Some(0));
    assert_eq!(config(amount).ime_purpose, ImePurpose::Decimal);
}
